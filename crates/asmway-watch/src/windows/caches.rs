//! The caches of the processors.

use std::collections::BTreeMap;
use std::ptr::null_mut;

use windows_sys::Win32::System::SystemInformation::{
    CacheData, CacheUnified, GetLogicalProcessorInformationEx, RelationAll, RelationCache, RelationProcessorCore,
};

use super::process::failed;
use crate::{CacheLevel, WatchError};

/// The associativity that stands for a fully associative cache.
const FULLY: u8 = 0xff;

pub(crate) fn caches() -> Result<Vec<CacheLevel>, WatchError> {
    let mut length = 0;
    // SAFETY: without a buffer the call only gives the length that is needed.
    unsafe { GetLogicalProcessorInformationEx(RelationAll, null_mut(), &mut length) };
    // Words, for the alignment of the records.
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    // SAFETY: the buffer is aligned for the records and has at least `length` bytes; the call writes no more than that.
    let got = unsafe { GetLogicalProcessorInformationEx(RelationAll, buffer.as_mut_ptr().cast(), &mut length) };
    if got == 0 {
        return Err(failed("read the caches"));
    }
    let bytes: Vec<u8> = buffer.iter().flat_map(|word| word.to_le_bytes()).take(length as usize).collect();
    Ok(levels(&bytes))
}

/// Processors of one group.
#[derive(Clone, Copy)]
struct Processors {
    group: u16,
    mask: usize,
}

impl Processors {
    /// A `GROUP_AFFINITY` at this place of a record.
    fn read(record: &[u8], at: usize) -> Option<Self> {
        let mask = usize::from_le_bytes(array(record, at)?);
        let group = u16::from_le_bytes(array(record, at.checked_add(size_of::<usize>())?)?);
        Some(Self { group, mask })
    }

    fn meets(self, other: Self) -> bool {
        self.group == other.group && self.mask & other.mask != 0
    }
}

fn array<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

/// A `CACHE_RELATIONSHIP` record. `None` for an instruction or trace cache, and for one that says too little.
fn cache(record: &[u8]) -> Option<(CacheLevel, Processors)> {
    let [level, associativity] = array(record, 8)?;
    let line = u32::from(u16::from_le_bytes(array(record, 10)?));
    let bytes = u32::from_le_bytes(array(record, 12)?);
    let kind = i32::from_le_bytes(array(record, 16)?);
    if level == 0 || (kind != CacheData && kind != CacheUnified) {
        return None;
    }
    let lines = bytes.checked_div(line)?;
    let ways = if associativity == FULLY { lines } else { u32::from(associativity) };
    if lines == 0 || ways == 0 {
        return None;
    }
    Some((CacheLevel { level, bytes: u64::from(bytes), ways, line }, Processors::read(record, 40)?))
}

/// The data and unified caches of the cores of the highest efficiency class, one for each level, from what
/// `GetLogicalProcessorInformationEx` wrote. Those are the cores that a watched program is kept on.
fn levels(mut records: &[u8]) -> Vec<CacheLevel> {
    let mut cores = Vec::new();
    let mut caches = Vec::new();
    while let Some(size) = array(records, 4) {
        let size = u32::from_le_bytes(size) as usize;
        let Some((record, rest)) = records.split_at_checked(size).filter(|_| size >= 8) else {
            break;
        };
        records = rest;
        let Some(relationship) = array(record, 0).map(i32::from_le_bytes) else {
            continue;
        };
        if relationship == RelationProcessorCore {
            if let (Some(&class), Some(processors)) = (record.get(9), Processors::read(record, 32)) {
                cores.push((class, processors));
            }
        } else if relationship == RelationCache {
            caches.extend(cache(record));
        }
    }
    let fastest = cores.iter().map(|&(class, _)| class).max();
    let mut levels: BTreeMap<u8, CacheLevel> = BTreeMap::new();
    for (found, processors) in caches {
        let near = |&(class, core): &(u8, Processors)| Some(class) == fastest && processors.meets(core);
        if !cores.is_empty() && !cores.iter().any(near) {
            continue;
        }
        // Where cores of one class differ, as with a larger L3 on one die, the largest.
        let held = levels.entry(found.level).or_insert(found);
        if found.bytes > held.bytes {
            *held = found;
        }
    }
    levels.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(relationship: i32, fields: &[(usize, &[u8])]) -> Vec<u8> {
        let mut record = vec![0; 56];
        record[..4].copy_from_slice(&relationship.to_le_bytes());
        record[4..8].copy_from_slice(&56u32.to_le_bytes());
        for &(at, bytes) in fields {
            record[at..at + bytes.len()].copy_from_slice(bytes);
        }
        record
    }

    fn core(class: u8, mask: usize) -> Vec<u8> {
        record(RelationProcessorCore, &[(9, &[class]), (32, &mask.to_le_bytes())])
    }

    fn held(level: u8, ways: u8, bytes: u32, kind: i32, mask: usize) -> Vec<u8> {
        let fields: [(usize, &[u8]); 5] = [
            (8, &[level, ways]),
            (10, &64u16.to_le_bytes()),
            (12, &bytes.to_le_bytes()),
            (16, &kind.to_le_bytes()),
            (40, &mask.to_le_bytes()),
        ];
        record(RelationCache, &fields)
    }

    fn level(level: u8, bytes: u64, ways: u32) -> CacheLevel {
        CacheLevel { level, bytes, ways, line: 64 }
    }

    #[test]
    fn data_caches_of_the_fastest_cores() {
        let records = [
            core(0, 0b10),
            held(1, 8, 32 << 10, CacheData, 0b10),
            held(2, 16, 4 << 20, CacheUnified, 0b10),
            core(1, 0b01),
            held(1, 8, 64 << 10, 1, 0b01),
            held(1, 12, 48 << 10, CacheData, 0b01),
            held(2, 16, 2 << 20, CacheUnified, 0b01),
            held(3, 12, 36 << 20, CacheUnified, 0b11),
        ]
        .concat();
        let expected = [level(1, 48 << 10, 12), level(2, 2 << 20, 16), level(3, 36 << 20, 12)];
        assert_eq!(levels(&records), expected);
    }

    #[test]
    fn fully_associative_and_the_largest_of_a_level() {
        let records = [
            held(1, FULLY, 4096, CacheData, 1),
            held(3, 16, 32 << 20, CacheUnified, 1),
            held(3, 16, 96 << 20, CacheUnified, 2),
        ]
        .concat();
        assert_eq!(levels(&records), [level(1, 4096, 64), level(3, 96 << 20, 16)]);
    }

    #[test]
    fn damage_gives_nothing() {
        assert!(levels(&[]).is_empty());
        assert!(levels(&[0; 64]).is_empty());
        assert!(levels(&[255; 64]).is_empty());
        let whole = held(1, 8, 32 << 10, CacheData, 1);
        assert!(levels(&whole[..40]).is_empty());
        assert!(levels(&held(1, 0, 32 << 10, CacheData, 1)).is_empty());
        assert!(levels(&held(1, 8, 32, CacheData, 1)).is_empty());
        let no_line = record(RelationCache, &[(8, &[1, 8]), (12, &[0, 128])]);
        assert!(levels(&no_line).is_empty());
    }
}
