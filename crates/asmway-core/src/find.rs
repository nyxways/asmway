//! What changed between two bodies of one function.

use std::collections::BTreeMap;

use crate::model::{Basis, Body, Change, CheckKind, Finding, LoopFamily, LoopGroup, Place, Shape};
use crate::names;

/// What is counted and compared between the two sides of a place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Item {
    Check(CheckKind),
    /// By `names::key`, so that two builds agree.
    Call(Option<String>),
    Division,
    FloatDivision,
    Spill,
    FixedStore,
    EarlyExit,
    Branch,
    FixedLoad,
}

/// One side of a comparison.
#[derive(Debug, Default)]
struct Tally {
    count: u32,
    at: Vec<u64>,
    /// Raw name of what is called, for calls.
    name: Option<String>,
}

type Items = BTreeMap<Item, Tally>;

/// Sorted by place, then change.
#[must_use]
pub fn findings(old: &Body, new: &Body, groups: &[LoopGroup]) -> Vec<Finding> {
    let mut found = Vec::new();
    for group in groups {
        compare_group(old, new, group, &mut found);
    }
    compare(Place::Outside, outside_items(&old.outside), outside_items(&new.outside), &mut found);
    // Without loops on a side, there is nothing that such a test would choose between.
    if !old.loops.is_empty() && !new.loops.is_empty() {
        let (was, now) = (overlap_test(&old.outside), overlap_test(&new.outside));
        // The side without a test may have it in the form that is not recognized.
        let without = if was.count == 0 { &old.outside } else { &new.outside };
        if !without.overlap_unsure {
            push(Place::Outside, Change::OverlapTest, was, now, &mut found);
        }
    }
    // Stable, so that equal ones stay in the order of the groups.
    found.sort_by(|a, b| (a.place, &a.change).cmp(&(b.place, &b.change)));
    found
}

fn compare_group(old: &Body, new: &Body, group: &LoopGroup, found: &mut Vec<Finding>) {
    let old_mains = mains(&group.old);
    let new_mains = mains(&group.new);
    let old_loops = at_headers(saturate(group.old.len()), old, &old_mains);
    let new_loops = at_headers(saturate(group.new.len()), new, &new_mains);
    if group.old.is_empty() || group.new.is_empty() {
        push(Place::Main, Change::Loops, old_loops, new_loops, found);
        return;
    }

    let mut was = loop_items(old, &group.old, &old_mains, true);
    let mut now = loop_items(new, &group.new, &new_mains, true);
    let nests = holds_loops(old, &old_mains) && holds_loops(new, &new_mains);
    if nests {
        // WHY: around inner loops, most branches choose which of them runs, and come and go with how those are vectorized.
        was.remove(&Item::Branch);
        now.remove(&Item::Branch);
    }
    // Where the exits of one side are not known, those of the other say nothing.
    if !was.contains_key(&Item::EarlyExit) || !now.contains_key(&Item::EarlyExit) {
        was.remove(&Item::EarlyExit);
        now.remove(&Item::EarlyExit);
    }
    compare(Place::Main, was, now, found);

    let old_rests = rests(&group.old);
    let new_rests = rests(&group.new);
    let mut was = loop_items(old, &group.old, &old_rests, false);
    let mut now = loop_items(new, &group.new, &new_rests, false);
    // A rest loop that appeared or went away brings or takes its content with it; only its checks still matter.
    if old_rests.is_empty() || new_rests.is_empty() {
        was.retain(|item, _| matches!(item, Item::Check(_)));
        now.retain(|item, _| matches!(item, Item::Check(_)));
    }
    compare(Place::Rest, was, now, found);

    if nests {
        // The work is in the inner loops, and is compared there.
        push(Place::Main, Change::Loops, old_loops, new_loops, found);
        return;
    }

    let old_width = widest(old, &old_mains, |shape| u32::from(shape.packed));
    let new_width = widest(new, &new_mains, |shape| u32::from(shape.packed));
    if old_width != new_width {
        let was = at_headers(old_width, old, &old_mains);
        let now = at_headers(new_width, new, &new_mains);
        push(Place::Main, Change::Vector, was, now, found);
    } else if turns(old, &group.old).is_none_or(|was| turns(new, &group.new) != Some(was)) {
        // A loop that became vectorized is always unrolled too, so this is only news at the same width.
        let was = at_headers(unrolled(old, &group.old), old, &old_mains);
        let now = at_headers(unrolled(new, &group.new), new, &new_mains);
        push(Place::Main, Change::Unrolled, was, now, found);
    }
    // Not when the loop became or stopped being vectorized: the finding about the width says that.
    if (old_width == 0) == (new_width == 0) {
        let kinds: [(Change, Counted); 2] = [
            (Change::Shuffle, |shape| (shape.shuffles_passed, &shape.shuffles)),
            (Change::Convert, |shape| (shape.conversions_passed, &shape.conversions)),
        ];
        let steps = narrow_step(old, &group.old).zip(narrow_step(new, &group.new));
        let (old_step, new_step) = steps.unwrap_or((1, 1));
        for (change, counted) in kinds {
            let was = per_element(old, &group.old, counted);
            let now = per_element(new, &group.new, counted);
            // WHY: compilers often do the same work with a few of these more or less; only half or double is news.
            let (a, b) = (u64::from(was.count).saturating_mul(new_step), u64::from(now.count).saturating_mul(old_step));
            if a.max(b) >= a.min(b).saturating_mul(2) {
                push(Place::Main, change, was, now, found);
            }
        }
    }
    push(Place::Main, Change::Loops, old_loops, new_loops, found);
}

/// How far a vector main loop gets in a turn when that is less than a vector. Two such loops can do different amounts
/// of work in a turn, and `Shape::unrolled` tells neither.
fn narrow_step(body: &Body, families: &[LoopFamily]) -> Option<u64> {
    let [family] = families else { return None };
    let shape = body.shapes.get(family.main)?;
    shape.stride.filter(|&step| step > 0 && step < u64::from(shape.packed))
}

/// How many turns of the source loop one turn of the main loop does. Known when a scalar loop for the rest does one.
fn turns(body: &Body, families: &[LoopFamily]) -> Option<u64> {
    let [family] = families else { return None };
    turns_of(body, family)
}

fn turns_of(body: &Body, family: &LoopFamily) -> Option<u64> {
    let stride = body.shapes.get(family.main)?.stride?;
    // WHY: a loop for the rest can itself be unrolled where that is not seen; the shortest step is one element.
    let one = family
        .rest
        .iter()
        .filter_map(|&at| body.shapes.get(at))
        .filter(|shape| shape.packed == 0 && shape.copies <= 1)
        .filter_map(|shape| shape.stride)
        .min()?;
    let turns = stride.checked_div(one).filter(|_| stride.checked_rem(one) == Some(0))?;
    // Else the loop for the rest does another amount of work a turn, and says nothing.
    let common = body.shapes.get(family.main)?.common_step;
    (common.checked_rem(turns)? == 0).then_some(turns)
}

/// The turns of the source loop in one turn of a scalar main loop, where the loop for the rest tells. That is more
/// certain than counting the copies, which misses an element with several fields. A vector loop has no such number:
/// what it does for a whole vector is there once.
fn scalar_turns(body: &Body, family: &LoopFamily) -> Option<u32> {
    let scalar = body.shapes.get(family.main).is_some_and(|shape| shape.packed == 0);
    scalar.then(|| turns_of(body, family)).flatten().and_then(|turns| u32::try_from(turns).ok())
}

fn unrolled(body: &Body, families: &[LoopFamily]) -> u32 {
    families
        .iter()
        .filter_map(|family| {
            let shape = body.shapes.get(family.main)?;
            Some(scalar_turns(body, family).unwrap_or_else(|| shape.unrolled()))
        })
        .max()
        .unwrap_or(0)
}

fn holds_loops(body: &Body, loops: &[usize]) -> bool {
    body.loops.iter().any(|one| one.parent.is_some_and(|parent| loops.contains(&parent)))
}

fn mains(families: &[LoopFamily]) -> Vec<usize> {
    families.iter().map(|family| family.main).collect()
}

fn rests(families: &[LoopFamily]) -> Vec<usize> {
    families.iter().flat_map(|family| family.rest.iter().copied()).collect()
}

/// A count that belongs to whole loops, named by where each of them starts.
fn at_headers(count: u32, body: &Body, loops: &[usize]) -> Tally {
    let at = loops
        .iter()
        .filter_map(|&at| body.loops.get(at))
        .filter_map(|found| body.cfg.insns_of(found.header).first())
        .map(|insn| insn.address)
        .collect();
    Tally { count, at, name: None }
}

fn widest(body: &Body, loops: &[usize], of: impl Fn(&Shape) -> u32) -> u32 {
    loops.iter().filter_map(|&at| body.shapes.get(at)).map(of).max().unwrap_or(0)
}

/// How many of some instructions one turn can go through, and where they all are.
type Counted = fn(&Shape) -> (u32, &[u64]);

/// Those instructions of the main loops, for one time the work of the loop.
fn per_element(body: &Body, families: &[LoopFamily], counted: Counted) -> Tally {
    let mut total = Tally::default();
    for family in families {
        let Some(shape) = body.shapes.get(family.main) else { continue };
        let turns = scalar_turns(body, family).unwrap_or_else(|| shape.unrolled());
        let (passed, at) = counted(shape);
        total.count = total.count.saturating_add(passed.div_ceil(turns.max(1)));
        total.at.extend(at);
    }
    total
}

fn overlap_test(outside: &Shape) -> Tally {
    let at = outside.overlap_tests.clone();
    Tally { count: u32::from(!at.is_empty()), at, name: None }
}

fn loop_items(body: &Body, families: &[LoopFamily], loops: &[usize], main: bool) -> Items {
    let mut items = Items::new();
    for &at in loops {
        let Some(shape) = body.shapes.get(at) else { continue };
        let family = families.iter().find(|family| family.main == at);
        let copies = family.and_then(|family| scalar_turns(body, family)).unwrap_or(shape.copies);
        let mut most = items_of(body, at, shape, copies, main);
        // One version runs, so the source loop has what the one with the most of it has.
        for &version in family.map(|family| family.versions.as_slice()).unwrap_or_default() {
            let Some(shape) = body.shapes.get(version) else { continue };
            for (item, tally) in items_of(body, version, shape, shape.copies, main) {
                let slot = most.entry(item).or_default();
                if tally.count > slot.count {
                    *slot = tally;
                }
            }
        }
        for (item, tally) in most {
            // WHY: the loops of one source loop run one after the other, and each element meets the exits of one.
            let once = item == Item::EarlyExit;
            let slot = items.entry(item).or_default();
            slot.count = if once { slot.count.max(tally.count) } else { slot.count.saturating_add(tally.count) };
            slot.at.extend(tally.at);
            slot.name = slot.name.take().or(tally.name);
        }
    }
    items
}

fn items_of(body: &Body, at: usize, shape: &Shape, copies: u32, main: bool) -> Items {
    let mut items = Items::new();
    let copies = usize::try_from(copies).unwrap_or(usize::MAX).max(1);
    add_repeated(shape, copies, &mut items);

    let spills = items.entry(Item::Spill).or_default();
    spills.count = saturate(shape.spill_loads.len().saturating_add(shape.spill_stores.len()));
    spills.at.extend(shape.spill_loads.iter().chain(&shape.spill_stores));

    // With several entries, which exit is the ordinary one is not known.
    if main && body.loops.get(at).is_some_and(|found| found.other_entries.is_empty()) {
        // Each copy of an unrolled loop has its own way out. Which of them ends the loop is not known, so all are named.
        let early = shape.early_exits().div_ceil(copies);
        items.insert(Item::EarlyExit, Tally { count: saturate(early), at: shape.exits.clone(), name: None });
    }
    items
}

fn outside_items(shape: &Shape) -> Items {
    let mut items = Items::new();
    add_repeated(shape, 1, &mut items);
    items.retain(|item, _| matches!(item, Item::Check(_) | Item::Call(_)));
    items
}

/// Adds what an unrolled loop has once in each copy, counted as in one turn of the source loop.
fn add_repeated(shape: &Shape, copies: usize, items: &mut Items) {
    let mut here = Items::new();
    for check in &shape.checks {
        here.entry(Item::Check(check.kind)).or_default().at.push(check.address);
    }
    for call in &shape.calls {
        let tally = here.entry(Item::Call(call.name.as_deref().map(names::key))).or_default();
        tally.at.push(call.address);
        if tally.name.is_none() {
            tally.name.clone_from(&call.name);
        }
    }
    for &address in &shape.divisions {
        here.entry(Item::Division).or_default().at.push(address);
    }
    for &address in &shape.float_divisions {
        here.entry(Item::FloatDivision).or_default().at.push(address);
    }
    for &address in &shape.fixed_stores {
        here.entry(Item::FixedStore).or_default().at.push(address);
    }
    for &address in &shape.fixed_loads {
        here.entry(Item::FixedLoad).or_default().at.push(address);
    }
    for &address in &shape.branches {
        here.entry(Item::Branch).or_default().at.push(address);
    }

    for (item, tally) in here {
        // Of these, some can be on ways of which a turn takes one.
        let passed = match item {
            Item::Branch => Some(shape.branches_passed),
            Item::Division => Some(shape.divisions_passed),
            Item::FloatDivision => Some(shape.float_divisions_passed),
            _ => None,
        };
        let times = passed.map_or(tally.at.len(), |most| usize::try_from(most).unwrap_or(usize::MAX));
        let total = items.entry(item).or_default();
        total.count = total.count.saturating_add(saturate(times.div_ceil(copies)));
        total.at.extend(tally.at);
        if total.name.is_none() {
            total.name = tally.name;
        }
    }
}

fn compare(place: Place, mut old: Items, mut new: Items, found: &mut Vec<Finding>) {
    let mut items: Vec<Item> = old.keys().chain(new.keys()).cloned().collect();
    items.sort();
    items.dedup();
    for item in items {
        let was = old.remove(&item).unwrap_or_default();
        let now = new.remove(&item).unwrap_or_default();
        let change = match item {
            Item::Check(kind) => Change::Check(kind),
            Item::Call(_) => Change::Call(now.name.clone().or_else(|| was.name.clone())),
            Item::Division => Change::Division,
            Item::FloatDivision => Change::FloatDivision,
            Item::Spill => Change::Spill,
            Item::FixedStore => Change::FixedStore,
            Item::EarlyExit => Change::EarlyExit,
            Item::Branch => Change::Branch,
            Item::FixedLoad => Change::FixedLoad,
        };
        push(place, change, was, now, found);
    }
}

fn push(place: Place, change: Change, mut old: Tally, mut new: Tally, found: &mut Vec<Finding>) {
    if old.count == new.count {
        return;
    }
    let basis = match change {
        Change::Spill | Change::Unrolled | Change::Loops | Change::OverlapTest => Basis::Inferred,
        Change::Check(_)
        | Change::Call(_)
        | Change::Division
        | Change::FloatDivision
        | Change::FixedStore
        | Change::EarlyExit
        | Change::Branch
        | Change::Shuffle
        | Change::FixedLoad
        | Change::Convert
        | Change::Vector => Basis::Read,
    };
    old.at.sort_unstable();
    new.at.sort_unstable();
    found.push(Finding { change, place, old: old.count, new: new.count, old_at: old.at, new_at: new.at, basis });
}

fn saturate(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Callee, Cfg, Check, Class, Facts, Flow, Insn, Loop, RegSet, VecSet};

    /// Loop `i` is one block with one instruction, at `0x100 * (i + 1)`.
    fn body(shapes: Vec<Shape>, outside: Shape) -> Body {
        let mut cfg = Cfg::default();
        let mut loops = Vec::new();
        for (i, address) in (0..shapes.len()).zip((0x100u64..).step_by(0x100)) {
            let facts = Facts {
                class: Class::Other,
                packed: 0,
                mem: None,
                reads: RegSet::default(),
                writes: RegSet::default(),
                sets: None,
                frame_address: None,
                vectors_read: VecSet::default(),
                vectors_written: VecSet::default(),
                sp_change: 0,
                kind: 0,
            };
            cfg.insns.push(Insn { address, len: 1, flow: Flow::Next, facts });
            cfg.blocks.push(Block { first: i, end: i + 1, next: Vec::new(), before: Vec::new(), never_returns: false });
            loops.push(Loop { header: i, blocks: vec![i], parent: None, other_entries: Vec::new() });
        }
        Body { cfg, loops, shapes, outside }
    }

    fn shape() -> Shape {
        Shape { copies: 1, exits: vec![1], ..Shape::default() }
    }

    fn family(main: usize, rest: &[usize]) -> LoopFamily {
        LoopFamily { main, rest: rest.to_vec(), versions: Vec::new() }
    }

    fn group(old: Vec<LoopFamily>, new: Vec<LoopFamily>) -> Vec<LoopGroup> {
        vec![LoopGroup { old, new }]
    }

    fn single() -> Vec<LoopGroup> {
        group(vec![family(0, &[])], vec![family(0, &[])])
    }

    fn checks(kind: CheckKind, addresses: &[u64]) -> Vec<Check> {
        addresses.iter().map(|&address| Check { address, kind, name: None }).collect()
    }

    fn calls(name: &str, addresses: &[u64]) -> Vec<Callee> {
        addresses.iter().map(|&address| Callee { address, target: None, name: Some(name.to_owned()) }).collect()
    }

    fn finding(change: Change, place: Place, old: (u32, &[u64]), new: (u32, &[u64]), basis: Basis) -> Finding {
        Finding { change, place, old: old.0, new: new.0, old_at: old.1.to_vec(), new_at: new.1.to_vec(), basis }
    }

    #[test]
    fn equal_bodies_give_nothing() {
        let full = Shape {
            packed: 32,
            copies: 4,
            checks: checks(CheckKind::Bounds, &[3, 4]),
            calls: calls("f", &[5]),
            divisions: vec![6],
            spill_loads: vec![7],
            fixed_stores: vec![8],
            exits: vec![9, 10],
            ..Shape::default()
        };
        let one = body(vec![full.clone(), full.clone()], full);
        let groups = group(vec![family(0, &[1])], vec![family(0, &[1])]);
        assert_eq!(findings(&one, &one, &groups), []);
    }

    #[test]
    fn an_unrolled_check_counts_once() {
        let old = Shape { checks: checks(CheckKind::Bounds, &[1]), packed: 16, ..shape() };
        let new = Shape { checks: checks(CheckKind::Bounds, &[1, 2, 3]), packed: 16, copies: 4, ..shape() };
        let found = findings(&body(vec![old], shape()), &body(vec![new], shape()), &single());
        assert_eq!(found, [finding(Change::Unrolled, Place::Main, (1, &[0x100]), (4, &[0x100]), Basis::Inferred)]);
    }

    #[test]
    fn a_rest_loop_that_appears_is_not_reported() {
        let new_rest = Shape {
            packed: 16,
            copies: 2,
            calls: calls("f", &[1]),
            divisions: vec![2],
            spill_stores: vec![3],
            fixed_stores: vec![4],
            exits: vec![5, 6],
            ..Shape::default()
        };
        let groups = group(vec![family(0, &[])], vec![family(0, &[1])]);
        let found = findings(&body(vec![shape()], shape()), &body(vec![shape(), new_rest], shape()), &groups);
        assert_eq!(found, []);
    }

    #[test]
    fn a_check_of_a_rest_loop_that_went_is_gone() {
        let rest = Shape { checks: checks(CheckKind::Bounds, &[9, 8]), ..shape() };
        let groups = group(vec![family(0, &[1])], vec![family(0, &[])]);
        let found = findings(&body(vec![shape(), rest], shape()), &body(vec![shape()], shape()), &groups);
        let gone = finding(Change::Check(CheckKind::Bounds), Place::Rest, (2, &[8, 9]), (0, &[]), Basis::Read);
        assert_eq!(found, [gone]);
    }

    #[test]
    fn each_place_that_changed_is_reported() {
        let old = Shape {
            calls: calls("f", &[1]),
            divisions: vec![2],
            divisions_passed: 1,
            fixed_stores: vec![3],
            ..shape()
        };
        let rest = Shape { divisions: vec![4], divisions_passed: 1, ..shape() };
        let groups = group(vec![family(0, &[1])], vec![family(0, &[1])]);
        let found = findings(&body(vec![old, shape()], shape()), &body(vec![shape(), rest], shape()), &groups);
        let call = Change::Call(Some("f".to_owned()));
        assert_eq!(
            found,
            [
                finding(call, Place::Main, (1, &[1]), (0, &[]), Basis::Read),
                finding(Change::Division, Place::Main, (1, &[2]), (0, &[]), Basis::Read),
                finding(Change::FixedStore, Place::Main, (1, &[3]), (0, &[]), Basis::Read),
                finding(Change::Division, Place::Rest, (0, &[]), (1, &[4]), Basis::Read),
            ]
        );
    }

    #[test]
    fn branches_and_fixed_loads_count_once_for_each_copy() {
        let old =
            Shape { copies: 8, branches: (1..=15).collect(), branches_passed: 8, fixed_loads: vec![20, 21], ..shape() };
        let new = Shape { copies: 8, ..shape() };
        let found = findings(&body(vec![old], shape()), &body(vec![new], shape()), &single());
        let at: Vec<u64> = (1..=15).collect();
        assert_eq!(
            found,
            [
                finding(Change::Branch, Place::Main, (1, &at), (0, &[]), Basis::Read),
                finding(Change::FixedLoad, Place::Main, (1, &[20, 21]), (0, &[]), Basis::Read),
            ]
        );
    }

    #[test]
    fn shuffles_are_news_when_they_halve_or_double() {
        let of = |packed, shuffles: &[u64]| {
            let shuffles_passed = saturate(shuffles.len());
            body(vec![Shape { packed, shuffles: shuffles.to_vec(), shuffles_passed, ..shape() }], shape())
        };
        let four = Shape {
            packed: 32,
            copies: 4,
            stride: Some(128),
            shuffles: (1..=8).collect(),
            shuffles_passed: 8,
            ..shape()
        };
        let none = Shape { shuffles: Vec::new(), shuffles_passed: 0, ..four.clone() };
        let found = findings(&body(vec![four], shape()), &body(vec![none], shape()), &single());
        let at: Vec<u64> = (1..=8).collect();
        assert_eq!(found, [finding(Change::Shuffle, Place::Main, (2, &at), (0, &[]), Basis::Read)]);

        let found = findings(&of(16, &[1]), &of(16, &[2, 3]), &single());
        assert_eq!(found, [finding(Change::Shuffle, Place::Main, (1, &[1]), (2, &[2, 3]), Basis::Read)]);
        assert_eq!(findings(&of(16, &[1, 2, 3]), &of(16, &[4, 5]), &single()), []);
        assert_eq!(findings(&of(16, &[]), &of(16, &[]), &single()), []);

        // Twice as many for twice the elements.
        let steps = |stride, count: u64| {
            let shuffles: Vec<u64> = (1..=count).collect();
            let shuffles_passed = saturate(shuffles.len());
            body(vec![Shape { packed: 16, stride: Some(stride), shuffles, shuffles_passed, ..shape() }], shape())
        };
        assert_eq!(findings(&steps(4, 8), &steps(8, 17), &single()), []);
        assert_eq!(findings(&steps(4, 8), &steps(4, 17), &single()).len(), 1);

        let vectorized = findings(&of(0, &[]), &of(32, &[1, 2]), &single());
        assert_eq!(vectorized, [finding(Change::Vector, Place::Main, (0, &[0x100]), (32, &[0x100]), Basis::Read)]);
    }

    #[test]
    fn scalar_conversions_count_once_for_each_time_the_work() {
        let old = Shape {
            packed: 32,
            copies: 4,
            stride: Some(128),
            conversions: (1..=32).collect(),
            conversions_passed: 32,
            ..shape()
        };
        let new = Shape { conversions: Vec::new(), conversions_passed: 0, ..old.clone() };
        let found = findings(&body(vec![old.clone()], shape()), &body(vec![new], shape()), &single());
        let at: Vec<u64> = (1..=32).collect();
        assert_eq!(found, [finding(Change::Convert, Place::Main, (8, &at), (0, &[]), Basis::Read)]);

        // Next to the finding that the loop was not vectorized, they are no news.
        let scalar = Shape { packed: 0, ..old.clone() };
        let found = findings(&body(vec![scalar], shape()), &body(vec![old], shape()), &single());
        assert!(found.iter().all(|one| one.change != Change::Convert), "{found:?}");
    }

    #[test]
    fn an_overlap_test_is_there_or_not() {
        let tested = |at: &[u64]| Shape { overlap_tests: at.to_vec(), ..shape() };
        let (old, new) = (body(vec![shape()], tested(&[1, 2, 3, 4])), body(vec![shape()], shape()));
        let gone = finding(Change::OverlapTest, Place::Outside, (1, &[1, 2, 3, 4]), (0, &[]), Basis::Inferred);
        assert_eq!(findings(&old, &new, &single()), [gone]);
        assert_eq!(findings(&old, &body(vec![shape()], tested(&[5, 6])), &single()), []);
        let unsure = Shape { overlap_unsure: true, ..shape() };
        assert_eq!(findings(&old, &body(vec![shape()], unsure), &single()), []);
        assert_eq!(findings(&old, &body(Vec::new(), shape()), &[]), []);
    }

    #[test]
    fn spills_are_summed_and_not_normalized() {
        let old = Shape { spill_loads: vec![5, 6], spill_stores: vec![4], copies: 2, ..shape() };
        let new = Shape { copies: 2, ..shape() };
        let found = findings(&body(vec![old], shape()), &body(vec![new], shape()), &single());
        assert_eq!(found, [finding(Change::Spill, Place::Main, (3, &[4, 5, 6]), (0, &[]), Basis::Inferred)]);
    }

    #[test]
    fn an_early_exit_is_an_exit_beyond_the_first() {
        let old = body(vec![Shape { exits: vec![1, 2], early_passed: 1, ..shape() }], shape());
        let new = body(vec![shape()], shape());
        let gone = finding(Change::EarlyExit, Place::Main, (1, &[1, 2]), (0, &[1]), Basis::Read);
        assert_eq!(findings(&old, &new, &single()), [gone]);

        let mut entered_twice = old;
        for found in &mut entered_twice.loops {
            found.other_entries = vec![1];
        }
        assert_eq!(findings(&entered_twice, &new, &single()), []);
        let early = body(vec![Shape { exits: vec![1, 2], early_passed: 1, ..shape() }], shape());
        assert_eq!(findings(&entered_twice, &early, &single()), []);
    }

    #[test]
    fn a_division_written_for_two_sizes_counts_once_and_names_both() {
        let old = Shape { divisions: vec![1, 2], divisions_passed: 1, ..shape() };
        let found = findings(&body(vec![old], shape()), &body(vec![shape()], shape()), &single());
        assert_eq!(found, [finding(Change::Division, Place::Main, (1, &[1, 2]), (0, &[]), Basis::Read)]);
    }

    #[test]
    fn of_two_versions_the_one_with_more_of_it_counts() {
        let divides = |at: &[u64]| Shape { divisions: at.to_vec(), divisions_passed: saturate(at.len()), ..shape() };
        let old = body(vec![divides(&[1]), divides(&[2, 3])], shape());
        let new = body(vec![shape(), shape()], shape());
        let versioned = || vec![LoopFamily { main: 0, rest: Vec::new(), versions: vec![1] }];
        let gone = finding(Change::Division, Place::Main, (2, &[2, 3]), (0, &[]), Basis::Read);
        assert_eq!(findings(&old, &new, &group(versioned(), versioned())), [gone]);
    }

    #[test]
    fn a_scalar_loop_for_the_rest_tells_the_copies_that_were_not_seen() {
        // 2 elements of 2 fields a turn: 16 bytes against 8 in the loop for the rest.
        let main = Shape { stride: Some(16), branches: vec![1, 2], branches_passed: 2, ..shape() };
        let rest = Shape { stride: Some(8), ..shape() };
        let old = Shape { stride: Some(8), ..shape() };
        let groups = group(vec![family(0, &[])], vec![family(0, &[1])]);
        let found = findings(&body(vec![old], shape()), &body(vec![main, rest], shape()), &groups);
        assert_eq!(
            found,
            [
                finding(Change::Branch, Place::Main, (0, &[]), (1, &[1, 2]), Basis::Read),
                finding(Change::Unrolled, Place::Main, (1, &[0x100]), (2, &[0x100]), Basis::Inferred),
            ]
        );
    }

    #[test]
    fn a_step_that_the_turns_do_not_divide_shows_that_the_other_loop_is_no_measure() {
        // Reads 4 and writes 3 a turn, beside a loop that reads 1.
        let main = |exits: &[u64]| Shape {
            stride: Some(4),
            common_step: 1,
            exits: exits.to_vec(),
            early_passed: saturate(exits.len() - 1),
            ..shape()
        };
        let rest = Shape { stride: Some(1), ..shape() };
        let groups = group(vec![family(0, &[1])], vec![family(0, &[1])]);
        let old = body(vec![main(&[1, 2, 3, 4, 5]), rest.clone()], shape());
        let new = body(vec![main(&[1, 5]), rest], shape());
        let fewer = finding(Change::EarlyExit, Place::Main, (4, &[1, 2, 3, 4, 5]), (1, &[1, 5]), Basis::Read);
        assert_eq!(findings(&old, &new, &groups), [fewer]);
    }

    #[test]
    fn an_exit_in_each_copy_is_one_early_exit() {
        let old = Shape { exits: vec![1, 2], early_passed: 1, ..shape() };
        let new = Shape { exits: vec![1, 2, 3, 4, 5], early_passed: 4, copies: 4, ..shape() };
        let found = findings(&body(vec![old], shape()), &body(vec![new], shape()), &single());
        assert_eq!(found, [finding(Change::Unrolled, Place::Main, (1, &[0x100]), (4, &[0x100]), Basis::Inferred)]);
    }

    #[test]
    fn a_vectorized_loop_is_not_also_unrolled() {
        let new = Shape { packed: 32, copies: 4, ..shape() };
        let found = findings(&body(vec![shape()], shape()), &body(vec![new], shape()), &single());
        assert_eq!(found, [finding(Change::Vector, Place::Main, (0, &[0x100]), (32, &[0x100]), Basis::Read)]);
    }

    #[test]
    fn the_width_of_an_outer_loop_is_no_news() {
        let nest = |packed| {
            let branches = vec![1; usize::from(packed / 16)];
            let branches_passed = u32::from(packed / 16);
            let mut body = body(vec![Shape { packed, branches, branches_passed, ..shape() }, shape()], shape());
            body.loops[1].parent = Some(0);
            body
        };
        assert_eq!(findings(&nest(32), &nest(0), &single()), []);
        assert_eq!(findings(&nest(32), &body(vec![shape()], shape()), &single()).len(), 2);
    }

    #[test]
    fn a_split_loop_changes_the_number_of_loops() {
        let groups = group(vec![family(0, &[])], vec![family(0, &[]), family(1, &[])]);
        let found = findings(&body(vec![shape()], shape()), &body(vec![shape(), shape()], shape()), &groups);
        let split = finding(Change::Loops, Place::Main, (1, &[0x100]), (2, &[0x100, 0x200]), Basis::Inferred);
        assert_eq!(found, [split]);
    }

    #[test]
    fn a_group_of_one_side_says_only_that() {
        let full = Shape { packed: 32, checks: checks(CheckKind::Bounds, &[1]), spill_loads: vec![2], ..shape() };
        let groups = group(vec![family(0, &[])], Vec::new());
        let found = findings(&body(vec![full], shape()), &body(Vec::new(), shape()), &groups);
        assert_eq!(found, [finding(Change::Loops, Place::Main, (1, &[0x100]), (0, &[]), Basis::Inferred)]);
    }

    #[test]
    fn outside_the_loops_only_checks_and_calls_count() {
        let old = Shape { checks: checks(CheckKind::Bounds, &[1]), divisions: vec![2], ..shape() };
        let new = Shape {
            checks: checks(CheckKind::Slice, &[3]),
            calls: calls("alloc", &[4]),
            spill_stores: vec![5],
            fixed_stores: vec![6],
            ..shape()
        };
        let found = findings(&body(Vec::new(), old), &body(Vec::new(), new), &[]);
        assert_eq!(
            found,
            [
                finding(Change::Check(CheckKind::Bounds), Place::Outside, (1, &[1]), (0, &[]), Basis::Read),
                finding(Change::Check(CheckKind::Slice), Place::Outside, (0, &[]), (1, &[3]), Basis::Read),
                finding(Change::Call(Some("alloc".to_owned())), Place::Outside, (0, &[]), (1, &[4]), Basis::Read),
            ]
        );
    }

    #[test]
    fn equal_findings_of_groups_stay_apart_and_in_order() {
        let old = Shape { divisions: vec![1], divisions_passed: 1, ..shape() };
        let other = Shape { divisions: vec![2], divisions_passed: 1, ..shape() };
        let groups = [
            LoopGroup { old: vec![family(1, &[])], new: vec![family(1, &[])] },
            LoopGroup { old: vec![family(0, &[])], new: vec![family(0, &[])] },
        ];
        let found = findings(&body(vec![old, other], shape()), &body(vec![shape(), shape()], shape()), &groups);
        assert_eq!(
            found,
            [
                finding(Change::Division, Place::Main, (1, &[2]), (0, &[]), Basis::Read),
                finding(Change::Division, Place::Main, (1, &[1]), (0, &[]), Basis::Read),
            ]
        );
    }

    #[test]
    fn float_divisions_count_once_for_each_copy() {
        let old =
            Shape { packed: 32, copies: 4, float_divisions: vec![1, 2, 3, 4], float_divisions_passed: 4, ..shape() };
        let new = Shape { packed: 32, copies: 4, ..shape() };
        let found = findings(&body(vec![old], shape()), &body(vec![new], shape()), &single());
        let gone = finding(Change::FloatDivision, Place::Main, (1, &[1, 2, 3, 4]), (0, &[]), Basis::Read);
        assert_eq!(found, [gone]);
    }

    #[test]
    fn loops_one_after_the_other_do_not_add_up_their_exits() {
        let early = Shape { exits: vec![1, 2], early_passed: 1, ..shape() };
        let old = body(vec![early.clone()], shape());
        let new = body(vec![early.clone(), early], shape());
        let groups = group(vec![family(0, &[])], vec![family(0, &[]), family(1, &[])]);
        let found = findings(&old, &new, &groups);
        assert!(found.iter().all(|one| one.change != Change::EarlyExit), "{found:?}");
    }

    #[test]
    fn indices_that_name_nothing_are_skipped() {
        let groups = group(vec![family(7, &[8])], vec![family(9, &[])]);
        assert_eq!(findings(&Body::default(), &Body::default(), &groups), []);
    }
}
