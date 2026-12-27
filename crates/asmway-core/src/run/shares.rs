//! The share of the processor time that a saved profile puts on the instructions of one build.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Duration;

use super::cycles::grouped;
use super::profile::{FEW, Samples, percent, total};
use crate::diff;
use crate::model::{Body, Cfg, Finding, FunctionDiff, Image, Reason};

/// The samples of a saved profile, as far as one build is concerned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// Whether the profile was saved from this build. Only then are its samples by address.
    pub same_build: bool,
    /// All samples of all runs, in every module.
    pub total: u128,
    /// The processor time of all runs.
    pub time: Duration,
    /// Samples in this build by address. Empty for another build.
    at: BTreeMap<u64, u64>,
    /// What `place` found: the code that the time of a finding is taken from, by the addresses of the findings.
    pub(crate) around: BTreeMap<u64, Vec<(u64, u64)>>,
}

impl Profile {
    /// `samples` are by offset from the start of the program, which is loaded at `base`.
    #[must_use]
    pub fn new(samples: &Samples, base: u64, time: Duration, same_build: bool) -> Self {
        let at: BTreeMap<u64, u64> = if same_build {
            samples.at.iter().map(|(&offset, &count)| (offset.wrapping_add(base), count)).collect()
        } else {
            BTreeMap::new()
        };
        Self { same_build, total: total(samples), time, at, around: BTreeMap::new() }
    }

    /// Whether there are enough samples for the shares to tell.
    #[must_use]
    pub fn enough(&self) -> bool {
        self.total >= FEW
    }

    /// The first lines of `show` and `diff`: what was measured, and whether the shares can be told.
    #[must_use]
    pub fn head(&self) -> String {
        if !self.same_build {
            return "profile: of another build, so no shares are shown\n".to_owned();
        }
        let s = if self.total == 1 { "" } else { "s" };
        let mut head = format!(
            "profile: {} sample{s}, {} ms of processor time\n",
            grouped(self.total),
            grouped(self.time.as_millis())
        );
        if !self.enough() {
            let _ = writeln!(head, "Too few samples to tell: at least {FEW} are needed.");
        }
        head
    }

    /// The share of `count` samples of all of them, such as ` 38.2 %`.
    #[must_use]
    pub fn percent_of(&self, count: u128) -> String {
        percent(count, self.total)
    }

    /// The share of `count` samples of all of them, as a fraction to four places.
    #[must_use]
    pub fn fraction(&self, count: u128) -> f64 {
        let ten_thousandths = count.saturating_mul(10_000) / self.total.max(1);
        f64::from(u32::try_from(ten_thousandths).unwrap_or(10_000)) / 10_000.0
    }

    /// The share of the samples in the addresses from `start` up to `end`. `None` without one there.
    #[must_use]
    pub fn share(&self, start: u64, end: u64) -> Option<String> {
        self.within(start, end).filter(|&count| count > 0).map(|count| self.percent_of(count))
    }

    /// The share of the samples in some blocks of the build. `None` for another build.
    #[must_use]
    pub fn share_of_blocks(&self, cfg: &Cfg, blocks: impl IntoIterator<Item = usize>) -> Option<String> {
        self.samples_of_blocks(cfg, blocks).map(|count| self.percent_of(count))
    }

    /// The samples in some blocks of the build. `None` for another build.
    #[must_use]
    pub fn samples_of_blocks(&self, cfg: &Cfg, blocks: impl IntoIterator<Item = usize>) -> Option<u128> {
        let mut ranges = blocks.into_iter().filter_map(|block| range(cfg, block));
        ranges.try_fold(0, |sum: u128, (start, end)| Some(sum.saturating_add(self.within(start, end)?)))
    }

    /// Finds the code around the findings, whose old build is `image`.
    ///
    /// WHY: a processor stops some instructions after the slow one, and what is lost in a loop is lost in all of it. So
    /// the time of a finding is that of the innermost loop around it, or of its block outside of loops.
    pub fn place(&mut self, image: &Image, diffs: &[FunctionDiff]) {
        for diff in diffs.iter().filter(|diff| !diff.findings.is_empty()) {
            let Some(function) = diff.pair.old.and_then(|at| image.functions.get(at)) else { continue };
            let end = function.address.saturating_add(function.size);
            if self.within(function.address, end).is_none_or(|count| count == 0) {
                continue;
            }
            let body = diff::body(image, function);
            for &address in diff.findings.iter().flat_map(|finding| &finding.old_at) {
                self.around.entry(address).or_insert_with(|| around(&body, address));
            }
        }
    }

    /// The samples of a finding, by its addresses in the old build. `None` for a finding of the new build alone, and
    /// for a profile of another build.
    #[must_use]
    pub fn of_finding(&self, old_at: &[u64]) -> Option<u128> {
        if !self.same_build || old_at.is_empty() {
            return None;
        }
        let ranges: BTreeSet<(u64, u64)> =
            old_at.iter().filter_map(|at| self.around.get(at)).flatten().copied().collect();
        ranges.into_iter().try_fold(0, |sum: u128, (start, end)| Some(sum.saturating_add(self.within(start, end)?)))
    }

    /// The samples in the addresses from `start` up to `end`. `None` for another build.
    pub(crate) fn within(&self, start: u64, end: u64) -> Option<u128> {
        if !self.same_build {
            return None;
        }
        if start >= end {
            return Some(0);
        }
        Some(self.at.range(start..end).fold(0, |sum, (_, &count)| sum.saturating_add(u128::from(count))))
    }
}

fn range(cfg: &Cfg, block: usize) -> Option<(u64, u64)> {
    let insns = cfg.insns_of(block);
    let last = insns.last()?;
    Some((insns.first()?.address, last.address.saturating_add(u64::from(last.len))))
}

fn around(body: &Body, address: u64) -> Vec<(u64, u64)> {
    let cfg = &body.cfg;
    let Ok(insn) = cfg.insns.binary_search_by_key(&address, |insn| insn.address) else { return Vec::new() };
    let Some(block) = cfg.blocks.iter().position(|block| (block.first..block.end).contains(&insn)) else {
        return Vec::new();
    };
    let loops = body.loops.iter().filter(|one| one.blocks.binary_search(&block).is_ok());
    match loops.min_by_key(|one| one.blocks.len()) {
        Some(one) => one.blocks.iter().filter_map(|&block| range(cfg, block)).collect(),
        None => range(cfg, block).into_iter().collect(),
    }
}

/// Puts the findings with the most time first, and the functions with the most time in a finding first. A finding and
/// its reason stay together, and equal times keep their order.
pub fn order(diffs: &mut [FunctionDiff], profile: &Profile) {
    let time = |finding: &Finding| profile.of_finding(&finding.old_at).unwrap_or(0);
    for diff in diffs.iter_mut() {
        let mut reasons = std::mem::take(&mut diff.reasons).into_iter();
        let mut rows: Vec<(u128, Finding, Option<Reason>)> = std::mem::take(&mut diff.findings)
            .into_iter()
            .map(|finding| (time(&finding), finding, reasons.next()))
            .collect();
        rows.sort_by_key(|(time, _, _)| Reverse(*time));
        for (_, finding, reason) in rows {
            diff.findings.push(finding);
            diff.reasons.extend(reason);
        }
    }
    diffs.sort_by_key(|diff| Reverse(diff.findings.iter().map(&time).max().unwrap_or(0)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Basis, Change, FunctionPair, PairedBy, Place, Source};
    use crate::run::profile::tests::{image, samples};

    /// The program is at 0x1000; the samples are at 0x10 and 0x14 of it, and one in a.dll.
    fn profile(at: &[(u64, u64)], same_build: bool) -> Profile {
        Profile::new(&samples(at, &[("a.dll", 1)]), 0x1000, Duration::from_millis(1500), same_build)
    }

    fn finding(change: Change, old_at: &[u64]) -> Finding {
        Finding {
            change,
            place: Place::Main,
            old: 1,
            new: 0,
            old_at: old_at.to_vec(),
            new_at: vec![],
            basis: Basis::Read,
        }
    }

    #[test]
    fn the_head_says_what_was_measured_and_what_is_too_few() {
        assert_eq!(profile(&[(0x10, 300)], true).head(), "profile: 301 samples, 1,500 ms of processor time\n");
        assert_eq!(
            profile(&[(0x10, 60)], true).head(),
            "profile: 61 samples, 1,500 ms of processor time\nToo few samples to tell: at least 100 are needed.\n"
        );
        assert_eq!(profile(&[(0x10, 300)], false).head(), "profile: of another build, so no shares are shown\n");
    }

    #[test]
    fn shares_of_addresses_and_findings() {
        let measured = profile(&[(0x10, 60), (0x14, 20)], true);
        assert_eq!(measured.total, 81);
        assert_eq!(measured.within(0x1010, 0x1014), Some(60));
        assert_eq!(measured.within(0x1010, 0x1015), Some(80));
        assert_eq!(measured.within(0x1014, 0x1014), Some(0));
        assert_eq!(measured.share(0x1010, 0x1014), Some(" 74.1 %".to_owned()));
        assert_eq!(measured.fraction(60), 0.7407);

        assert_eq!(profile(&[(0x10, 60)], false).share(0x1010, 0x1011), None);
    }

    #[test]
    fn a_finding_has_the_time_of_the_loop_around_it() {
        // `kernel` has a loop from 0x1002 on, and `other` is at 0x1010.
        let image = image();
        let change = |old: usize, at: &[u64]| FunctionDiff {
            pair: FunctionPair { old: Some(old), new: Some(old), by: PairedBy::Name },
            old_name: None,
            new_name: None,
            given: None,
            findings: vec![finding(Change::Spill, at)],
            reasons: vec![],
        };
        let hits = [(0x1000, 5), (0x1002, 60), (0x1007, 20), (0x1010, 7)];
        let mut measured = Profile::new(&samples(&hits, &[]), 0, Duration::from_secs(1), true);
        measured.place(&image, &[change(0, &[0x1000, 0x1002, 0x1007]), change(1, &[0x1010])]);
        assert_eq!(measured.of_finding(&[0x1007]), Some(80));
        assert_eq!(measured.of_finding(&[0x1002, 0x1007]), Some(80));
        assert_eq!(measured.of_finding(&[0x1000]), Some(5));
        assert_eq!(measured.of_finding(&[0x1010]), Some(7));
        assert_eq!(measured.of_finding(&[]), None);
        measured.same_build = false;
        assert_eq!(measured.of_finding(&[0x1007]), None);
    }

    #[test]
    fn the_findings_with_the_most_time_come_first_with_their_reasons() {
        let reason = |line| Reason {
            old_source: vec![Source { file: "a.rs".to_owned(), line, function: None }],
            ..Reason::default()
        };
        let diff = |name: &str, findings, reasons| FunctionDiff {
            pair: FunctionPair { old: Some(0), new: Some(0), by: PairedBy::Name },
            old_name: Some(name.to_owned()),
            new_name: Some(name.to_owned()),
            given: None,
            findings,
            reasons,
        };
        let mut diffs = vec![
            diff("cold", vec![finding(Change::Branch, &[0x1010])], vec![reason(1)]),
            diff(
                "hot",
                vec![finding(Change::Branch, &[0x1010]), finding(Change::Branch, &[0x1014])],
                vec![reason(3), reason(2)],
            ),
        ];
        let mut measured = profile(&[(0x14, 60), (0x10, 20)], true);
        measured.around = [0x1010, 0x1014].map(|at| (at, vec![(at, at + 4)])).into();
        order(&mut diffs, &measured);
        let names: Vec<_> = diffs.iter().filter_map(|d| d.old_name.as_deref()).collect();
        assert_eq!(names, ["hot", "cold"]);
        let at: Vec<u64> = diffs[0].findings.iter().filter_map(|f| f.old_at.first().copied()).collect();
        assert_eq!(at, [0x1014, 0x1010]);
        let lines: Vec<u32> = diffs[0].reasons.iter().filter_map(|r| r.old_source.first()).map(|s| s.line).collect();
        assert_eq!(lines, [2, 3]);
    }
}
