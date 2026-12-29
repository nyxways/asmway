//! .NET assemblies: the metadata and the CIL of ECMA-335 in a PE file, and the portable PDB beside it or in it.

use std::collections::HashMap;

use super::LoadError;
use super::managed::Managed;
use crate::bytecode::{Act, Method, Op, Relation};
use crate::model::{Arch, Class as Work, Image, Lines, Member};

mod metadata;
mod opcodes;
mod pdb;
mod ready_to_run;

use metadata::{Metadata, Names, Row};

const DAMAGED: LoadError = LoadError::Damaged(".NET assembly");

/// Whether the PE file holds CIL to read. One with native code of its own beside it, as of C++/CLI, does not count.
pub(super) fn is_managed(file: &[u8]) -> bool {
    Pe::parse(file).is_some_and(|pe| {
        let Some(header) = pe.directory(14).and_then(|(rva, _)| pe.at(rva)) else { return false };
        // Only IL, or IL that was compiled ahead of time and is still there.
        u32_at(header, 16).is_some_and(|flags| flags & 1 != 0) || u32_at(header, 64).is_some_and(|rva| rva != 0)
    })
}

struct Pe<'a> {
    file: &'a [u8],
    /// The address, the size and the place in the file of each section.
    sections: Vec<(u32, u32, u32)>,
    directories: usize,
}

impl<'a> Pe<'a> {
    fn parse(file: &'a [u8]) -> Option<Self> {
        let header = usize::try_from(u32_at(file, 0x3c)?).ok()?;
        if file.get(header..header.checked_add(4)?)? != b"PE\0\0" {
            return None;
        }
        let count = u16_at(file, header + 6)?;
        let optional = header + 24;
        let size = usize::from(u16_at(file, header + 20)?);
        let directories = optional
            + match u16_at(file, optional)? {
                0x10b => 96,
                0x20b => 112,
                _ => return None,
            };
        let sections = (0..usize::from(count))
            .map(|at| {
                let one = optional + size + 40 * at;
                let virtual_size = u32_at(file, one + 8)?;
                let raw_size = u32_at(file, one + 16)?;
                Some((u32_at(file, one + 12)?, virtual_size.min(raw_size), u32_at(file, one + 20)?))
            })
            .collect::<Option<_>>()?;
        Some(Self { file, sections, directories })
    }

    fn directory(&self, number: usize) -> Option<(u32, u32)> {
        let at = self.directories + 8 * number;
        let found = (u32_at(self.file, at)?, u32_at(self.file, at + 4)?);
        (found.0 != 0).then_some(found)
    }

    /// The bytes from the address to the end of its section.
    fn at(&self, rva: u32) -> Option<&'a [u8]> {
        let &(address, size, place) =
            self.sections.iter().find(|&&(address, size, _)| rva.wrapping_sub(address) < size)?;
        let from = usize::try_from(place.checked_add(rva - address)?).ok()?;
        let end = usize::try_from(place.checked_add(size)?).ok()?;
        self.file.get(from..end.min(self.file.len()))
    }

    /// The id of the portable PDB that was made with the file, and one that is packed into it.
    fn debug(&self) -> (Option<&'a [u8]>, Option<Vec<u8>>) {
        let (mut id, mut embedded) = (None, None);
        let Some((entries, size)) = self.directory(6).and_then(|(rva, size)| Some((self.at(rva)?, size))) else {
            return (id, embedded);
        };
        for entry in entries.get(..size as usize).unwrap_or_default().as_chunks::<28>().0 {
            let data = u32_at(entry, 24)
                .zip(u32_at(entry, 16))
                .and_then(|(at, len)| self.file.get(at as usize..)?.get(..len as usize));
            let Some(data) = data else { continue };
            match u32_at(entry, 12) {
                // "PM" in the version says that the PDB is a portable one.
                Some(2) if data.starts_with(b"RSDS") && u16_at(entry, 10) == Some(0x504d) => id = data.get(4..20),
                Some(17) if data.starts_with(b"MPDB") => {
                    let len = u32_at(data, 4).unwrap_or_default().min(1 << 28) as usize;
                    embedded = data
                        .get(8..)
                        .and_then(|packed| miniz_oxide::inflate::decompress_to_vec_with_limit(packed, len).ok());
                }
                _ => {}
            }
        }
        (id, embedded)
    }
}

/// `debug` is a portable PDB beside the file. One of the old Windows format is left out.
pub(super) fn load(file: &[u8], debug: Option<&[u8]>) -> Result<(Image, Lines), LoadError> {
    let pe = Pe::parse(file).ok_or(DAMAGED)?;
    let header = pe.directory(14).and_then(|(rva, _)| pe.at(rva)).ok_or(DAMAGED)?;
    let root = u32_at(header, 8).and_then(|rva| pe.at(rva)).ok_or(DAMAGED)?;
    let metadata = Metadata::parse(root).ok_or(DAMAGED)?;
    let names = Names::new(&metadata);
    let (id, embedded) = pe.debug();
    let beside = debug.filter(|debug| debug.starts_with(b"BSJB"));
    let debug = match beside {
        Some(beside) => Some(beside),
        None => embedded.as_deref(),
    };
    let symbols = match debug {
        Some(debug) => {
            let symbols = pdb::Symbols::parse(debug).ok_or(LoadError::Damaged("portable PDB"))?;
            if id.is_some_and(|id| !symbols.id.starts_with(id)) {
                return Err(LoadError::OtherBuild);
            }
            Some(symbols)
        }
        None => None,
    };

    let mut managed = Managed::default();
    for field in 1..=metadata.rows(metadata::FIELD) {
        if let Some(name) = names.field(field) {
            let flags = metadata.get(metadata::FIELD, field, 0).unwrap_or(0);
            // A literal, or a name of the runtime such as the value of an enum.
            let constant = flags & 0x0440 != 0 || name.starts_with("<PrivateImplementationDetails>");
            managed.field(name, Member { private: flags & 7 == 1, constant });
        }
    }
    let mut methods = Vec::new();
    for method in 1..=metadata.rows(metadata::METHOD) {
        let row = Row { metadata: &metadata, table: metadata::METHOD, at: method };
        let name = names.method(method).ok_or(DAMAGED)?;
        let body = row.get(0).filter(|&rva| rva != 0).and_then(|rva| pe.at(rva));
        // Flags that say the body is CIL.
        let il = row.get(1).is_some_and(|flags| flags & 3 == 0);
        let body = match body.filter(|_| il) {
            Some(body) => Some(Body::parse(body).ok_or(DAMAGED)?),
            None => None,
        };
        let address = managed.method(name.clone(), body.as_ref().map_or(&[][..], |body| body.code));
        let flags = row.get(2).unwrap_or(0);
        // Private or static, not virtual, with a name of the source, and not void.
        let direct = (flags & 7 == 1 || flags & 0x10 != 0) && flags & 0x0840 == 0;
        let gives = row.get(4).and_then(|blob| names.method_signature(blob)).is_some_and(|signature| signature.returns);
        if direct && gives && !name.contains('<') {
            managed.result(address, Member { private: flags & 7 == 1, constant: false });
        }
        methods.push((address, name, body));
    }
    let mut calls = HashMap::new();
    for (number, (address, name, body)) in (1u32..).zip(&methods) {
        managed.token(number, *address);
        let Some(body) = body else { continue };
        let arguments = names.arguments(number);
        let locals = symbols.as_ref().map(|symbols| symbols.locals(number)).unwrap_or_default();
        let context = opcodes::Context { names: &names, arguments: &arguments, locals: &locals };
        let ops = opcodes::decode(&context, body.code, *address, &mut managed, &mut calls).ok_or(DAMAGED)?;
        if let Some(symbols) = &symbols {
            let function = managed.function(name);
            let end = body.code.len() as u64;
            let points = symbols.points(number);
            let ends = points.iter().skip(1).map(|point| u64::from(point.offset)).chain([end]);
            for (point, to) in points.iter().zip(ends) {
                // Line 0: code that the compiler added, of no line.
                if let Some(document) = symbols.document(point.document).filter(|_| point.line != 0) {
                    let file = managed.file(&document);
                    managed.line(function, file, point.line, address + u64::from(point.offset)..address + to);
                }
            }
        }
        let handlers = body.handlers.iter().map(|&(at, values)| (address + u64::from(at), values)).collect();
        managed.body(*address, Method { ops, handlers });
    }
    let (mut image, lines) = managed.finish(Arch::Cil)?;
    if let Some(bytecode) = &mut image.bytecode {
        // One that cannot be read leaves the methods without their parts, as one of a newer runtime.
        bytecode.precompiled = ready_to_run::read(&pe, header).unwrap_or_default();
    }
    Ok((image, lines))
}

struct Body<'a> {
    code: &'a [u8],
    /// Where a handler or a filter starts, and how many values it finds on the stack.
    handlers: Vec<(u32, u16)>,
}

impl<'a> Body<'a> {
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let first = *bytes.first()?;
        if first & 3 == 2 {
            return Some(Self { code: bytes.get(1..1 + usize::from(first >> 2))?, handlers: Vec::new() });
        }
        let flags = u16_at(bytes, 0)?;
        let header = usize::from(flags >> 12) * 4;
        let size = u32_at(bytes, 4)? as usize;
        let code = bytes.get(header..header.checked_add(size)?)?;
        let mut handlers = Vec::new();
        let mut more = flags & 8 != 0;
        // Each section starts where the offset in the method divides by 4.
        let mut at = header + size;
        while more {
            at = at.next_multiple_of(4);
            let kind = *bytes.get(at)?;
            let fat = kind & 0x40 != 0;
            let len = if fat { (u32_at(bytes, at)? >> 8) as usize } else { usize::from(*bytes.get(at + 1)?) };
            let clause = if fat { 24 } else { 12 };
            for one in bytes.get(at + 4..at.checked_add(len)?)?.chunks_exact(clause) {
                let (flags, handler, filter) = if fat {
                    (u32_at(one, 0)?, u32_at(one, 12)?, u32_at(one, 20)?)
                } else {
                    (u32::from(u16_at(one, 0)?), u32::from(u16_at(one, 5)?), u32_at(one, 8)?)
                };
                // 0: catch, 1: filter, 2: finally, 4: fault.
                handlers.push((handler, u16::from(flags & 6 == 0)));
                if flags == 1 {
                    handlers.push((filter, 1));
                }
            }
            more = kind & 0x80 != 0 && len > 0 && kind & 1 != 0;
            at = at.checked_add(len)?;
        }
        handlers.sort_unstable();
        handlers.dedup();
        Some(Self { code, handlers })
    }
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    bytes.get(at..)?.first_chunk().map(|bytes| u16::from_le_bytes(*bytes))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..)?.first_chunk().map(|bytes| u32::from_le_bytes(*bytes))
}
