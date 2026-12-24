//! A loop in a few words.

use std::collections::BTreeMap;

use crate::model::{CheckKind, Shape};
use crate::names;

/// `32-byte vectors, x8, 256 bytes a turn, 1 bounds check`. Only what is out of the ordinary: an empty text for a plain
/// scalar loop.
#[must_use]
pub fn shape(shape: &Shape) -> String {
    let mut parts = Vec::new();
    if shape.packed > 0 {
        parts.push(format!("{}-byte vectors", shape.packed));
    }
    if shape.unrolled() > 1 {
        parts.push(format!("x{}", shape.unrolled()));
    }
    // WHY: every plain loop over an array advances by one element, which says nothing.
    if (shape.packed > 0 || shape.copies > 1)
        && let Some(stride) = shape.stride
    {
        parts.push(format!("{stride} byte{} a turn", if stride == 1 { "" } else { "s" }));
    }
    let mut checks: BTreeMap<CheckKind, usize> = BTreeMap::new();
    for one in &shape.checks {
        let count = checks.entry(one.kind).or_default();
        *count = count.saturating_add(1);
    }
    for (kind, count) in checks {
        parts.push(format!("{count} {} check{}", check(kind), plural(count)));
    }
    let calls = shape.calls.len();
    if calls > 0 {
        let first = shape.calls.first().and_then(|call| call.name.as_deref());
        let one = first.filter(|_| shape.calls.iter().all(|call| call.name.as_deref() == first));
        let to = one.map(|name| format!(" to {}", names::display(name))).unwrap_or_default();
        parts.push(format!("{calls} call{}{to}", plural(calls)));
    }
    let spills = shape.spill_stores.len().saturating_add(shape.spill_loads.len());
    for (count, one, many) in [
        (shape.divisions.len(), "division", "divisions"),
        (shape.float_divisions.len(), "float division", "float divisions"),
        (spills, "spill load or store", "spill loads and stores"),
        (shape.branches.len(), "branch", "branches"),
        (shape.shuffles.len(), "shuffle", "shuffles"),
        (shape.conversions.len(), "scalar conversion", "scalar conversions"),
        (shape.fixed_stores.len(), "store to a fixed address", "stores to a fixed address"),
        (shape.fixed_loads.len(), "load from a fixed address", "loads from a fixed address"),
        (shape.early_exits(), "early exit", "early exits"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {}", if count == 1 { one } else { many }));
        }
    }
    parts.join(", ")
}

/// The words of the report for a kind of check.
pub(crate) fn check(kind: CheckKind) -> &'static str {
    match kind {
        CheckKind::Bounds => "bounds",
        CheckKind::Slice => "slice range",
        CheckKind::Unwrap => "unwrap",
        CheckKind::Arithmetic => "arithmetic",
        CheckKind::Allocation => "allocation",
        CheckKind::Other => "other",
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Callee, Check};

    fn call(name: Option<&str>) -> Callee {
        Callee { address: 0, target: None, name: name.map(str::to_owned) }
    }

    fn one_check(kind: CheckKind) -> Check {
        Check { address: 0, kind, name: None }
    }

    #[test]
    fn a_plain_loop_says_nothing() {
        let plain = Shape { copies: 1, stride: Some(4), exits: vec![1], loads: 2, ..Shape::default() };
        assert_eq!(shape(&plain), "");
        assert_eq!(shape(&Shape::default()), "");
    }

    #[test]
    fn everything_in_order() {
        let all = Shape {
            packed: 32,
            copies: 8,
            stride: Some(256),
            checks: vec![one_check(CheckKind::Slice), one_check(CheckKind::Bounds), one_check(CheckKind::Slice)],
            calls: vec![call(Some("memcpy"))],
            divisions: vec![1, 2],
            float_divisions: vec![13],
            spill_stores: vec![3],
            spill_loads: vec![4],
            fixed_stores: vec![5],
            exits: vec![6, 7],
            early_passed: 1,
            branches: vec![8, 9],
            shuffles: vec![10],
            conversions: vec![12],
            fixed_loads: vec![11],
            ..Shape::default()
        };
        assert_eq!(
            shape(&all),
            "32-byte vectors, x8, 256 bytes a turn, 1 bounds check, 2 slice range checks, 1 call to memcpy, \
             2 divisions, 1 float division, 2 spill loads and stores, 2 branches, 1 shuffle, 1 scalar conversion, \
             1 store to a fixed address, 1 load from a fixed address, \
             1 early exit"
        );
    }

    #[test]
    fn calls_are_named_when_they_go_to_one_function() {
        let calls = |calls| shape(&Shape { calls, ..Shape::default() });
        assert_eq!(calls(vec![call(Some("f")), call(Some("f"))]), "2 calls to f");
        assert_eq!(calls(vec![call(Some("f")), call(Some("g"))]), "2 calls");
        assert_eq!(calls(vec![call(None), call(Some("f"))]), "2 calls");
        assert_eq!(calls(vec![call(None)]), "1 call");
    }
}
