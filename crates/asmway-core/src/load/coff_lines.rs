//! Source lines and inlined functions from the CodeView sections of a COFF object file.

use std::collections::BTreeMap;

use object::{Object, ObjectSection, ObjectSymbol, Relocation, RelocationKind, RelocationTarget};

use super::object_file::protection;
use super::pdb_lines::{C13, Reader, Records, procedures, subsections};
use super::{LoadError, codeview_types};
use crate::model::{Image, Lines};
use crate::types::Types;

const DEBUG_S_SYMBOLS: u32 = 0xf1;
const DEBUG_S_STRINGTABLE: u32 = 0xf3;
/// The first type or ID index of `.debug$T`.
const FIRST_INDEX: u32 = 0x1000;

/// The sections with CodeView: those of symbols and lines with their addresses filled in, and the records of the types.
struct Debug<'a> {
    symbols: Vec<Vec<u8>>,
    types: Records<'a>,
    /// Where the image has each section, by its number.
    bases: BTreeMap<usize, u64>,
}

fn debug<'a>(file: &'a [u8], image: &Image) -> Result<Debug<'a>, LoadError> {
    let object = object::File::parse(file).map_err(|_| LoadError::Damaged("object file headers"))?;
    let bases = bases(&object, image);

    // Any number of headers can name the same bytes of the file.
    let mut room = file.len().saturating_mul(2);
    let mut relocations_left = file.len();
    let mut debug = Vec::new();
    let mut types: &[u8] = &[];
    for section in object.sections() {
        let name = section.name_bytes().unwrap_or_default();
        if name != b".debug$S" && name != b".debug$T" {
            continue;
        }
        let data = section.data().map_err(|_| LoadError::Damaged("CodeView section"))?;
        if name == b".debug$T" {
            types = data.strip_prefix(&4u32.to_le_bytes()).unwrap_or_default();
            continue;
        }
        let Some(left) = room.checked_sub(data.len()) else { break };
        room = left;
        let mut data = data.to_vec();
        for (offset, relocation) in section.relocations() {
            let Some(left) = relocations_left.checked_sub(1) else { break };
            relocations_left = left;
            relocate(&object, &mut data, offset, &relocation);
        }
        debug.push(data);
    }
    Ok(Debug { symbols: debug, types: Records::numbered(FIRST_INDEX, types), bases })
}

/// The types and the variables, for what `load` gives for the same file.
pub(super) fn types(file: &[u8], image: &Image) -> Result<Types, LoadError> {
    let Debug { symbols, types, bases } = debug(file, image)?;
    let mut reader = codeview_types::Reader::new(types, image.arch);
    for data in &symbols {
        let Some(data) = data.strip_prefix(&4u32.to_le_bytes()) else { continue };
        for (_, content) in subsections(data).filter(|(kind, _)| *kind == DEBUG_S_SYMBOLS) {
            reader.symbols(content, |section, offset| bases.get(&usize::from(section))?.checked_add(u64::from(offset)));
        }
    }
    Ok(reader.finish())
}

/// `image` is what `load` gives for the same file.
pub(super) fn lines(file: &[u8], image: &Image) -> Result<Lines, LoadError> {
    let Debug { symbols: debug, types: records, bases } = debug(file, image)?;

    // Each COMDAT function has a section of its own, whose file numbers and inlinees are those of the object.
    let mut strings: &[u8] = &[];
    let mut c13 = C13::default();
    let mut found = Vec::new();
    for data in &debug {
        let Some(data) = data.strip_prefix(&4u32.to_le_bytes()) else { continue };
        for (kind, content) in subsections(data) {
            match kind {
                DEBUG_S_SYMBOLS => found.extend(procedures(content)),
                DEBUG_S_STRINGTABLE => strings = content,
                _ => c13.add(kind, content),
            }
        }
    }

    let mut reader = Reader::new(strings, records.clone(), records, file.len());
    reader.unit(found, c13, |section, offset| bases.get(&usize::from(section))?.checked_add(u64::from(offset)));
    Ok(reader.finish())
}

/// The address of each section that is in the image, by its number.
fn bases(object: &object::File<'_>, image: &Image) -> BTreeMap<usize, u64> {
    // The segments are the sections that are in memory, in the order of the file.
    let in_memory = object.sections().filter(|section| protection(section).is_some());
    in_memory.zip(&image.segments).map(|(section, segment)| (section.index().0, segment.address)).collect()
}

/// Turns an address field into the offset in the section of its symbol, or into the number of that section.
fn relocate(object: &object::File<'_>, data: &mut [u8], offset: u64, relocation: &Relocation) {
    let RelocationTarget::Symbol(index) = relocation.target() else { return };
    let Ok(symbol) = object.symbol_by_index(index) else { return };
    let Some(rest) = usize::try_from(offset).ok().and_then(|start| data.get_mut(start..)) else { return };
    match relocation.kind() {
        RelocationKind::SectionOffset if relocation.size() == 32 => {
            let Some(field) = rest.first_chunk_mut::<4>() else { return };
            // A section of an unlinked file is at 0, so the address of a symbol is its offset.
            let at = u32::try_from(symbol.address()).unwrap_or(u32::MAX);
            *field = u32::from_le_bytes(*field).saturating_add(at).to_le_bytes();
        }
        RelocationKind::SectionIndex => {
            let Some(field) = rest.first_chunk_mut::<2>() else { return };
            // 0 is no section.
            let number = symbol.section_index().and_then(|section| u16::try_from(section.0).ok());
            *field = number.unwrap_or(0).to_le_bytes();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Frame, Ranges};

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn halves(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn record(kind: u16, payload: &[u8]) -> Vec<u8> {
        [halves(&[u16::try_from(payload.len() + 2).unwrap(), kind]), payload.to_vec()].concat()
    }

    fn subsection(kind: u32, content: &[u8]) -> Vec<u8> {
        let mut bytes = [words(&[kind, u32::try_from(content.len()).unwrap()]), content.to_vec()].concat();
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        bytes
    }

    /// Name, content, flags and relocations as (offset, kind). Every relocation names the one symbol.
    type Section<'a> = (&'a [u8; 8], Vec<u8>, u32, Vec<(usize, u16)>);

    /// A COFF object whose symbol is at 0x10 of the first section.
    fn coff(sections: &[Section<'_>]) -> Vec<u8> {
        let mut at = 20 + 40 * sections.len();
        let mut headers: Vec<u8> = Vec::new();
        let mut body: Vec<u8> = Vec::new();
        for (name, data, flags, relocations) in sections {
            let relocations_at = at + data.len();
            headers.extend(*name);
            let place = [data.len(), at, relocations_at].map(|v| u32::try_from(v).unwrap());
            headers.extend(words(&[0, 0, place[0], place[1], place[2], 0]));
            headers.extend(halves(&[u16::try_from(relocations.len()).unwrap(), 0]));
            headers.extend(words(&[*flags]));
            body.extend(data);
            for &(offset, kind) in relocations {
                body.extend(words(&[u32::try_from(offset).unwrap(), 0]));
                body.extend(halves(&[kind]));
            }
            at = relocations_at + 10 * relocations.len();
        }
        let mut file = halves(&[0x8664, u16::try_from(sections.len()).unwrap()]);
        file.extend(words(&[0, u32::try_from(at).unwrap(), 1, 0]));
        file.extend(headers);
        file.extend(body);
        file.extend(b"kernel\0\0");
        file.extend(words(&[0x10]));
        file.extend(halves(&[1, 0x20]));
        file.extend([2, 0]);
        file.extend(words(&[4]));
        file
    }

    /// `kernel` of 0x20 bytes with `kernel::inner` inlined, in a section of its own as for a COMDAT function.
    fn sample() -> Vec<u8> {
        let shared = [
            words(&[4]),
            subsection(DEBUG_S_STRINGTABLE, b"\0a.rs\0"),
            subsection(0xf4, &words(&[1, 0])),
            subsection(0xf6, &words(&[0, 0x1001, 0, 100])),
        ]
        .concat();
        let types = [
            words(&[4]),
            record(0x1605, &[words(&[0]), b"kernel\0".to_vec()].concat()),
            record(0x1601, &[words(&[0x1000, 0]), b"inner\0".to_vec()].concat()),
        ]
        .concat();
        let procedure = [words(&[0, 0, 0, 0x20, 0, 0, 0, 0]), halves(&[0]), vec![0], b"kernel\0".to_vec()].concat();
        let symbols = [
            record(0x1147, &procedure),
            record(0x114d, &[words(&[0, 0, 0x1001]), vec![11, 0x28, 4, 0x10]].concat()),
            record(0x114e, &[]),
            record(0x114f, &[]),
        ]
        .concat();
        let symbols = [words(&[4]), subsection(DEBUG_S_SYMBOLS, &symbols)].concat();
        let table = words(&[0, 0, 0x20, 0, 3, 36, 0, 10, 8, 11, 0x18, 12]);
        let lines = symbols.len() + 8;
        // SECREL and SECTION of the procedure and of the line table.
        let relocations = vec![(44, 0x0b), (48, 0x0a), (lines, 0x0b), (lines + 4, 0x0a)];
        let function = [symbols, subsection(0xf2, &table)].concat();
        coff(&[
            (b".text$mn", vec![0xc3; 0x40], 0x6050_0020, Vec::new()),
            (b".debug$S", shared, 0x4210_0040, Vec::new()),
            (b".debug$T", types, 0x4210_0040, Vec::new()),
            (b".debug$S", function, 0x4210_1040, relocations),
        ])
    }

    fn frame(line: u32, function: usize) -> Frame {
        Frame { file: Some(0), line, function: Some(function) }
    }

    fn range(address: u64, end: u64, frames: &[Frame]) -> (u64, u64, Vec<Frame>) {
        (address, end, frames.to_vec())
    }

    #[test]
    fn reads_relocated_lines_and_an_inline_site_across_sections() {
        let file = sample();
        let image = crate::load::load(&file, None).unwrap();
        let found = lines(&file, &image).unwrap();
        assert_eq!(found.files, ["a.rs"]);
        assert_eq!(found.functions, ["kernel", "kernel::inner"]);
        assert_eq!(
            found.ranges,
            Ranges::of([
                range(0x1_0010, 0x1_0018, &[frame(10, 0)]),
                range(0x1_0018, 0x1_0028, &[frame(101, 1), frame(11, 0)]),
                range(0x1_0028, 0x1_0030, &[frame(12, 0)]),
            ])
        );
    }

    #[test]
    fn an_object_without_debug_sections_has_no_lines() {
        let file = coff(&[(b".text$mn", vec![0xc3], 0x6050_0020, Vec::new())]);
        let image = crate::load::load(&file, None).unwrap();
        assert_eq!(lines(&file, &image), Ok(Lines::default()));
    }

    #[test]
    fn survives_cuts_and_flipped_bytes() {
        let file = sample();
        let image = crate::load::load(&file, None).unwrap();
        assert_eq!(lines(b"junk", &image), Err(LoadError::Damaged("object file headers")));
        for len in 0..file.len() {
            let _ = lines(&file[..len], &image);
        }
        for at in 0..file.len() {
            let mut damaged = file.clone();
            damaged[at] = 0xff;
            let _ = lines(&damaged, &image);
        }
    }
}
