//! Variables from a PDB, with their sizes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Cursor;

use pdb::PDB;

use super::Known;
use super::pdb_lines::{Bytes, Records, modules, section_starts, stream, type_name};

const S_LDATA32: u16 = 0x110c;
const S_GDATA32: u16 = 0x110d;
const S_PUB32: u16 = 0x110e;
/// In the flags of `S_PUB32`: code, or a function.
const PUBLIC_CODE: u32 = 3;

/// In the properties of a type: its size and its parts are in another record of the same name.
const FORWARD: u16 = 0x80;
/// Arrays and modifiers of a type that needs itself end here.
const MAX_DEPTH: u32 = 16;

/// The variables with addresses for an image at `base`. What is damaged gives none: the code is still true without.
pub(super) fn variables(debug: &[u8], base: u64) -> Vec<Known> {
    read(debug, base).unwrap_or_default()
}

fn read(debug: &[u8], base: u64) -> Option<Vec<Known>> {
    let mut pdb = PDB::open(Cursor::new(debug)).ok()?;
    let dbi = stream(&mut pdb, 3, debug.len())?;
    let sections = section_starts(&mut pdb, &dbi, debug.len()).ok()?;
    let type_stream = stream(&mut pdb, 2, debug.len()).unwrap_or_default();
    let types = Types::new(Records::new(&type_stream));

    let mut found = Found { types: &types, sections: &sections, base, entries: BTreeMap::new() };
    let globals = dbi.get(20..).and_then(|rest| Bytes(rest).u16())?;
    found.add(&stream(&mut pdb, globals, debug.len()).unwrap_or_default());
    // Statics inside of functions are in the modules only.
    let mut read = BTreeSet::new();
    let mut room = debug.len().saturating_mul(2);
    for module in modules(&dbi)? {
        if !read.insert(module.stream) {
            continue;
        }
        let Some(bytes) = stream(&mut pdb, module.stream, room.min(debug.len())) else { continue };
        room = room.saturating_sub(bytes.len());
        // After a signature of 4 bytes.
        found.add(bytes.get(4..module.symbols).unwrap_or_default());
    }
    let known = |(address, entry): (u64, Entry)| Known { address, size: entry.size, name: Some(entry.name.2) };
    Some(found.entries.into_iter().map(known).collect())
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
        let mut whole = HashMap::new();
        for &record in &records.items {
            if let (Some((false, size)), Some(name)) = (sized(record), type_name(record)) {
                whole.entry(name).or_insert(size);
            }
        }
        Self { records, whole }
    }

    /// In bytes.
    fn size(&self, index: u32, depth: u32) -> Option<u64> {
        if index < 0x1000 {
            return basic(index);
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
                (true, _) => *self.whole.get(type_name(record)?)?,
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

/// A number of any width. A negative one is no size.
fn number(bytes: &mut Bytes<'_>) -> Option<u64> {
    let low = |bytes: &mut Bytes<'_>| bytes.u32().map(u64::from);
    match bytes.u16()? {
        small @ 0..0x8000 => Some(small.into()),
        0x8002 => bytes.u16().map(u64::from),
        0x8004 => low(bytes),
        0x800a => Some(low(bytes)? | low(bytes)? << 32),
        _ => None,
    }
}

/// The size of a type that has no record: the kind in the low byte, and above it whether it is a pointer to that.
fn basic(index: u32) -> Option<u64> {
    match index >> 8 & 7 {
        0 => {}
        4 => return Some(4),
        6 => return Some(8),
        _ => return None,
    }
    Some(match index & 0xff {
        0x10 | 0x20 | 0x30 | 0x68 | 0x69 | 0x70 | 0x7c => 1,
        0x11 | 0x21 | 0x31 | 0x71 | 0x72 | 0x73 | 0x7a => 2,
        0x08 | 0x12 | 0x22 | 0x32 | 0x40 | 0x74 | 0x75 | 0x7b => 4,
        0x13 | 0x23 | 0x33 | 0x41 | 0x76 | 0x77 => 8,
        0x14 | 0x24 | 0x78 | 0x79 => 16,
        _ => return None,
    })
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
