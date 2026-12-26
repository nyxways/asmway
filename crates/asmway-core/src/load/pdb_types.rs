//! Variables from a PDB, with their sizes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use super::Known;
use super::codeview_types::{Reader, basic_size, size as number};
use super::msf::Container;
use super::pdb_lines::{Bytes, Records, modules, section_starts, type_key};
use crate::model::Arch;

pub(super) const S_LDATA32: u16 = 0x110c;
pub(super) const S_GDATA32: u16 = 0x110d;
const S_PUB32: u16 = 0x110e;
/// In the flags of `S_PUB32`: code, or a function.
const PUBLIC_CODE: u32 = 3;

/// In the properties of a type: its size and its parts are in another record of the same name.
pub(super) const FORWARD: u16 = 0x80;
/// Arrays and modifiers of a type that needs itself end here.
const MAX_DEPTH: u32 = 16;

/// The variables with addresses for an image at `base`. What is damaged gives none: the code is still true without.
pub(super) fn variables(debug: &[u8], base: u64) -> Vec<Known> {
    read(debug, base).unwrap_or_default()
}

fn read(debug: &[u8], base: u64) -> Option<Vec<Known>> {
    let (type_stream, symbols) = streams(debug)?;
    let types = Types::new(Records::new(&type_stream));
    let mut found = Found { types: &types, sections: &symbols.sections, base, entries: BTreeMap::new() };
    symbols.lists().for_each(|list| found.add(list));
    let known = |(address, entry): (u64, Entry)| Known { address, size: entry.size, name: Some(entry.name.2) };
    Some(found.entries.into_iter().map(known).collect())
}

/// The types and the variables of functions, for an image at `base`.
pub(super) fn types(debug: &[u8], base: u64, arch: Arch) -> Option<crate::types::Types> {
    let (type_stream, symbols) = streams(debug)?;
    let mut reader = Reader::new(Records::new(&type_stream), arch);
    for list in symbols.lists() {
        reader.symbols(list, |section, offset| {
            let start = symbols.sections.get(usize::from(section).checked_sub(1)?)?;
            base.checked_add(start.checked_add(offset)?.into())
        });
    }
    Some(reader.finish())
}

struct Symbols<'s> {
    /// Where each section starts.
    sections: Vec<u32>,
    /// The global ones, then those of each module.
    streams: Vec<(Cow<'s, [u8]>, Range<usize>)>,
}

impl Symbols<'_> {
    fn lists(&self) -> impl Iterator<Item = &[u8]> {
        self.streams.iter().filter_map(|(stream, part)| stream.get(part.clone()))
    }
}

/// The stream of the types, and the symbols.
fn streams(debug: &[u8]) -> Option<(Cow<'_, [u8]>, Symbols<'_>)> {
    let pdb = Container::open(debug)?;
    let dbi = pdb.stream(3, debug.len())?;
    let sections = section_starts(&pdb, &dbi, debug.len()).ok()?;
    let types = pdb.stream(2, debug.len()).unwrap_or_default();
    let globals = dbi.get(20..).and_then(|rest| Bytes(rest).u16())?;
    let all = pdb.stream(globals, debug.len()).unwrap_or_default();
    let end = all.len();
    let mut streams = vec![(all, 0..end)];
    // Statics inside of functions are in the modules only.
    let mut read = BTreeSet::new();
    let mut room = debug.len().saturating_mul(2);
    for module in modules(&dbi)? {
        if !read.insert(module.stream) {
            continue;
        }
        let Some(bytes) = pdb.stream(module.stream, room.min(debug.len())) else { continue };
        room = room.saturating_sub(bytes.len());
        // After a signature of 4 bytes.
        let end = module.symbols.min(bytes.len());
        streams.push((bytes, 4..end));
    }
    Some((types, Symbols { sections, streams }))
}

struct Entry {
    size: Option<u64>,
    /// (not public, not mangled, name): the smallest is the name of the address, as for functions.
    name: (bool, bool, String),
}

struct Found<'a> {
    types: &'a Types<'a>,
    sections: &'a [u32],
    base: u64,
    entries: BTreeMap<u64, Entry>,
}

impl Found<'_> {
    fn add(&mut self, symbols: &[u8]) {
        for record in Records::numbered(0, symbols).items {
            self.one(record);
        }
    }

    fn one(&mut self, record: &[u8]) -> Option<()> {
        let mut bytes = Bytes(record);
        let kind = bytes.u16().filter(|kind| [S_LDATA32, S_GDATA32, S_PUB32].contains(kind))?;
        let (first, offset, section, name) = (bytes.u32()?, bytes.u32()?, bytes.u16()?, bytes.cstr()?);
        let public = kind == S_PUB32;
        // A slot of the import table has the name of what is imported.
        if name.is_empty() || name.starts_with(b"__imp_") || (public && first & PUBLIC_CODE != 0) {
            return None;
        }
        let start = self.sections.get(usize::from(section).checked_sub(1)?)?;
        let address = self.base.checked_add(start.checked_add(offset)?.into())?;
        let size = if public { None } else { self.types.size(first, 0) };
        let mangled = [&b"_R"[..], b"_ZN", b"?"].iter().any(|prefix| name.starts_with(prefix));
        let name = (!public, !mangled, String::from_utf8_lossy(name).into_owned());
        let entry = self.entries.entry(address).or_insert_with(|| Entry { size: None, name: name.clone() });
        entry.size = entry.size.max(size);
        if name < entry.name {
            entry.name = name;
        }
        Some(())
    }
}

struct Types<'a> {
    records: Records<'a>,
    /// The size of each class and union that is there in full, by its name.
    whole: HashMap<&'a [u8], u64>,
}

impl<'a> Types<'a> {
    fn new(records: Records<'a>) -> Self {
        // As for the types.
        let mut whole = HashMap::with_capacity(records.items.len() / 4);
        for &record in &records.items {
            if let (Some((false, size)), Some(name)) = (sized(record), type_key(record)) {
                whole.entry(name).or_insert(size);
            }
        }
        Self { records, whole }
    }

    /// In bytes.
    fn size(&self, index: u32, depth: u32) -> Option<u64> {
        if index < 0x1000 {
            return basic_size(index);
        }
        if depth == MAX_DEPTH {
            return None;
        }
        let record = self.records.get(index)?;
        let mut bytes = Bytes(record);
        let size = match bytes.u16()? {
            // LF_MODIFIER: const, volatile.
            0x1001 => self.size(bytes.u32()?, depth + 1)?,
            // LF_POINTER.
            0x1002 => {
                bytes.u32()?;
                u64::from(bytes.u32()? >> 13 & 0x3f)
            }
            // LF_ARRAY.
            0x1503 => {
                bytes.take(8)?;
                number(&mut bytes)?
            }
            // LF_ENUM.
            0x1507 => {
                bytes.take(4)?;
                self.size(bytes.u32()?, depth + 1)?
            }
            _ => match sized(record)? {
                (true, _) => *self.whole.get(type_key(record)?)?,
                (false, size) => size,
            },
        };
        (size > 0).then_some(size)
    }
}

/// Whether a class or a union is only named here, and its size.
fn sized(record: &[u8]) -> Option<(bool, u64)> {
    let mut bytes = Bytes(record);
    let kind = bytes.u16()?;
    bytes.u16()?;
    let forward = bytes.u16()? & FORWARD != 0;
    bytes.take(match kind {
        0x1504 | 0x1505 | 0x1519 => 12,
        0x1506 => 4,
        _ => return None,
    })?;
    Some((forward, number(&mut bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn halves(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn record(kind: u16, payload: &[Vec<u8>]) -> Vec<u8> {
        let payload = payload.concat();
        [halves(&[u16::try_from(payload.len() + 2).unwrap(), kind]), payload].concat()
    }

    /// A structure with a size below 0x8000.
    fn class(property: u16, size: u16, name: &[u8]) -> Vec<u8> {
        record(0x1505, &[halves(&[1, property]), words(&[0, 0, 0]), halves(&[size]), name.to_vec(), vec![0]])
    }

    #[test]
    fn sizes_of_types() {
        let list = [
            class(FORWARD, 0, b"Header"),
            class(0, 24, b"Header"),
            record(0x1001, &[words(&[0x1000]), halves(&[1])]),
            record(0x1002, &[words(&[0x1000, 8 << 13])]),
            record(0x1503, &[words(&[0x1001, 0x23]), halves(&[0x8004]), words(&[0x1_0000]), vec![0]]),
            record(0x1507, &[halves(&[2, 0]), words(&[0x20, 0]), b"Kind\0".to_vec()]),
            class(FORWARD, 0, b"Nowhere"),
            // A modifier of itself.
            record(0x1001, &[words(&[0x1007]), halves(&[1])]),
            // Cut off.
            record(0x1503, &[words(&[1])]),
        ]
        .concat();
        let types = Types::new(Records::numbered(0x1000, &list));
        let sizes: Vec<Option<u64>> = (0x1000..0x100a).map(|index| types.size(index, 0)).collect();
        assert_eq!(sizes, [Some(24), Some(24), Some(24), Some(8), Some(0x1_0000), Some(1), None, None, None, None]);
        // u64, a pointer to it, void, and a kind that is not known.
        assert_eq!([0x23, 0x623, 0x03, 0xff].map(|index| types.size(index, 0)), [Some(8), Some(8), None, None]);
    }

    #[test]
    fn variables_of_a_symbol_stream() {
        let symbol = |kind, first: u32, offset: u32, section: u16, name: &[u8]| {
            record(kind, &[words(&[first, offset]), halves(&[section]), name.to_vec(), vec![0]])
        };
        let symbols = [
            symbol(S_GDATA32, 0x23, 0x10, 1, b"a::COUNT"),
            symbol(S_PUB32, 0, 0x10, 1, b"_RNvC1a5COUNT"),
            symbol(S_LDATA32, 0x20, 0x18, 1, b"own"),
            symbol(S_PUB32, 2, 0x20, 1, b"function"),
            symbol(S_PUB32, 0, 0x28, 1, b"__imp_free"),
            symbol(S_LDATA32, 0x20, 0x18, 9, b"no section"),
        ]
        .concat();
        let types = Types::new(Records::numbered(0x1000, &[]));
        let mut found = Found { types: &types, sections: &[0x1000], base: 0x40_0000, entries: BTreeMap::new() };
        found.add(&symbols);
        let entries: Vec<_> =
            found.entries.iter().map(|(at, entry)| (*at, entry.size, entry.name.2.as_str())).collect();
        assert_eq!(entries, [(0x40_1010, Some(8), "_RNvC1a5COUNT"), (0x40_1018, Some(1), "own")]);
    }
}
