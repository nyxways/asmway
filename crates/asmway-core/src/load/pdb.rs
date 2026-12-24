//! Function names and ranges from a PDB.

use std::collections::BTreeMap;
use std::io::Cursor;

use pdb::{FallibleIterator, PDB, StreamIndex, SymbolData};

use super::{Known, LoadError};

/// What ties a PDB to its image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Identity {
    /// As the bytes are in the image's CodeView record.
    pub guid: [u8; 16],
    pub age: u32,
}

type Reader<'s> = PDB<'s, Cursor<&'s [u8]>>;

#[derive(Default)]
struct Entry {
    size: Option<u64>,
    /// (not public, not mangled, name): the smallest is the name of the address.
    name: Option<(bool, bool, String)>,
}

/// The functions of the PDB with addresses for an image at `base`. An `image` that does not fit is `OtherBuild`.
pub(super) fn functions(debug: &[u8], base: u64, image: Option<Identity>) -> Result<Vec<Known>, LoadError> {
    let mut pdb = PDB::open(Cursor::new(debug)).map_err(|_| LoadError::Damaged("PDB"))?;
    let info = pdb.pdb_information().map_err(|_| LoadError::Damaged("PDB information"))?;
    let dbi = pdb.debug_information().map_err(|_| LoadError::Damaged("PDB debug information"))?;
    if let Some(image) = image {
        // The linker raises the age of the DBI stream, which need not be the one of the information stream.
        let age_fits = image.age == info.age || Some(image.age) == dbi.age();
        if info.guid.to_bytes_le() != image.guid || !age_fits {
            return Err(LoadError::OtherBuild);
        }
    }

    let sections = section_starts(&mut pdb)?;
    let address = |section: u16, offset: u32| {
        let start = sections.get(usize::from(section).checked_sub(1)?)?;
        base.checked_add(u64::from(start.checked_add(offset)?))
    };
    let mut entries = BTreeMap::new();

    let symbols = pdb.global_symbols().map_err(|_| LoadError::Damaged("PDB public symbols"))?;
    let mut publics = symbols.iter();
    while let Some(symbol) = publics.next().map_err(|_| LoadError::Damaged("PDB public symbols"))? {
        // Kinds that the crate does not know are no damage.
        if let Ok(SymbolData::Public(public)) = symbol.parse()
            && public.function
            && let Some(at) = address(public.offset.section, public.offset.offset)
        {
            add(&mut entries, at, None, true, public.name.to_string().into_owned());
        }
    }

    let mut modules = dbi.modules().map_err(|_| LoadError::Damaged("PDB modules"))?;
    while let Some(module) = modules.next().map_err(|_| LoadError::Damaged("PDB modules"))? {
        let Ok(Some(info)) = pdb.module_info(&module) else { continue };
        let Ok(mut symbols) = info.symbols() else { continue };
        // Held back until the whole stream has been read, so that a damaged one gives nothing.
        let mut procedures = Vec::new();
        let whole = loop {
            match symbols.next() {
                Ok(Some(symbol)) => {
                    if let Ok(SymbolData::Procedure(procedure)) = symbol.parse()
                        && let Some(at) = address(procedure.offset.section, procedure.offset.offset)
                    {
                        procedures.push((at, u64::from(procedure.len), procedure.name.to_string().into_owned()));
                    }
                }
                Ok(None) => break true,
                Err(_) => break false,
            }
        };
        if whole {
            for (at, size, name) in procedures {
                add(&mut entries, at, Some(size), false, name);
            }
        }
    }

    Ok(entries
        .into_iter()
        .map(|(address, entry)| Known { address, size: entry.size, name: entry.name.map(|(_, _, name)| name) })
        .collect())
}

fn add(entries: &mut BTreeMap<u64, Entry>, address: u64, size: Option<u64>, public: bool, name: String) {
    let entry = entries.entry(address).or_default();
    entry.size = entry.size.max(size);
    if name.is_empty() {
        return;
    }
    let mangled = ["_R", "_ZN", "?"].iter().any(|prefix| name.starts_with(prefix));
    let candidate = (!public, !mangled, name);
    if entry.name.as_ref().is_none_or(|held| candidate < *held) {
        entry.name = Some(candidate);
    }
}

/// The address of each section, relative to the image base.
///
/// The `pdb` crate's address map and its search for the section headers add numbers from the file without a check,
/// which panics on a damaged one. So the sizes are checked here first, and the addresses are added by the caller.
fn section_starts(pdb: &mut Reader<'_>) -> Result<Vec<u32>, LoadError> {
    const DAMAGED: LoadError = LoadError::Damaged("PDB section headers");
    let stream = pdb.raw_stream(StreamIndex(3)).map_err(|_| DAMAGED)?.ok_or(DAMAGED)?;
    let bytes = stream.as_slice();
    let field = |at: usize| {
        let (four, _) = bytes.get(at..)?.split_first_chunk::<4>()?;
        Some(u32::from_le_bytes(*four))
    };
    // The sizes of the parts between the 64 bytes of the header and the debug header, in the header's order.
    let before =
        [24, 28, 32, 36, 40, 52].into_iter().try_fold(0u32, |sum, at| sum.checked_add(field(at)?)).ok_or(DAMAGED)?;
    let debug_header = usize::try_from(before)
        .ok()
        .and_then(|before| bytes.get(before.checked_add(64)?..))
        .and_then(|rest| rest.get(..usize::try_from(field(48)?).ok()?))
        .ok_or(DAMAGED)?;
    // Its eleventh stream number is there when a tool moved the code after linking. Neither rustc nor a linker does,
    // and the addresses would be wrong without the map.
    if debug_header.get(20..22).is_some_and(|index| index != [0xff, 0xff]) {
        return Err(LoadError::Damaged("PDB of an image that was rearranged after linking"));
    }
    let sections = pdb.sections().map_err(|_| DAMAGED)?.ok_or(DAMAGED)?;
    Ok(sections.iter().map(|section| section.virtual_address).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUID: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    const PAGE: usize = 4096;

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn halves(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn record(kind: u16, payload: &[u8]) -> Vec<u8> {
        [halves(&[u16::try_from(payload.len() + 2).unwrap(), kind]), payload.to_vec()].concat()
    }

    fn public(flags: u32, offset: u32, name: &str) -> Vec<u8> {
        record(0x110e, &[words(&[flags, offset]), halves(&[1]), name.as_bytes().to_vec(), vec![0]].concat())
    }

    fn procedure(kind: u16, offset: u32, len: u32, name: &str) -> Vec<u8> {
        let head = words(&[0, 0, 0, len, 0, 0, 0, offset]);
        record(kind, &[head, halves(&[1]), vec![0], name.as_bytes().to_vec(), vec![0]].concat())
    }

    fn module(stream: u16, size: usize) -> Vec<u8> {
        let mut bytes = vec![0; 32];
        bytes.extend(halves(&[0, stream]));
        bytes.extend(words(&[u32::try_from(size).unwrap(), 0, 0, 0, 0, 0, 0]));
        bytes.extend(b"m\0o\0");
        bytes
    }

    /// An MSF file with one page for each stream that is not empty.
    fn msf(streams: &[Vec<u8>]) -> Vec<u8> {
        let mut table = words(&[u32::try_from(streams.len()).unwrap()]);
        for stream in streams {
            table.extend(words(&[u32::try_from(stream.len()).unwrap()]));
        }
        let filled: Vec<&Vec<u8>> = streams.iter().filter(|s| !s.is_empty()).collect();
        for page in 0..filled.len() {
            table.extend(words(&[u32::try_from(page + 3).unwrap()]));
        }
        let mut header = b"Microsoft C/C++ MSF 7.00\r\n\x1a\x44\x53\0\0\0".to_vec();
        let last_page = u32::try_from(filled.len() + 2).unwrap();
        header.extend(words(&[4096, 1, last_page, u32::try_from(table.len()).unwrap(), 0, 1]));
        let pages = [header, words(&[2]), table];
        let mut file = Vec::new();
        for page in pages.iter().chain(filled) {
            assert!(page.len() <= PAGE);
            file.extend(page);
            file.resize(file.len().next_multiple_of(PAGE), 0);
        }
        file
    }

    /// Information age 1, DBI age 3, one section at 0x1000, two modules of which the second is cut off.
    fn sample(original_sections: u16, contribution_size: u32) -> Vec<u8> {
        let symbols = [
            public(2, 0x10, "_RNvC1a5first"),
            public(2, 0x20, "memcpy"),
            public(2, 0x20, "_RNvC1a6second"),
            public(2, 0x20, "_RNvC1a5third"),
            public(0, 0x40, "data"),
            public(2, u32::MAX, "too_far"),
        ]
        .concat();
        let local = procedure(0x1146, 0x30, 9, "a::local");
        let good = [words(&[4]), procedure(0x1110, 0x10, 7, "a::first"), local].concat();
        let bad = [words(&[4]), procedure(0x110f, 0x50, 1, "a::lost"), halves(&[0])].concat();
        let modules = [module(6, good.len()), module(7, bad.len())].concat();
        let debug_header =
            halves(&[0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 5, 0xffff, 0xffff, 0xffff, 0xffff, original_sections]);
        let mut dbi = words(&[u32::MAX, 19_990_903, 3]);
        dbi.extend(halves(&[0xffff, 0, 0xffff, 0, 4, 0]));
        dbi.extend(words(&[u32::try_from(modules.len()).unwrap(), contribution_size, 0, 0, 0, 0, 22, 0]));
        dbi.extend(halves(&[0, 0x8664]));
        dbi.extend(words(&[0]));
        dbi.extend(modules);
        dbi.extend(debug_header);
        let info = [words(&[20_000_404, 0, 1]), GUID.to_vec(), words(&[0])].concat();
        let mut section = vec![0; 40];
        section.splice(12..16, words(&[0x1000]));
        msf(&[Vec::new(), info, Vec::new(), dbi, symbols, section, good, bad])
    }

    fn known(address: u64, size: Option<u64>, name: &str) -> Known {
        Known { address, size, name: Some(name.to_owned()) }
    }

    #[test]
    fn merges_publics_and_procedures() {
        let found = functions(&sample(0xffff, 0), 0x1_4000_0000, None).unwrap();
        assert_eq!(
            found,
            vec![
                known(0x1_4000_1010, Some(7), "_RNvC1a5first"),
                known(0x1_4000_1020, None, "_RNvC1a5third"),
                known(0x1_4000_1030, Some(9), "a::local"),
            ]
        );
    }

    #[test]
    fn takes_either_age_and_the_guid_as_the_image_holds_it() {
        let file = sample(0xffff, 0);
        for age in [1, 3] {
            assert!(functions(&file, 0, Some(Identity { guid: GUID, age })).is_ok());
        }
        assert_eq!(functions(&file, 0, Some(Identity { guid: GUID, age: 2 })), Err(LoadError::OtherBuild));
        assert_eq!(functions(&file, 0, Some(Identity { guid: [0; 16], age: 1 })), Err(LoadError::OtherBuild));
    }

    #[test]
    fn leaves_out_addresses_past_the_end_of_memory() {
        assert_eq!(functions(&sample(0xffff, 0), u64::MAX, None), Ok(Vec::new()));
    }

    #[test]
    fn refuses_damaged_and_rearranged_files() {
        assert_eq!(functions(&[], 0, None), Err(LoadError::Damaged("PDB")));
        assert_eq!(functions(&[0x55; 9000], 0, None), Err(LoadError::Damaged("PDB")));
        assert!(matches!(functions(&sample(5, 0), 0, None), Err(LoadError::Damaged(_))));
        assert!(matches!(functions(&sample(0xffff, u32::MAX), 0, None), Err(LoadError::Damaged(_))));
        let file = sample(0xffff, 0);
        assert!(matches!(functions(&file[..PAGE * 4], 0, None), Err(LoadError::Damaged(_))));
    }
}
