//! Object files before linking: COFF `.obj` and ELF `.o`.

use std::collections::BTreeMap;

use object::{
    Architecture, FileKind, Object, ObjectKind, ObjectSection, ObjectSymbol, Relocation, RelocationKind,
    RelocationTarget, SectionFlags, SymbolKind, SymbolSection, elf, pe,
};

use super::{Known, LoadError};
use crate::model::{Image, Segment};

const BASE: u64 = 0x1_0000;
/// Sections are at least this aligned and at least this far apart, and so are the symbols from outside.
const STEP: u64 = 16;
/// A section header can claim any size for memory that the file does not hold.
const ZERO_LIMIT: usize = 64 << 20;

/// Where a section of the file is in the image.
struct Placed {
    address: u64,
    /// Into the segments.
    segment: usize,
}

pub(super) fn load(file: &[u8]) -> Result<Image, LoadError> {
    if !matches!(FileKind::parse(file), Ok(FileKind::Elf32 | FileKind::Elf64 | FileKind::Coff | FileKind::CoffBig)) {
        return Err(LoadError::Format);
    }
    let object = object::File::parse(file).map_err(|_| LoadError::Damaged("object file headers"))?;
    if object.kind() != ObjectKind::Relocatable {
        return Err(LoadError::Format);
    }
    if object.architecture() != Architecture::X86_64 {
        return Err(LoadError::Machine);
    }

    // One limit for all, as many headers can name the same bytes of the file.
    let mut budget = file.len().saturating_add(ZERO_LIMIT);
    let mut end = BASE;
    let mut segments: Vec<Segment> = Vec::new();
    let mut placed = BTreeMap::new();
    for section in object.sections() {
        let Some((executable, writable)) = protection(&section) else {
            continue;
        };
        let size = usize::try_from(section.size()).unwrap_or(usize::MAX).min(budget);
        budget -= size;
        let align = section.align().clamp(STEP, 1 << 20).next_power_of_two();
        let address = end.next_multiple_of(align);
        end = address + size as u64 + STEP;
        let data = section.data().map_err(|_| LoadError::Damaged("object file section"))?;
        let mut bytes = data.get(..size.min(data.len())).unwrap_or_default().to_vec();
        bytes.resize(size, 0);
        placed.insert(section.index().0, Placed { address, segment: segments.len() });
        segments.push(Segment { address, bytes, executable, writable });
    }

    // A round address, well past the sections and still within reach of a 32-bit displacement.
    let mut outside = (end + 0x100_0000).next_multiple_of(0x1000_0000);
    let mut targets = BTreeMap::new();
    let mut names = BTreeMap::new();
    let mut functions = Vec::new();
    for symbol in object.symbols() {
        let name = symbol.name_bytes().ok().filter(|name| !name.is_empty());
        let name = name.map(|name| String::from_utf8_lossy(name).into_owned());
        let section = symbol.section();
        // A weak external of COFF has no section that the object crate knows.
        let external = matches!(section, SymbolSection::Undefined | SymbolSection::Common)
            || (section == SymbolSection::Unknown && symbol.is_weak());
        let address = if external {
            let address = outside;
            outside += STEP;
            if let Some(name) = name {
                names.entry(address).or_insert(name);
            }
            address
        } else if let SymbolSection::Section(index) = section {
            let Some(place) = placed.get(&index.0) else {
                continue;
            };
            // A section of an unlinked file is at 0, so this is the offset in it.
            let address = place.address.wrapping_add(symbol.address());
            let code = segments.get(place.segment).is_some_and(|segment| segment.executable);
            if symbol.kind() == SymbolKind::Text && code {
                if let Some(name) = &name {
                    names.entry(address).or_insert_with(|| name.clone());
                }
                let size = Some(symbol.size()).filter(|&size| size != 0);
                functions.push(Known { address, size, name });
            }
            address
        } else if section == SymbolSection::Absolute {
            symbol.address()
        } else {
            continue;
        };
        targets.insert(symbol.index().0, address);
    }

    for section in object.sections() {
        let Some(place) = placed.get(&section.index().0) else {
            continue;
        };
        let Some(segment) = segments.get_mut(place.segment) else {
            continue;
        };
        for (offset, relocation) in section.relocations() {
            let target = match relocation.target() {
                RelocationTarget::Symbol(index) => targets.get(&index.0).copied(),
                RelocationTarget::Section(index) => placed.get(&index.0).map(|place| place.address),
                _ => None,
            };
            if let Some(target) = target {
                apply(segment, offset, &relocation, target);
            }
        }
    }

    let functions = super::functions(&segments, &[functions]);
    Ok(Image { base: 0, segments, functions, names })
}

/// (executable, writable) of a section that is in memory when the program runs. `None` for the others.
fn protection(section: &object::Section<'_, '_>) -> Option<(bool, bool)> {
    match section.flags() {
        SectionFlags::Elf { sh_flags, .. } => sh_flags
            .contains(elf::SHF_ALLOC)
            .then(|| (sh_flags.contains(elf::SHF_EXECINSTR), sh_flags.contains(elf::SHF_WRITE))),
        SectionFlags::Coff { characteristics } => {
            let left_out = pe::IMAGE_SCN_LNK_INFO | pe::IMAGE_SCN_LNK_REMOVE | pe::IMAGE_SCN_MEM_DISCARDABLE;
            let debug = section.name_bytes().is_ok_and(|name| name.starts_with(b".debug"));
            (!characteristics.intersects(left_out) && !debug).then(|| {
                let executable = characteristics.contains(pe::IMAGE_SCN_MEM_EXECUTE);
                (executable, characteristics.contains(pe::IMAGE_SCN_MEM_WRITE))
            })
        }
        _ => None,
    }
}

/// Writes what a linker would write. A kind that is not known leaves the bytes as they are.
fn apply(segment: &mut Segment, offset: u64, relocation: &Relocation, target: u64) {
    let relative = match relocation.kind() {
        // The image base of an object file is taken to be 0.
        RelocationKind::Absolute | RelocationKind::ImageOffset => false,
        // A GOTPCREL instruction reads the address of the symbol from a slot of the GOT. There is no GOT here, so the
        // operand names the symbol itself: `call [rip+x]` then has the address that carries the symbol's name.
        RelocationKind::Relative | RelocationKind::PltRelative | RelocationKind::GotRelative => true,
        _ => return,
    };
    let width: usize = match relocation.size() {
        32 => 4,
        64 => 8,
        _ => return,
    };
    let Ok(start) = usize::try_from(offset) else {
        return;
    };
    let Some(field) = segment.bytes.get_mut(start..).and_then(|rest| rest.get_mut(..width)) else {
        return;
    };
    // The object crate gives the -4 to -9 of REL32 to REL32_5 as the addend and leaves COFF's own in the bytes.
    let stored = match *field {
        _ if !relocation.has_implicit_addend() => 0,
        [a, b, c, d] => i64::from(i32::from_le_bytes([a, b, c, d])),
        [a, b, c, d, e, f, g, h] => i64::from_le_bytes([a, b, c, d, e, f, g, h]),
        _ => return,
    };
    let mut value = target.wrapping_add_signed(relocation.addend().wrapping_add(stored));
    if relative {
        value = value.wrapping_sub(segment.address.wrapping_add(offset));
    }
    for (to, from) in field.iter_mut().zip(value.to_le_bytes()) {
        *to = from;
    }
}

#[cfg(test)]
mod tests {
    use super::super::elf::tests::{PROGBITS, RELA, STRTAB, SYMTAB, Section, file, rela, symbols};
    use super::*;

    fn names(image: &Image) -> Vec<(u64, &str)> {
        image.names.iter().map(|(&address, name)| (address, name.as_str())).collect()
    }

    fn starts(image: &Image) -> Vec<(u64, Option<&str>)> {
        image.functions.iter().map(|f| (f.address, f.name.as_deref())).collect()
    }

    fn elf_object() -> Vec<u8> {
        // call helper; call [rip+b@GOTPCREL]; ret
        let a = vec![0xe8, 0, 0, 0, 0, 0xff, 0x15, 0, 0, 0, 0, 0xc3];
        let (symtab, strtab) = symbols(&[("a", 0x12, 1, 0, 12), ("b", 0x12, 2, 0, 1), ("helper", 0x10, 0, 0, 0)]);
        // The third relocation reaches past the section and is left alone.
        let text = rela(&[(1, 4, 3, -4), (7, 9, 2, -4), (100, 2, 2, 0)]);
        let data = rela(&[(0, 1, 2, 0)]);
        let section = |name, kind, flags, data, link, info| Section { name, kind, flags, address: 0, data, link, info };
        file(
            1,
            62,
            0,
            &[
                section(".text.a", PROGBITS, 6, a, 0, 0),
                section(".text.b", PROGBITS, 6, vec![0xc3], 0, 0),
                section(".data", PROGBITS, 3, vec![0; 8], 0, 0),
                section(".rela.text.a", RELA, 0, text, 6, 1),
                section(".rela.data", RELA, 0, data, 6, 3),
                section(".symtab", SYMTAB, 0, symtab, 7, 1),
                section(".strtab", STRTAB, 0, strtab, 0, 0),
                section(".debug_info", PROGBITS, 0, vec![1; 4], 0, 0),
            ],
        )
    }

    #[test]
    fn an_elf_object_is_laid_out_and_relocated() {
        let image = load(&elf_object()).unwrap();
        let addresses: Vec<u64> = image.segments.iter().map(|s| s.address).collect();
        assert_eq!(addresses, [0x1_0000, 0x1_0020, 0x1_0040]);
        // To 0x1000_0000 from 0x10005, and to 0x10020 from 0x1000b.
        let code = [0xe8, 0xfb, 0xff, 0xfe, 0x0f, 0xff, 0x15, 0x15, 0, 0, 0, 0xc3];
        assert_eq!(image.read(0x1_0000, 12), Some(&code[..]));
        assert_eq!(image.read(0x1_0040, 8), Some(&0x1_0020u64.to_le_bytes()[..]));
        assert_eq!(names(&image), [(0x1_0000, "a"), (0x1_0020, "b"), (0x1000_0000, "helper")]);
        assert_eq!(starts(&image), [(0x1_0000, Some("a")), (0x1_0020, Some("b"))]);
    }

    fn coff_object(machine: u16) -> Vec<u8> {
        // call helper; mov dword [rip+counter], 1; ret
        let code = [0xe8, 0, 0, 0, 0, 0xc7, 0x05, 0, 0, 0, 0, 1, 0, 0, 0, 0xc3];
        let debug = [1, 2, 3, 4];
        let code_at = 20 + 2 * 40;
        let relocations_at = code_at + code.len() as u32;
        let debug_at = relocations_at + 2 * 10;
        let symbols_at = debug_at + debug.len() as u32;

        let mut out = Vec::new();
        out.extend(machine.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        for word in [0, symbols_at, 3, 0] {
            out.extend(u32::to_le_bytes(word));
        }
        let mut header = |name: &[u8; 8], size: u32, at: u32, relocations: u32, count: u16, flags: u32| {
            out.extend(name);
            for word in [0, 0, size, at, relocations, 0] {
                out.extend(u32::to_le_bytes(word));
            }
            out.extend(count.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(flags.to_le_bytes());
        };
        header(b".text$mn", code.len() as u32, code_at, relocations_at, 2, 0x6050_0020);
        header(b".debug$S", debug.len() as u32, debug_at, 0, 0, 0x4210_0040);
        out.extend(code);
        for (at, symbol, kind) in [(1u32, 1u32, 4u16), (7, 2, 8)] {
            out.extend(at.to_le_bytes());
            out.extend(symbol.to_le_bytes());
            out.extend(kind.to_le_bytes());
        }
        out.extend(debug);
        for (name, section, kind) in [(b"kernel\0\0", 1u16, 0x20u16), (b"helper\0\0", 0, 0x20), (b"counter\0", 0, 0)] {
            out.extend(name);
            out.extend(0u32.to_le_bytes());
            out.extend(section.to_le_bytes());
            out.extend(kind.to_le_bytes());
            out.extend([2, 0]);
        }
        out.extend(4u32.to_le_bytes());
        out
    }

    #[test]
    fn a_coff_object_is_laid_out_and_relocated() {
        let image = load(&coff_object(0x8664)).unwrap();
        assert_eq!(image.segments.len(), 1);
        // The second field ends 4 bytes before its instruction does: REL32_4.
        let code = [0xe8, 0xfb, 0xff, 0xfe, 0x0f, 0xc7, 0x05, 0x01, 0x00, 0xff, 0x0f, 1, 0, 0, 0, 0xc3];
        assert_eq!(image.read(0x1_0000, 16), Some(&code[..]));
        assert_eq!(names(&image), [(0x1_0000, "kernel"), (0x1000_0000, "helper"), (0x1000_0010, "counter")]);
        assert_eq!(starts(&image), [(0x1_0000, Some("kernel"))]);
    }

    #[test]
    fn what_is_not_read() {
        assert_eq!(load(b""), Err(LoadError::Format));
        assert_eq!(load(b"not an object file"), Err(LoadError::Format));
        assert_eq!(load(&file(3, 62, 0, &[])), Err(LoadError::Format));
        assert_eq!(load(&coff_object(0xaa64)), Err(LoadError::Machine));
        assert!(load(&coff_object(0x8664)[..50]).is_err());
    }
}
