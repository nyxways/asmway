//! A model of the caches, run over a trace.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use super::trace::Access;
use crate::model::Body;

/// Instructions that the text lists.
const LISTED: usize = 10;
/// Different steps of one instruction that are counted at a time.
const STEPS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub bytes: u64,
    pub ways: u32,
}

/// L1 data, L2 and L3. All have the same line size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caches {
    pub line: u64,
    pub levels: Vec<Level>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    /// Of the instruction.
    pub at: u64,
    pub accesses: u64,
    /// One for each level: accesses that got as far as the level and did not find the line there.
    pub misses: Vec<u64>,
    /// The step between one access and the next of this instruction that is there most often, in bytes.
    pub stride: Option<i64>,
}

/// One level, with the lines of each set that was touched, the latest used first.
struct Cache {
    sets: u64,
    ways: usize,
    held: HashMap<u64, Vec<u64>>,
}

impl Cache {
    fn new(level: Level, line: u64) -> Self {
        let sets = level.bytes.checked_div(line.saturating_mul(u64::from(level.ways))).unwrap_or(0);
        Self { sets, ways: usize::try_from(level.ways).unwrap_or(usize::MAX), held: HashMap::new() }
    }

    /// Whether the line was there, and the line that had to make room for it.
    fn take(&mut self, line: u64) -> (bool, Option<u64>) {
        // A level without a set holds nothing.
        let Some(number) = line.checked_rem(self.sets) else {
            return (false, None);
        };
        let set = self.held.entry(number).or_default();
        if let Some(found) = set.iter().position(|&held| held == line) {
            if let Some(newer) = set.get_mut(..=found) {
                newer.rotate_right(1);
            }
            return (true, None);
        }
        set.insert(0, line);
        let out = if set.len() > self.ways { set.pop() } else { None };
        (false, out)
    }

    fn remove(&mut self, line: u64) {
        let number = line.checked_rem(self.sets);
        if let Some(set) = number.and_then(|number| self.held.get_mut(&number)) {
            set.retain(|&held| held != line);
        }
    }
}

/// Marks in `missed` the levels that were asked for the line and did not have it.
fn touch(levels: &mut [Cache], line: u64, missed: &mut [bool]) {
    for (number, mark) in missed.iter_mut().enumerate() {
        let Some((inner, rest)) = levels.split_at_mut_checked(number) else {
            return;
        };
        let Some(level) = rest.first_mut() else {
            return;
        };
        let (hit, out) = level.take(line);
        if hit {
            return;
        }
        *mark = true;
        // Inclusive: what leaves a level leaves the levels inside it too.
        if let Some(out) = out {
            for cache in inner {
                cache.remove(out);
            }
        }
    }
}

/// The numbers of the first and the last line that the access touches. `line` is not 0.
fn lines(access: &Access, line: u64) -> std::ops::RangeInclusive<u64> {
    let last = access.address.saturating_add(u64::from(access.size.saturating_sub(1)));
    access.address / line..=last / line
}

#[derive(Default)]
struct Seen {
    tally: Tally,
    /// The address of the last load and of the last store, apart so that an instruction that does both has its step.
    last: [Option<u64>; 2],
    steps: Vec<(i64, u64)>,
}

/// A full list gives the place of its rarest step to a new one, which inherits the count (space-saving, Metwally,
/// Agrawal and El Abbadi 2005), so a frequent step stays however late it starts.
fn count(steps: &mut Vec<(i64, u64)>, step: i64) {
    if let Some((_, count)) = steps.iter_mut().find(|(seen, _)| *seen == step) {
        *count += 1;
    } else if steps.len() < STEPS {
        steps.push((step, 1));
    } else if let Some(rarest) = steps.iter_mut().min_by_key(|(_, count)| *count) {
        *rarest = (step, rarest.1 + 1);
    }
}

/// One for each instruction, sorted by address. The caches are empty at the start.
#[must_use]
pub fn simulate(caches: &Caches, accesses: &[Access]) -> Vec<Tally> {
    let line = caches.line.max(1);
    let mut levels: Vec<Cache> = caches.levels.iter().map(|&level| Cache::new(level, line)).collect();
    let mut seen: BTreeMap<u64, Seen> = BTreeMap::new();
    let mut missed = vec![false; levels.len()];
    for access in accesses {
        let entry = seen.entry(access.at).or_insert_with(|| Seen {
            tally: Tally { at: access.at, misses: vec![0; levels.len()], ..Tally::default() },
            ..Seen::default()
        });
        missed.fill(false);
        for number in lines(access, line) {
            touch(&mut levels, number, &mut missed);
        }
        entry.tally.accesses += 1;
        for (total, &miss) in entry.tally.misses.iter_mut().zip(&missed) {
            *total += u64::from(miss);
        }
        let [load, store] = &mut entry.last;
        let last = if access.write { store } else { load };
        if let Some(before) = last.replace(access.address) {
            count(&mut entry.steps, access.address.wrapping_sub(before).cast_signed());
        }
    }
    seen.into_values()
        .map(|seen| {
            // Of equally frequent steps, the shortest one.
            let best = seen.steps.iter().max_by_key(|&&(step, count)| (count, Reverse(step.unsigned_abs()), step));
            Tally { stride: best.map(|&(step, _)| step), ..seen.tally }
        })
        .collect()
}

fn size(bytes: u64) -> String {
    if bytes.is_multiple_of(1024) { format!("{} KiB", bytes / 1024) } else { format!("{bytes} B") }
}

/// The number, from 1, of the innermost loop around the instruction.
fn loop_of(body: &Body, address: u64) -> Option<usize> {
    let at = body.cfg.insns.binary_search_by_key(&address, |i| i.address).ok()?;
    let block = body.cfg.blocks.iter().position(|b| (b.first..b.end).contains(&at))?;
    let around = body.loops.iter().enumerate().filter(|(_, l)| l.blocks.binary_search(&block).is_ok());
    around.min_by_key(|(_, l)| l.blocks.len()).map(|(number, _)| number + 1)
}

/// Says that it is simulated, then the working set and the instructions with the most misses, with their loop.
#[must_use]
pub fn text(caches: &Caches, body: &Body, accesses: &[Access]) -> String {
    let line = caches.line.max(1);
    let mut out = String::from("simulated: ");
    for (number, level) in caches.levels.iter().enumerate() {
        let _ = write!(out, "L{} {} {}-way, ", number + 1, size(level.bytes), level.ways);
    }
    let _ = writeln!(out, "{line}-byte lines");
    out.push_str("no prefetcher, caches empty at the start\n");

    let touched: BTreeSet<u64> = accesses.iter().flat_map(|access| lines(access, line)).collect();
    let tenths = (touched.len() as u64).saturating_mul(line).saturating_mul(10) / 1024;
    let _ = writeln!(out, "working set: {}.{} KiB", tenths / 10, tenths % 10);

    let mut tallies = simulate(caches, accesses);
    tallies.retain(|tally| tally.misses.iter().any(|&misses| misses > 0));
    // The outermost level first: its misses cost the most.
    tallies.sort_by(|a, b| b.misses.iter().rev().cmp(a.misses.iter().rev()).then(a.at.cmp(&b.at)));
    let start = body.cfg.insns_of(0).first().map(|i| i.address);
    for tally in tallies.iter().take(LISTED) {
        let _ = match start.and_then(|start| tally.at.checked_sub(start)) {
            Some(offset) => write!(out, "+{offset:#x}"),
            None => write!(out, "{:#x}", tally.at),
        };
        if let Some(number) = loop_of(body, tally.at) {
            let _ = write!(out, " loop L{number}");
        }
        let noun = if tally.accesses == 1 { "access" } else { "accesses" };
        let _ = write!(out, ": {} {noun}", tally.accesses);
        if let Some(stride) = tally.stride {
            let _ = write!(out, ", stride {stride}");
        }
        out.push_str(", misses");
        for (number, misses) in tally.misses.iter().enumerate() {
            let _ = write!(out, " L{} {misses}", number + 1);
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caches(levels: &[(u64, u32)]) -> Caches {
        Caches { line: 64, levels: levels.iter().map(|&(bytes, ways)| Level { bytes, ways }).collect() }
    }

    fn loads(addresses: &[u64]) -> Vec<Access> {
        addresses.iter().map(|&address| Access { at: 0x100, address, size: 4, write: false }).collect()
    }

    fn misses(caches: &Caches, accesses: &[Access]) -> Vec<u64> {
        simulate(caches, accesses).into_iter().next().map(|tally| tally.misses).unwrap_or_default()
    }

    #[test]
    fn least_recently_used_goes_first() {
        assert_eq!(misses(&caches(&[(128, 2)]), &loads(&[0, 64, 0, 128, 64])), [4]);
        assert_eq!(misses(&caches(&[(128, 2)]), &loads(&[0, 64, 0, 128, 0])), [3]);
    }

    #[test]
    fn sets_need_no_power_of_two() {
        let three = caches(&[(192, 1)]);
        assert_eq!(misses(&three, &loads(&[0, 64, 128, 0])), [3]);
        assert_eq!(misses(&three, &loads(&[0, 192, 0])), [3]);
    }

    #[test]
    fn over_a_line_end_counts_once() {
        let mut accesses = loads(&[60, 0, 64]);
        if let Some(first) = accesses.first_mut() {
            first.size = 8;
        }
        assert_eq!(misses(&caches(&[(1024, 2)]), &accesses), [1]);
    }

    #[test]
    fn what_leaves_an_outer_level_leaves_the_inner_one() {
        assert_eq!(misses(&caches(&[(128, 2), (64, 1)]), &loads(&[0, 64, 0])), [3, 3]);
        assert_eq!(misses(&caches(&[(64, 1), (128, 2)]), &loads(&[0, 64, 0])), [3, 2]);
    }

    #[test]
    fn stride_of_loads_and_stores_apart() {
        let stride = |accesses: &[Access]| simulate(&caches(&[]), accesses).first().and_then(|t| t.stride);
        assert_eq!(stride(&loads(&[0, 4, 8, 100, 104])), Some(4));
        assert_eq!(stride(&loads(&[8, 4, 0])), Some(-4));
        assert_eq!(stride(&loads(&[8])), None);
        let both: Vec<Access> = loads(&[0, 4, 8]).into_iter().flat_map(|a| [a, Access { write: true, ..a }]).collect();
        assert_eq!(stride(&both), Some(4));
        // Steps that all differ fill the list before the frequent one starts.
        let mut late: Vec<u64> = (0..40).map(|i| i * i * 1000).collect();
        late.extend((1..100).map(|i| 10_000_000 + i * 8));
        assert_eq!(stride(&loads(&late)), Some(8));
    }

    #[test]
    fn degenerate_caches_hold_nothing() {
        let odd = Caches { line: 0, levels: vec![Level { bytes: 64, ways: 0 }, Level { bytes: 0, ways: 4 }] };
        assert_eq!(misses(&odd, &loads(&[u64::MAX, u64::MAX])), [2, 2]);
        assert!(text(&odd, &Body::default(), &loads(&[u64::MAX])).starts_with("simulated: "));
    }

    #[test]
    fn says_what_missed() {
        let out = text(&caches(&[(32768, 8)]), &Body::default(), &loads(&[0, 64]));
        assert_eq!(
            out,
            "simulated: L1 32 KiB 8-way, 64-byte lines\n\
             no prefetcher, caches empty at the start\n\
             working set: 0.1 KiB\n\
             0x100: 2 accesses, stride 64, misses L1 2\n"
        );
    }
}
