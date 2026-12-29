//! Which offsets in the code that was compiled ahead of time came from which in the IL: the sections RuntimeFunctions,
//! MethodDefEntryPoints and DebugInfo of the ReadyToRun format, as the runtime reads them.

use std::collections::BTreeMap;

use super::{Pe, u16_at, u32_at};
use crate::load::pe::X86_64_MACHINES;
use crate::model::Precompiled;

/// "RTR".
const SIGNATURE: u32 = 0x0052_5452;
const RUNTIME_FUNCTIONS: u32 = 102;
const METHOD_ENTRY_POINTS: u32 = 103;
const DEBUG_INFO: u32 = 105;
/// From this version, that of .NET 10, the offsets are packed by the bit and before it by the nibble.
const BIT_PACKED: u16 = 16;
/// Offsets in the IL from here on are marks: no instruction, the start and the end of the method.
const MARKS: u32 = 0xffff_fff0;

/// `header` is the CLI header. `None`: nothing was compiled ahead of time, or not for x86-64.
pub(super) fn read(pe: &Pe<'_>, header: &[u8]) -> Option<Precompiled> {
    let start = usize::try_from(u32_at(pe.file, 0x3c)?).ok()?;
    if !X86_64_MACHINES.contains(&u16_at(pe.file, start + 4)?) {
        return None;
    }
    let ready = pe.at(u32_at(header, 64).filter(|&rva| rva != 0)?)?;
    if u32_at(ready, 0)? != SIGNATURE {
        return None;
    }
    let version = u16_at(ready, 4)?;
    let mut sections = BTreeMap::new();
    for at in 0..u32_at(ready, 12)?.min(1000) as usize {
        let one = 16 + 12 * at;
        sections.insert(u32_at(ready, one)?, (u32_at(ready, one + 4)?, u32_at(ready, one + 8)?));
    }
    let &(table, size) = sections.get(&RUNTIME_FUNCTIONS)?;
    // Where each function starts, of 12 bytes each.
    let functions = pe.at(table)?.get(..size as usize)?.as_chunks::<12>().0;
    let begin = |index: u32| u32_at(functions.get(index as usize)?, 0);
    let entries_of = Array::parse(pe, sections.get(&METHOD_ENTRY_POINTS)?.0)?;
    let debug = Array::parse(pe, sections.get(&DEBUG_INFO)?.0)?;
    let mut found = Precompiled::default();
    for method in 0..entries_of.count {
        let Some(entry) = entries_of.get(pe, method) else { continue };
        let Some((id, _)) = unsigned(pe, entry) else { continue };
        let index = id >> if id & 1 == 0 { 1 } else { 2 };
        let Some(code) = begin(index) else { continue };
        found.entries.insert(method + 1, code);
    }
    // Also those of methods that are not named above, such as one of a type with a type argument.
    for index in 0..debug.count {
        let (Some(code), Some(entry)) = (begin(index), debug.get(pe, index)) else { continue };
        let Some((back, after)) = unsigned(pe, entry) else { continue };
        let at = if back == 0 { Some(after) } else { entry.checked_sub(back) };
        let Some(map) = at.and_then(|at| offsets(pe.at(at)?, version)) else { continue };
        found.maps.insert(code, map);
    }
    Some(found)
}

/// The number at the address and the address after it, in 1 to 5 bytes: the low bits of the first say how many.
fn unsigned(pe: &Pe<'_>, at: u32) -> Option<(u32, u32)> {
    let bytes = pe.at(at)?;
    let first = *bytes.first()?;
    let count = first.trailing_ones() + 1;
    let value = if count == 5 {
        u32_at(bytes, 1)?
    } else if count < 5 {
        let mut four = [0; 4];
        four.get_mut(..count as usize)?.copy_from_slice(bytes.get(..count as usize)?);
        u32::from_le_bytes(four) >> count
    } else {
        return None;
    };
    Some((value, at.checked_add(count)?))
}

/// A sparse list: for each 16 places the start of a tree that leads to each.
struct Array {
    start: u32,
    count: u32,
    /// How many bytes the start of a tree takes: 1, 2 or 4.
    width: u32,
}

impl Array {
    fn parse(pe: &Pe<'_>, at: u32) -> Option<Self> {
        let (value, start) = unsigned(pe, at)?;
        let width = match value & 3 {
            0 => 1,
            1 => 2,
            _ => 4,
        };
        // No file has as many as that.
        Some(Self { start, count: (value >> 2).min(1 << 22), width })
    }

    /// The address of what is at the place, when something is.
    fn get(&self, pe: &Pe<'_>, index: u32) -> Option<u32> {
        let bytes = pe.at(self.start.checked_add(self.width * (index / 16))?)?;
        let mut four = [0; 4];
        four.get_mut(..self.width as usize)?.copy_from_slice(bytes.get(..self.width as usize)?);
        let mut at = self.start.checked_add(u32::from_le_bytes(four))?;
        for bit in [8, 4, 2, 1] {
            let (node, after) = unsigned(pe, at)?;
            if index & bit != 0 {
                if node & 2 != 0 {
                    at = at.checked_add(node >> 2)?;
                    continue;
                }
            } else if node & 1 != 0 {
                at = after;
                continue;
            }
            // A leaf, which says the place that it is of.
            return (node & 3 == 0 && node >> 2 == index & 15).then_some(after);
        }
        Some(at)
    }
}

/// Numbers of 3 bits and one that says that more follow, the low half of each byte first.
struct Nibbles<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Nibbles<'_> {
    fn next(&mut self) -> Option<u32> {
        let mut value: u32 = 0;
        loop {
            let byte = *self.bytes.get(self.at / 2)?;
            let nibble = if self.at.is_multiple_of(2) { byte & 0xf } else { byte >> 4 };
            self.at += 1;
            value = value.checked_mul(8)?.checked_add(u32::from(nibble & 7))?;
            if nibble & 8 == 0 {
                return Some(value);
            }
        }
    }

    /// The bytes that are taken, of which a half counts as one.
    fn taken(&self) -> usize {
        self.at.div_ceil(2)
    }
}

/// The offsets of one method, from the data that starts with the sizes of them and of the places of the variables.
fn offsets(data: &[u8], version: u16) -> Option<Vec<(u32, u32)>> {
    let mut header = Nibbles { bytes: data, at: 0 };
    let size = header.next()? as usize;
    let _variables = header.next()?;
    let bounds = data.get(header.taken()..)?.get(..size)?;
    let mut reader = Nibbles { bytes: bounds, at: 0 };
    let count = reader.next()?.min(1 << 16);
    let mut map = Vec::with_capacity(count as usize);
    let mut native: u32 = 0;
    // What is written for an offset in the IL is 3 more than it, so that the marks are small numbers.
    let mut add = |native: u32, il: u32| {
        let il = il.wrapping_sub(3);
        if il < MARKS {
            map.push((native, il));
        }
    };
    if version < BIT_PACKED {
        for _ in 0..count {
            native = native.checked_add(reader.next()?)?;
            add(native, reader.next()?);
            // What kind of place it is.
            reader.next()?;
        }
    } else {
        let (deltas, ils) = (reader.next()?.checked_add(1)?, reader.next()?.checked_add(1)?);
        // 2 bits more say what kind of place it is.
        let width = deltas.checked_add(ils)?.checked_add(2).filter(|&width| width <= 64)?;
        let packed = bounds.get(reader.taken()..)?;
        for entry in 0..count as usize {
            let first = entry * width as usize;
            let mut value: u64 = 0;
            for bit in 0..width as usize {
                let at = first + bit;
                value |= u64::from(packed.get(at / 8)? >> (at % 8) & 1) << bit;
            }
            let delta = (value >> 2) & ((1 << deltas) - 1);
            native = native.checked_add(u32::try_from(delta).ok()?)?;
            add(native, u32::try_from(value >> (2 + deltas)).ok()?);
        }
    }
    map.sort_unstable();
    Some(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_by_the_nibble_and_by_the_bit() {
        // 4 bytes of offsets and none of variables. 2 of them, each as a delta, the IL offset and a kind: 0, 3 and 0 (at
        // 0 the IL offset 0), then 4, 8 and 0 (4 further on the IL offset 5), where 8 takes two nibbles.
        let old = [0x04, 0x02, 0x03, 0x94, 0x00];
        assert_eq!(offsets(&old, 9), Some(vec![(0, 0), (4, 5)]));
        // Widths of 3 bits for the deltas and 4 for the IL: 9 bits each, from the lowest.
        let value = |delta: u16, il: u16| delta << 2 | il << 5;
        let packed = u32::from(value(0, 3)) | u32::from(value(4, 8)) << 9;
        let mut new = vec![0x05, 0x22, 0x03];
        new.extend(&packed.to_le_bytes()[..3]);
        assert_eq!(offsets(&new, 16), Some(vec![(0, 0), (4, 5)]));
    }
}
