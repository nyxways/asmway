//! Which findings matter most.

use std::cmp::Reverse;

use crate::model::{Basis, Change, Finding, FunctionDiff, Place, Reason};

/// Place, kind of change, basis, size of the change, amount. Smaller comes first.
type Key = (Place, u8, u8, Reverse<u32>, Reverse<u32>);

/// Puts the functions, and the findings in each of them, in the order in which someone should look at them.
pub fn sort(diffs: &mut [FunctionDiff]) {
    for diff in diffs.iter_mut() {
        sort_findings(diff);
    }
    diffs.sort_by_key(|diff| {
        let best = diff.findings.first().map(key);
        (best.is_none(), best)
    });
}

fn sort_findings(diff: &mut FunctionDiff) {
    if diff.reasons.len() == diff.findings.len() {
        let findings = std::mem::take(&mut diff.findings);
        let mut rows: Vec<(Finding, Reason)> = findings.into_iter().zip(std::mem::take(&mut diff.reasons)).collect();
        rows.sort_by_key(|(finding, _)| key(finding));
        (diff.findings, diff.reasons) = rows.into_iter().unzip();
    } else {
        // Reasons that do not match the findings one to one would end up beside the wrong ones.
        diff.reasons.clear();
        diff.findings.sort_by_key(key);
    }
}

fn key(finding: &Finding) -> Key {
    // WHY: causes before what follows from them. A call, a check and a division cost many cycles in each turn and
    // keep a loop from being vectorized; vectors are the throughput of the loop; a branch that depends on the data
    // costs a misprediction each time the guess is wrong; spills, stores and exits cost less in a turn, loads from a
    // fixed address, shuffles and conversions little; unrolling and the number of loops mostly follow from the rest.
    // A test for overlap comes with a branch.
    let change = match finding.change {
        Change::Call(_) => 0,
        Change::Check(_) => 1,
        Change::Division | Change::FloatDivision => 2,
        Change::Vector => 3,
        Change::Branch | Change::OverlapTest => 4,
        Change::Spill => 5,
        Change::FixedStore => 6,
        Change::EarlyExit => 7,
        Change::Shuffle | Change::FixedLoad | Change::Convert => 8,
        Change::Unrolled => 9,
        Change::Loops => 10,
    };
    (
        finding.place,
        change,
        u8::from(finding.basis == Basis::Inferred),
        Reverse(finding.old.abs_diff(finding.new)),
        Reverse(finding.old.max(finding.new)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CheckKind, FunctionPair, PairedBy, Source};

    fn finding(change: Change, place: Place, old: u32, new: u32, basis: Basis) -> Finding {
        Finding { change, place, old, new, old_at: vec![], new_at: vec![], basis }
    }

    fn diff(name: &str, findings: Vec<Finding>) -> FunctionDiff {
        FunctionDiff {
            given: None,
            pair: FunctionPair { old: Some(0), new: Some(0), by: PairedBy::Name },
            old_name: Some(name.into()),
            new_name: Some(name.into()),
            findings,
            reasons: vec![],
        }
    }

    fn names(diffs: &[FunctionDiff]) -> Vec<&str> {
        diffs.iter().filter_map(|d| d.new_name.as_deref()).collect()
    }

    #[test]
    fn orders_findings() {
        let f = finding;
        let read = Basis::Read;
        let want = vec![
            f(Change::Call(None), Place::Main, 1, 0, read),
            f(Change::Check(CheckKind::Bounds), Place::Main, 3, 0, read),
            f(Change::Check(CheckKind::Slice), Place::Main, 0, 1, read),
            f(Change::Check(CheckKind::Unwrap), Place::Main, 9, 0, Basis::Inferred),
            f(Change::FloatDivision, Place::Main, 1, 0, read),
            f(Change::Vector, Place::Main, 0, 32, read),
            f(Change::Branch, Place::Main, 2, 0, read),
            f(Change::Spill, Place::Main, 9, 0, Basis::Inferred),
            f(Change::FixedLoad, Place::Main, 2, 0, read),
            f(Change::Shuffle, Place::Main, 1, 0, read),
            f(Change::Loops, Place::Main, 1, 2, read),
            f(Change::Call(None), Place::Rest, 1, 0, read),
            f(Change::Call(None), Place::Outside, 5, 0, read),
        ];
        let mut diffs = [diff("a", want.iter().rev().cloned().collect())];
        sort(&mut diffs);
        assert_eq!(diffs[0].findings, want);
    }

    #[test]
    fn orders_functions_by_their_best_finding_and_keeps_equal_ones() {
        let one = |place| finding(Change::Division, place, 1, 0, Basis::Read);
        let mut diffs = [
            diff("none", vec![]),
            diff("many", vec![one(Place::Outside), one(Place::Outside), one(Place::Outside)]),
            diff("first", vec![one(Place::Rest)]),
            diff("main", vec![one(Place::Outside), one(Place::Main)]),
            diff("second", vec![one(Place::Rest)]),
        ];
        sort(&mut diffs);
        assert_eq!(names(&diffs), ["main", "first", "second", "many", "none"]);
    }

    #[test]
    fn reasons_move_with_their_findings() {
        let reason = |line| Reason {
            old_source: vec![Source { file: "a.rs".into(), line, function: None }],
            ..Reason::default()
        };
        let outside = finding(Change::Division, Place::Outside, 1, 0, Basis::Read);
        let main = finding(Change::Division, Place::Main, 1, 0, Basis::Read);
        let mut diffs = [diff("a", vec![outside.clone(), main.clone()])];
        diffs[0].reasons = vec![reason(1), reason(2)];
        sort(&mut diffs);
        assert_eq!(diffs[0].reasons, [reason(2), reason(1)]);

        let mut short = [diff("a", vec![outside.clone(), main.clone()])];
        short[0].reasons = vec![reason(1)];
        sort(&mut short);
        assert_eq!(short[0].findings, [main, outside]);
        assert!(short[0].reasons.is_empty());
    }
}
