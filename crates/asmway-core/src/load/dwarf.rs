//! Source lines and inlined functions from the DWARF sections of an ELF file, an object file or a WebAssembly module.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use addr2line::gimli;
use object::{
    BinaryFormat, CompressionFormat, Object, ObjectKind, ObjectSection, ObjectSymbol, RelocationKind, RelocationTarget,
    SectionFlags, SymbolSection, elf,
};

use super::LoadError;
use crate::model::{Frame, Function, Image, LineRange, Lines};

/// addr2line reads inlined functions by recursion, so their nesting is limited before it sees them.
const MAX_INLINE_DEPTH: usize = 256;

pub(super) type Reader<'a> = gimli::EndianSlice<'a, gimli::LittleEndian>;

/// Each name once, in the order of first use.
#[derive(Default)]
struct Table {
    names: Vec<String>,
    at: BTreeMap<String, usize>,
}

impl Table {
    fn add(&mut self, name: &str) -> usize {
        if let Some(&at) = self.at.get(name) {
            return at;
        }
        let at = self.names.len();
        self.names.push(name.to_owned());
        self.at.insert(name.to_owned(), at);
        at
    }
}

pub(super) type Sections<'a> = gimli::DwarfSections<(gimli::SectionId, Cow<'a, [u8]>)>;

/// `image` is what `load` gives for the same file.
pub(super) fn lines(file: &[u8], image: &Image) -> Result<Lines, LoadError> {
    match sections(file, image)? {
        Some(sections) => resolve_live(&sections, &image.functions, 0),
        None => Ok(Lines::default()),
    }
}

/// The sections of an ELF file, relocated in an object file. `None`: there are none that can be read.
pub(super) fn sections<'a>(file: &'a [u8], image: &Image) -> Result<Option<Sections<'a>>, LoadError> {
    let object = object::File::parse(file).map_err(damaged)?;
    // A COFF object has CodeView.
    if object.format() != BinaryFormat::Elf {
        return Ok(None);
    }
    // There is nothing here that could decompress.
    let compressed = object.sections().any(|section| {
        // `.zdebug_` is the older GNU form of a compressed section.
        section.name_bytes().is_ok_and(|name| name.starts_with(b".debug_") || name.starts_with(b".zdebug_"))
            && section.compressed_data().is_ok_and(|data| data.format != CompressionFormat::None)
    });
    if compressed {
        return Ok(None);
    }

    let bases = if object.kind() == ObjectKind::Relocatable { bases(&object, image) } else { BTreeMap::new() };
    gimli::DwarfSections::load(|id| Ok::<_, LoadError>((id, section(&object, id.name(), &bases)?))).map(Some)
}

/// The same for a WebAssembly module, whose debug sections are custom sections. Their addresses count from the start of
/// the content of the code section.
pub(super) fn wasm_lines(file: &[u8], image: &Image) -> Result<Lines, LoadError> {
    // The segment of a module is the content of its code section.
    let Some(code) = image.segments.first() else {
        return Ok(Lines::default());
    };
    resolve_live(&wasm_sections(file)?, &image.functions, code.address)
}

pub(super) fn wasm_sections(file: &[u8]) -> Result<Sections<'_>, LoadError> {
    let mut sections = BTreeMap::new();
    for payload in wasmparser::Parser::new(0).parse_all(file) {
        if let wasmparser::Payload::CustomSection(section) = payload.map_err(damaged)?
            && section.name().starts_with(".debug_")
        {
            sections.entry(section.name()).or_insert(section.data());
        }
    }
    gimli::DwarfSections::load(|id| {
        Ok::<_, LoadError>((id, Cow::Borrowed(sections.get(id.name()).copied().unwrap_or_default())))
    })
}

/// `resolve`, without what the DWARF still has of code that the linker left out and gave the address 0.
fn resolve_live(sections: &Sections<'_>, functions: &[Function], code: u64) -> Result<Lines, LoadError> {
    let plain = sections.borrow(|(_, data)| gimli::EndianSlice::new(data, gimli::LittleEndian));
    // Where code can be at 0, as in an image without headers, 0 is an address like any other.
    if code == 0 && functions.first().is_some_and(|function| function.address == 0) {
        return resolve(plain, functions, code);
    }
    let dead = dead_entries(&plain)?;
    let dwarf = sections.borrow(|(id, data)| {
        let zeros = match id {
            gimli::SectionId::DebugLine | gimli::SectionId::DebugAddr => Zeros::Dead,
            gimli::SectionId::DebugInfo => Zeros::DeadAt(&dead),
            _ => Zeros::Kept,
        };
        gimli::RelocateReader::new(gimli::EndianSlice::new(data, gimli::LittleEndian), zeros)
    });
    resolve(dwarf, functions, code)
}

/// Which addresses of 0 in a section belong to code that the linker left out. No code is at 0 (a module has the number
/// of its functions there, a linked file its headers, an object file nothing), but the root of a unit can have 0 as the
/// base of its ranges.
#[derive(Debug, Clone, Copy)]
enum Zeros<'a> {
    Kept,
    Dead,
    /// Those at these offsets in the section.
    DeadAt(&'a BTreeSet<usize>),
}

impl gimli::Relocate for Zeros<'_> {
    fn relocate_address(&self, offset: usize, value: u64) -> gimli::Result<u64> {
        let dead = value == 0
            && match self {
                Self::Kept => false,
                Self::Dead => true,
                Self::DeadAt(offsets) => offsets.contains(&offset),
            };
        // The address that DWARF has for code that is not there.
        Ok(if dead { u64::MAX } else { value })
    }

    fn relocate_offset(&self, _: usize, value: usize) -> gimli::Result<usize> {
        Ok(value)
    }
}

/// Where `.debug_info` has 0 as the start of a function or of an inlined one.
fn dead_entries(dwarf: &gimli::Dwarf<Reader<'_>>) -> Result<BTreeSet<usize>, LoadError> {
    let mut dead = BTreeSet::new();
    let mut units = dwarf.units();
    while let Some(header) = units.next().map_err(damaged)? {
        let start = header.debug_info_offset();
        let (Some(start), Ok(unit)) = (start, dwarf.unit(header)) else {
            continue;
        };
        let mut entries = unit.header.entries_raw(&unit.abbreviations, None).map_err(damaged)?;
        while !entries.is_empty() {
            let Some(abbreviation) = entries.read_abbreviation().map_err(damaged)? else {
                continue;
            };
            let is_code = matches!(abbreviation.tag(), gimli::DW_TAG_subprogram | gimli::DW_TAG_inlined_subroutine);
            for &spec in abbreviation.attributes() {
                let offset = entries.next_offset().0;
                let attribute = entries.read_attribute(spec).map_err(damaged)?;
                if is_code
                    && spec.name() == gimli::DW_AT_low_pc
                    && spec.form() == gimli::DW_FORM_addr
                    && matches!(attribute.raw_value(), gimli::AttributeValue::Addr(0))
                {
                    dead.insert(start.0.saturating_add(offset));
                }
            }
        }
    }
    Ok(dead)
}

/// The lines of `functions`, whose addresses are those of `dwarf` plus `code`.
fn resolve<R: gimli::Reader>(dwarf: gimli::Dwarf<R>, functions: &[Function], code: u64) -> Result<Lines, LoadError> {
    let cuts: BTreeSet<u64> = cuts(&dwarf)?.into_iter().filter_map(|cut| cut.checked_add(code)).collect();
    let context = addr2line::Context::from_dwarf(dwarf).map_err(damaged)?;

    let mut files = Table::default();
    let mut names = Table::default();
    let ranges = ranges(functions, &cuts, |address| match address.checked_sub(code) {
        Some(address) => frames(&context, address, &mut files, &mut names),
        None => Ok(Vec::new()),
    })?;
    Ok(Lines { ranges, files: files.names, functions: names.names })
}

pub(super) fn damaged<E>(_: E) -> LoadError {
    LoadError::Damaged("debug information")
}

/// The address that the image gave to each section of an object file, by the index of the section.
fn bases(object: &object::File<'_>, image: &Image) -> BTreeMap<usize, u64> {
    // The segments of an object file are its sections that are in memory, in the order of the file.
    let in_memory = object.sections().filter(|section| match section.flags() {
        SectionFlags::Elf { sh_flags, .. } => sh_flags.contains(elf::SHF_ALLOC),
        _ => false,
    });
    in_memory.zip(&image.segments).map(|(section, segment)| (section.index().0, segment.address)).collect()
}

/// The bytes of a debug section, relocated in an object file. Empty when the file has none.
fn section<'data>(
    object: &object::File<'data>,
    name: &str,
    bases: &BTreeMap<usize, u64>,
) -> Result<Cow<'data, [u8]>, LoadError> {
    let Some(section) = object.section_by_name(name) else {
        return Ok(Cow::Borrowed(&[]));
    };
    let mut data = Cow::Borrowed(section.data().map_err(damaged)?);
    if object.kind() != ObjectKind::Relocatable {
        return Ok(data);
    }
    for (offset, relocation) in section.relocations() {
        if relocation.kind() != RelocationKind::Absolute {
            continue;
        }
        let target = match relocation.target() {
            RelocationTarget::Symbol(index) => object.symbol_by_index(index).ok().and_then(|symbol| {
                match symbol.section() {
                    // A section that is not in memory is at 0, so the value is the offset in it.
                    SymbolSection::Section(index) => {
                        Some(bases.get(&index.0).copied().unwrap_or(0).wrapping_add(symbol.address()))
                    }
                    SymbolSection::Absolute => Some(symbol.address()),
                    _ => None,
                }
            }),
            RelocationTarget::Section(index) => Some(bases.get(&index.0).copied().unwrap_or(0)),
            _ => None,
        };
        if let Some(target) = target {
            let value = target.wrapping_add_signed(relocation.addend());
            patch(data.to_mut(), offset, relocation.size(), relocation.has_implicit_addend(), value);
        }
    }
    Ok(data)
}

/// Writes `value` into a field of `bits` bits. A field that does not fit in `bytes` is left alone.
fn patch(bytes: &mut [u8], offset: u64, bits: u8, implicit_addend: bool, value: u64) {
    let width: usize = match bits {
        32 => 4,
        64 => 8,
        _ => return,
    };
    let Ok(start) = usize::try_from(offset) else {
        return;
    };
    let Some(field) = bytes.get_mut(start..).and_then(|rest| rest.get_mut(..width)) else {
        return;
    };
    let mut stored = [0; 8];
    if implicit_addend {
        for (to, from) in stored.iter_mut().zip(field.iter()) {
            *to = *from;
        }
    }
    let value = value.wrapping_add(u64::from_le_bytes(stored));
    for (to, from) in field.iter_mut().zip(value.to_le_bytes()) {
        *to = from;
    }
}

/// Every address at which the line or the chain of inlined functions can change.
fn cuts<R: gimli::Reader>(dwarf: &gimli::Dwarf<R>) -> Result<BTreeSet<u64>, LoadError> {
    let mut cuts = BTreeSet::new();
    let mut units = dwarf.units();
    while let Some(header) = units.next().map_err(damaged)? {
        // addr2line leaves out a unit that cannot be read, too.
        let Ok(unit) = dwarf.unit(header) else {
            continue;
        };
        if let Some(program) = unit.line_program.clone() {
            let mut rows = program.rows();
            while let Some((_, row)) = rows.next_row().map_err(damaged)? {
                cuts.insert(row.address());
            }
        }
        // The depths of the inlined functions around the entry.
        let mut inlined: Vec<isize> = Vec::new();
        let mut entries = unit.header.entries(&unit.abbreviations);
        while let Some(entry) = entries.next_dfs().map_err(damaged)? {
            while inlined.last().is_some_and(|&depth| depth >= entry.depth()) {
                inlined.pop();
            }
            match entry.tag() {
                gimli::DW_TAG_inlined_subroutine => {
                    if inlined.len() >= MAX_INLINE_DEPTH {
                        return Err(LoadError::Damaged("debug information"));
                    }
                    inlined.push(entry.depth());
                }
                gimli::DW_TAG_subprogram => {}
                _ => continue,
            }
            let mut parts = dwarf.die_ranges(&unit, entry).map_err(damaged)?;
            while let Some(part) = parts.next().map_err(damaged)? {
                cuts.insert(part.begin);
                cuts.insert(part.end);
            }
        }
    }
    Ok(cuts)
}

/// Innermost first. Empty when no line table covers the address.
fn frames<R: gimli::Reader>(
    context: &addr2line::Context<R>,
    address: u64,
    files: &mut Table,
    functions: &mut Table,
) -> Result<Vec<Frame>, LoadError> {
    let mut found = context.find_frames(address).skip_all_loads().map_err(damaged)?;
    let mut frames = Vec::new();
    while let Some(frame) = found.next().map_err(damaged)? {
        if frames.is_empty() && frame.location.is_none() {
            break;
        }
        let function = match &frame.function {
            Some(name) => Some(functions.add(&name.raw_name().map_err(damaged)?)),
            None => None,
        };
        let location = frame.location.as_ref();
        let file = location.and_then(|location| location.file).map(|file| files.add(file));
        let line = location.and_then(|location| location.line).unwrap_or(0);
        frames.push(Frame { file, line, function });
    }
    Ok(frames)
}

/// The code of `functions`, split at `cuts`, with what `frames_at` says of the start of each piece.
fn ranges(
    functions: &[Function],
    cuts: &BTreeSet<u64>,
    mut frames_at: impl FnMut(u64) -> Result<Vec<Frame>, LoadError>,
) -> Result<Vec<LineRange>, LoadError> {
    let mut ranges: Vec<LineRange> = Vec::new();
    // Functions can overlap, and no address is looked at twice.
    let mut done = 0;
    for function in functions {
        let low = function.address.max(done);
        let high = function.address.saturating_add(function.size);
        if low >= high {
            continue;
        }
        done = high;
        let inner = cuts.range((Bound::Excluded(low), Bound::Excluded(high))).copied();
        let mut start = low;
        for end in inner.chain([high]) {
            let frames = frames_at(start)?;
            if !frames.is_empty() {
                match ranges.last_mut() {
                    Some(last) if last.end == start && last.frames == frames => last.end = end,
                    _ => ranges.push(LineRange { address: start, end, frames }),
                }
            }
            start = end;
        }
    }
    Ok(ranges)
}

#[cfg(test)]
mod tests {
    use super::super::elf::tests::{PROGBITS, RELA, STRTAB, SYMTAB, Section, file, rela, symbols};
    use super::*;

    fn frame(line: u32) -> Frame {
        Frame { file: None, line, function: None }
    }

    fn function(address: u64, size: u64) -> Function {
        Function { address, size, name: None }
    }

    fn range(address: u64, end: u64, line: u32) -> LineRange {
        LineRange { address, end, frames: vec![frame(line)] }
    }

    #[test]
    fn pieces_are_cut_merged_and_never_overlap() {
        let cuts = BTreeSet::from([0, 0x10, 0x14, 0x18, 0x1c, 0x30, 0x50]);
        let functions = [function(0x10, 0x10), function(0x18, 0x10), function(0x40, 0), function(u64::MAX - 1, 8)];
        let found = ranges(&functions, &cuts, |address| {
            Ok(match address {
                0x10 | 0x14 => vec![frame(1)],
                0x18 => vec![frame(2)],
                0x1c => Vec::new(),
                0x20 => vec![frame(3)],
                _ => vec![frame(4)],
            })
        })
        .unwrap();
        assert_eq!(
            found,
            [range(0x10, 0x18, 1), range(0x18, 0x1c, 2), range(0x20, 0x28, 3), range(u64::MAX - 1, u64::MAX, 4)]
        );
    }

    #[test]
    fn fields_are_patched_only_when_they_fit() {
        let mut bytes = [1, 0, 0, 0, 0xee, 0xee];
        patch(&mut bytes, 0, 32, true, 0x0102_0304);
        assert_eq!(bytes, [5, 3, 2, 1, 0xee, 0xee]);
        patch(&mut bytes, 0, 32, false, 7);
        assert_eq!(bytes, [7, 0, 0, 0, 0xee, 0xee]);
        patch(&mut bytes, 3, 32, false, 0);
        patch(&mut bytes, u64::MAX, 32, false, 0);
        patch(&mut bytes, 0, 64, false, 0);
        patch(&mut bytes, 0, 16, false, 0);
        assert_eq!(bytes, [7, 0, 0, 0, 0xee, 0xee]);
    }

    /// An object file with `outer`, 16 bytes of line 10 and 11 of `a.rs`, which has `inner` inlined at line 7 from
    /// its byte 4 to its byte 12. `depth` more copies of `inner` are nested in it.
    fn object(depth: usize) -> Vec<u8> {
        let abbreviations = vec![
            // Compile unit: stmt_list, low_pc, high_pc.
            1, 0x11, 1, 0x10, 0x17, 0x11, 0x01, 0x12, 0x06, 0, 0, //
            // Subprogram: name, low_pc, high_pc.
            2, 0x2e, 1, 0x03, 0x08, 0x11, 0x01, 0x12, 0x06, 0, 0, //
            // Inlined subroutine: name, low_pc, high_pc, call_file, call_line.
            3, 0x1d, 1, 0x03, 0x08, 0x11, 0x01, 0x12, 0x06, 0x58, 0x0b, 0x59, 0x0b, 0, 0, //
            0,
        ];

        let mut addresses = Vec::new();
        // Version 4, abbreviations at 0, addresses of 8 bytes. The length is filled in below.
        let mut info = vec![0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 8];
        info.extend([1, 0, 0, 0, 0]);
        let mut address = |info: &mut Vec<u8>, at: i64, size: u32| {
            addresses.push((info.len() as u64, 1, 1, at));
            info.extend([0; 8]);
            info.extend(size.to_le_bytes());
        };
        address(&mut info, 0, 16);
        info.extend(b"\x02outer\0");
        address(&mut info, 0, 16);
        for _ in 0..=depth {
            info.extend(b"\x03inner\0");
            address(&mut info, 4, 8);
            info.extend([1, 7]);
        }
        info.extend(std::iter::repeat_n(0, depth + 3));
        let length = info.len() as u32 - 4;
        info[..4].copy_from_slice(&length.to_le_bytes());

        let header = [
            1, 1, 1, 0xfb, 14, 13, // Lengths of the standard opcodes.
            0, 1, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1, // No directories, one file.
            0, b'a', b'.', b'r', b's', 0, 0, 0, 0, 0,
        ];
        // The address; then lines 10, 20 and 11 at 0, 4 and 12; the end at 16.
        let program = [0, 9, 2, 0, 0, 0, 0, 0, 0, 0, 0, 3, 9, 1, 2, 4, 3, 10, 1, 2, 8, 3, 0x77, 1, 2, 4, 0, 1, 1];
        let mut line = Vec::new();
        line.extend((2 + 4 + header.len() as u32 + program.len() as u32).to_le_bytes());
        line.extend(4u16.to_le_bytes());
        line.extend((header.len() as u32).to_le_bytes());
        line.extend(header);
        let start = line.len() as u64 + 3;
        line.extend(program);

        let (symtab, strtab) = symbols(&[("", 0x03, 1, 0, 0), ("outer", 0x12, 1, 0, 16)]);
        let section = |name, kind, flags, data, link, info| Section { name, kind, flags, address: 0, data, link, info };
        file(
            1,
            62,
            0,
            &[
                section(".text", PROGBITS, 6, vec![0x90; 16], 0, 0),
                section(".debug_abbrev", PROGBITS, 0, abbreviations, 0, 0),
                section(".debug_info", PROGBITS, 0, info, 0, 0),
                section(".debug_line", PROGBITS, 0, line, 0, 0),
                section(".rela.debug_info", RELA, 0, rela(&addresses), 7, 3),
                section(".rela.debug_line", RELA, 0, rela(&[(start, 1, 1, 0)]), 7, 4),
                section(".symtab", SYMTAB, 0, symtab, 8, 2),
                section(".strtab", STRTAB, 0, strtab, 0, 0),
            ],
        )
    }

    #[test]
    fn an_object_file_gives_lines_and_inlined_frames() {
        let bytes = object(0);
        let image = super::super::load(&bytes, None).unwrap();
        let found = lines(&bytes, &image).unwrap();
        assert_eq!(found.files, ["a.rs"]);
        assert_eq!(found.functions, ["outer", "inner"]);
        let at = |line, function| Frame { file: Some(0), line, function: Some(function) };
        let piece = |address, end, frames| LineRange { address, end, frames };
        assert_eq!(
            found.ranges,
            [
                piece(0x1_0000, 0x1_0004, vec![at(10, 0)]),
                piece(0x1_0004, 0x1_000c, vec![at(20, 1), at(7, 0)]),
                piece(0x1_000c, 0x1_0010, vec![at(11, 0)]),
            ]
        );
    }

    /// The DWARF of a function `outer` of 16 bytes at `base`: lines 10 and 11 of `a.rs`, with `inner` inlined at line 7.
    /// The linker left out `dead`, of so many bytes, which the DWARF still has at 0.
    fn debug_sections(base: u32, dead: u32) -> [(&'static str, Vec<u8>); 3] {
        let abbreviations = vec![
            // Compile unit: stmt_list, low_pc, high_pc.
            1, 0x11, 1, 0x10, 0x17, 0x11, 0x01, 0x12, 0x06, 0, 0, //
            // Subprogram: name, low_pc, high_pc.
            2, 0x2e, 1, 0x03, 0x08, 0x11, 0x01, 0x12, 0x06, 0, 0, //
            // Inlined subroutine: name, low_pc, high_pc, call_file, call_line.
            3, 0x1d, 1, 0x03, 0x08, 0x11, 0x01, 0x12, 0x06, 0x58, 0x0b, 0x59, 0x0b, 0, 0, //
            0,
        ];

        // Version 4, abbreviations at 0, addresses of 4 bytes. The length is filled in below.
        let mut info = vec![0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 4];
        let entry = |info: &mut Vec<u8>, name: &[u8], low: u32, size: u32| {
            info.extend(name);
            info.extend(low.to_le_bytes());
            info.extend(size.to_le_bytes());
        };
        entry(&mut info, &[1, 0, 0, 0, 0], 0, base + 16);
        entry(&mut info, b"\x02dead\0", 0, dead);
        info.push(0);
        entry(&mut info, b"\x02outer\0", base, 16);
        entry(&mut info, b"\x03inner\0", base + 4, 8);
        info.extend([1, 7, 0, 0, 0]);
        let length = info.len() as u32 - 4;
        info[..4].copy_from_slice(&length.to_le_bytes());

        let header = [
            1, 1, 1, 0xfb, 14, 13, // Lengths of the standard opcodes.
            0, 1, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1, // No directories, one file.
            0, b'a', b'.', b'r', b's', 0, 0, 0, 0, 0,
        ];
        // Line 99 for `dead` bytes at 0.
        let mut program = vec![0, 5, 2, 0, 0, 0, 0, 3, 0xe2, 0, 1, 2];
        let mut rest = dead;
        while rest >= 0x80 {
            program.push(0x80 | (rest & 0x7f) as u8);
            rest >>= 7;
        }
        program.extend([rest as u8, 0, 1, 1]);
        // Lines 10, 20 and 11 at `base`, `base + 4` and `base + 12`; the end at `base + 16`.
        program.extend([0, 5, 2]);
        program.extend(base.to_le_bytes());
        program.extend([3, 9, 1, 2, 4, 3, 10, 1, 2, 8, 3, 0x77, 1, 2, 4, 0, 1, 1]);
        let mut line = Vec::new();
        line.extend((2 + 4 + header.len() as u32 + program.len() as u32).to_le_bytes());
        line.extend(4u16.to_le_bytes());
        line.extend((header.len() as u32).to_le_bytes());
        line.extend(header);
        line.extend(program);

        [(".debug_abbrev", abbreviations), (".debug_info", info), (".debug_line", line)]
    }

    /// A module with one function, `outer` of `debug_sections`, at 3 in the code section and at 23 in the file.
    fn module() -> Vec<u8> {
        let mut code = vec![1, 17, 0];
        code.extend([1; 15]);
        code.push(0x0b);

        let mut file = b"\0asm\x01\0\0\0".to_vec();
        let mut section = |id: u8, content: &[u8]| {
            file.push(id);
            // Every length here fits in one byte of LEB128.
            file.push(u8::try_from(content.len()).ok().filter(|&length| length < 128).unwrap());
            file.extend(content);
        };
        section(1, &[1, 0x60, 0, 0]);
        section(3, &[1, 0]);
        section(10, &code);
        for (name, data) in debug_sections(3, 16) {
            let mut content = vec![name.len() as u8];
            content.extend(name.as_bytes());
            content.extend(data);
            section(0, &content);
        }
        file
    }

    #[test]
    fn a_module_gives_lines_at_offsets_in_the_file_and_nothing_of_dead_code() {
        let bytes = module();
        let image = super::super::load(&bytes, None).unwrap();
        let found = wasm_lines(&bytes, &image).unwrap();
        assert_eq!(found.files, ["a.rs"]);
        assert_eq!(found.functions, ["outer", "inner"]);
        let at = |line, function| Frame { file: Some(0), line, function: Some(function) };
        let piece = |address, end, frames| LineRange { address, end, frames };
        assert_eq!(
            found.ranges,
            [piece(23, 27, vec![at(10, 0)]), piece(27, 35, vec![at(20, 1), at(7, 0)]), piece(35, 39, vec![at(11, 0)]),]
        );
        assert_eq!(wasm_lines(&bytes[..bytes.len() - 1], &image), Err(LoadError::Damaged("debug information")));
    }

    #[test]
    fn a_linked_file_gives_nothing_of_dead_code_that_reaches_into_its_code() {
        let text = Section {
            name: ".text",
            kind: PROGBITS,
            flags: 6,
            address: 0x1000,
            data: vec![0x90; 16],
            link: 0,
            info: 0,
        };
        let (symtab, strtab) = symbols(&[("outer", 0x12, 1, 0x1000, 16)]);
        let section = |name, kind, data, link, info| Section { name, kind, flags: 0, address: 0, data, link, info };
        let mut sections = vec![text];
        // `dead` is 8 KiB long, so from 0 it reaches past the start of `outer`.
        sections.extend(debug_sections(0x1000, 0x2000).map(|(name, data)| section(name, PROGBITS, data, 0, 0)));
        sections.push(section(".symtab", SYMTAB, symtab, 6, 1));
        sections.push(section(".strtab", STRTAB, strtab, 0, 0));
        let bytes = file(3, 62, 0, &sections);

        let image = super::super::load(&bytes, None).unwrap();
        let found = lines(&bytes, &image).unwrap();
        assert_eq!(found.functions, ["outer", "inner"]);
        let at = |line, function| Frame { file: Some(0), line, function: Some(function) };
        let piece = |address, end, frames| LineRange { address, end, frames };
        assert_eq!(
            found.ranges,
            [
                piece(0x1000, 0x1004, vec![at(10, 0)]),
                piece(0x1004, 0x100c, vec![at(20, 1), at(7, 0)]),
                piece(0x100c, 0x1010, vec![at(11, 0)]),
            ]
        );
    }

    #[test]
    fn damaged_and_unreadable_debug_information() {
        let bytes = object(MAX_INLINE_DEPTH);
        let image = super::super::load(&bytes, None).unwrap();
        assert_eq!(lines(&bytes, &image), Err(LoadError::Damaged("debug information")));
        assert_eq!(lines(b"\x7fELF", &image), Err(LoadError::Damaged("debug information")));

        // SHF_COMPRESSED, zlib.
        let mut header = vec![0; 24];
        header[0] = 1;
        let section =
            Section { name: ".debug_info", kind: PROGBITS, flags: 0x800, address: 0, data: header, link: 0, info: 0 };
        assert_eq!(lines(&file(1, 62, 0, &[section]), &Image::default()), Ok(Lines::default()));

        // The GNU form: `ZLIB`, four zero bytes, the size in big-endian.
        let data = b"ZLIB\0\0\0\0\0\0\0\x10\x78\x9c".to_vec();
        let section = Section { name: ".zdebug_info", kind: PROGBITS, flags: 0, address: 0, data, link: 0, info: 0 };
        assert_eq!(lines(&file(1, 62, 0, &[section]), &Image::default()), Ok(Lines::default()));
    }
}
