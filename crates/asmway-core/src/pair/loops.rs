//! Which loops of one build come from one source loop, and which of them are the same in the other build.
//!
//! Two loops of one level are neighbours when control gets from one to the other without passing through a third loop
//! of that level.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::model::{Body, CheckKind, Class, Lines, Loop, LoopFamily, LoopGroup, RegSet, Shape};
use crate::{names, reasons};

/// Added to the score of two loops whose inner loops look like one loop. It is more than any two loops can score by
/// their own blocks: a loop that holds the other's inner loop is that loop, rather than a copy of it without one.
const NESTED: u32 = 64;

/// Past this many loops of a side, none are taken for versions: every pair of them is asked about.
const MOST_VERSIONED: usize = 256;

/// Every loop of both sides once. Where the source lines of both sides are known, loops that are versions of one source
/// loop, each for its own case, are one family. Machine code alone does not tell them from two loops in the arms of an
/// `if`.
#[must_use]
pub fn loops(old: &Body, old_lines: &Lines, new: &Body, new_lines: &Lines) -> Vec<LoopGroup> {
    let none = Lines::default();
    // With the lines of one side only, that side would have fewer loops than the other for no other reason.
    let known = !old_lines.ranges.is_empty() && !new_lines.ranges.is_empty();
    let old_families = families(old, if known { old_lines } else { &none });
    let new_families = families(new, if known { new_lines } else { &none });
    let old_children = children(&old_families);
    let new_children = children(&new_families);

    let mut groups: Vec<Group> = Vec::new();
    let mut levels = VecDeque::from([(roots(&old_families), roots(&new_families))]);
    let mut old_seen = BTreeSet::new();
    let mut new_seen = BTreeSet::new();
    let old_side = Side { families: &old_families, children: &old_children };
    let new_side = Side { families: &new_families, children: &new_children };
    while let Some((mut olds, mut news)) = levels.pop_front() {
        // A parent chain that goes in a circle must not bring a family back.
        olds.retain(|&id| old_seen.insert(id));
        news.retain(|&id| new_seen.insert(id));
        // Each round opens one level more. Few nests differ by more than one, and the rounds bound the time.
        for _ in 0..4 {
            let (old_shells, new_shells) = shells(&old_side, &new_side, &olds, &news);
            if old_shells.is_empty() && new_shells.is_empty() {
                break;
            }
            open(&old_side, &mut olds, &old_shells, &mut old_seen);
            open(&new_side, &mut news, &new_shells, &mut new_seen);
            groups.extend(old_shells.into_iter().map(|id| Group { old: vec![id], new: Vec::new() }));
            groups.extend(new_shells.into_iter().map(|id| Group { old: Vec::new(), new: vec![id] }));
        }
        for group in level(&old_side, &new_side, &olds, &news) {
            let inner_old = below(&old_families, &old_children, &group.old);
            let inner_new = below(&new_families, &new_children, &group.new);
            if !inner_old.is_empty() || !inner_new.is_empty() {
                levels.push_back((inner_old, inner_new));
            }
            groups.push(group);
        }
    }
    // Loops in such a circle hang under no loop of the top level.
    groups.extend(
        (0..old_families.len()).filter(|id| !old_seen.contains(id)).map(|id| Group { old: vec![id], new: Vec::new() }),
    );
    groups.extend(
        (0..new_families.len()).filter(|id| !new_seen.contains(id)).map(|id| Group { old: Vec::new(), new: vec![id] }),
    );

    let place = |body: &Body, families: &[Family], ids: &[usize]| {
        ids.iter()
            .filter_map(|&id| families.get(id))
            .map(|f| (body.loops.get(f.main).map_or(0, |l| l.header), f.main))
            .min()
    };
    groups.sort_by_key(|g| match place(new, &new_families, &g.new) {
        Some(at) => (false, Some(at)),
        None => (true, place(old, &old_families, &g.old)),
    });
    let side = |families: &[Family], mut ids: Vec<usize>| -> Vec<LoopFamily> {
        ids.sort_by_key(|&id| families.get(id).map(|f| f.first));
        ids.iter()
            .filter_map(|&id| families.get(id))
            .map(|f| LoopFamily { main: f.main, rest: f.rest.clone(), versions: f.versions.clone() })
            .collect()
    };
    groups.into_iter().map(|g| LoopGroup { old: side(&old_families, g.old), new: side(&new_families, g.new) }).collect()
}

#[derive(Clone, Copy)]
struct Side<'a> {
    families: &'a [Family],
    children: &'a BTreeMap<usize, Vec<usize>>,
}

/// The loops of a level, of each side, that would be paired with a loop that has fewer levels inside, while a loop
/// inside them is clearly more like that one: the other build does not have this level.
fn shells(old: &Side, new: &Side, olds: &[usize], news: &[usize]) -> (BTreeSet<usize>, BTreeSet<usize>) {
    let a: Vec<&Family> = olds.iter().filter_map(|&id| old.families.get(id)).collect();
    let b: Vec<&Family> = news.iter().filter_map(|&id| new.families.get(id)).collect();
    let mut old_shells = BTreeSet::new();
    let mut new_shells = BTreeSet::new();
    let (held_old, held_new) = (held(old, olds), held(new, news));
    for (i, j) in align(&a, &b, &held_old, &held_new) {
        let (Some(&x), Some(&y)) = (olds.get(i), news.get(j)) else { continue };
        let (Some(&before), Some(&after)) = (a.get(i), b.get(j)) else { continue };
        let (Some(in_before), Some(in_after)) = (held_old.get(i), held_new.get(j)) else { continue };
        if shell(old, x, after, in_after) {
            old_shells.insert(x);
        } else if shell(new, y, before, in_before) {
            new_shells.insert(y);
        }
    }
    (old_shells, new_shells)
}

/// `parts` are the loops directly inside `flat`.
fn shell(side: &Side, outer: usize, flat: &Family, parts: &[&Family]) -> bool {
    let Some(around) = side.families.get(outer) else { return false };
    if flat.height >= around.height {
        return false;
    }
    let as_it_is = score(around, flat).unwrap_or(0);
    let inside = below(side.families, side.children, &[outer]);
    inside.iter().any(|&id| {
        let Some(inner) = side.families.get(id) else { return false };
        // A loop that took in all turns of the loop inside it gets further in a turn than that one did.
        flat.advance <= inner.advance
            && (score(inner, flat).is_some_and(|s| s >= as_it_is.saturating_add(3)) || moved_in(around, inner, flat))
            && !left_beside(side, &inside, id, parts)
    })
}

/// Whether a loop of `parts` is found among the loops beside `inner` and not inside it. A loop that is the same as
/// `inner` has what was inside it inside `inner`, so then the two are not the same, however alike their own work.
fn left_beside(side: &Side, beside: &[usize], inner: usize, parts: &[&Family]) -> bool {
    let within = below(side.families, side.children, &[inner]);
    let found = |part: &Family, ids: &[usize]| {
        ids.iter().filter(|&&id| id != inner).filter_map(|&id| side.families.get(id)).any(|one| alike(part, one))
    };
    parts.iter().any(|part| found(part, beside) && !found(part, &within))
}

/// Whether the checks and the vectors of `flat` are all in the inner loop, and none in the one around it. That says
/// more than the counted work, which can be no more than what finds the next element.
fn moved_in(around: &Family, inner: &Family, flat: &Family) -> bool {
    !flat.checks.is_empty()
        && flat.checks.is_subset(&inner.checks)
        && flat.checks.is_disjoint(&around.checks)
        && flat.like.packed != 0
        && flat.like.packed == inner.like.packed
        && around.like.packed == 0
}

/// Puts the loops inside each of `shells` in its place.
fn open(side: &Side, ids: &mut Vec<usize>, shells: &BTreeSet<usize>, seen: &mut BTreeSet<usize>) {
    let mut open = Vec::with_capacity(ids.len());
    for &id in ids.iter() {
        if shells.contains(&id) {
            open.extend(below(side.families, side.children, &[id]).into_iter().filter(|&inner| seen.insert(inner)));
        } else {
            open.push(id);
        }
    }
    *ids = open;
}

/// Indexes into the families of each side.
struct Group {
    old: Vec<usize>,
    new: Vec<usize>,
}

struct Family {
    main: usize,
    rest: Vec<usize>,
    versions: Vec<usize>,
    /// The loop around all of them.
    parent: Option<usize>,
    /// The lowest header, for the order among the families of a level.
    first: (usize, usize),
    /// Bits of [`kind`].
    kinds: u8,
    checks: BTreeSet<CheckKind>,
    /// By `names::key`, so that two builds agree.
    calls: BTreeSet<String>,
    loads: bool,
    stores: bool,
    /// Loops that are not of this family are inside: whether any loop of the whole nest loads, and whether any stores.
    nest: Option<(bool, bool)>,
    /// Instructions of the main loop that have a kind.
    work: u64,
    advance: u64,
    copies: u64,
    /// Levels of families inside.
    height: usize,
    like: Like,
}

/// What the main loop itself does. Two builds of a loop that did not change agree in all of it.
#[derive(PartialEq, Eq)]
struct Like {
    classes: BTreeMap<Class, u32>,
    loads: u32,
    stores: u32,
    packed: u8,
    stride: Option<u64>,
    copies: u32,
    exits: usize,
    branches: usize,
}

/// Coarser than `Class`: a division by a constant becomes multiplies and shifts.
fn kind(class: Class) -> u8 {
    match class {
        Class::IntMul | Class::IntDiv | Class::Shift => 1,
        Class::Logic => 2,
        Class::FloatAdd
        | Class::FloatMul
        | Class::FloatDiv
        | Class::FloatFused
        | Class::FloatOther
        | Class::Convert => 4,
        Class::Block => 8,
        Class::Other => 16,
        Class::Move | Class::IntAdd | Class::Compare | Class::Shuffle | Class::Control | Class::Nothing => 0,
    }
}

/// A fused operation counts as the two that it does: the vector loop and what is left over can differ in that.
fn work_classes(shape: &Shape) -> BTreeSet<Class> {
    let there = shape.classes.iter().filter(|&(&class, &count)| count > 0 && kind(class) != 0).map(|(&class, _)| class);
    there
        .flat_map(|class| match class {
            Class::FloatFused => vec![Class::FloatAdd, Class::FloatMul],
            _ => vec![class],
        })
        .collect()
}

/// How far a turn gets. Without a stride: every copy handles at least one vector, or one 4-byte value.
fn advance(shape: &Shape) -> u64 {
    shape.stride.unwrap_or_else(|| u64::from(shape.copies.max(1)) * u64::from(shape.packed.max(4)))
}

/// Whether `small` can be what runs before or after `big` for the elements that `big` does not take.
fn serves(small: &Shape, big: &Shape) -> bool {
    // A scalar loop that gets as far as the vector loop is there for data on which vectors cannot be used. A guessed
    // advance says nothing about how far a loop gets.
    let instead = small.packed == 0 && big.packed != 0 && small.stride.is_some() && small.stride == big.stride;
    let less = instead || advance(small) < advance(big);
    let fits = match (small.stride, big.stride) {
        (Some(s), Some(b)) => less && b.checked_rem(s) == Some(0),
        _ => less,
    };
    if !fits {
        return false;
    }
    let ours = work_classes(small);
    let theirs = work_classes(big);
    if ours.is_empty() {
        // A vector loop can have work that one element does not need, such as making a mask.
        let same_memory = (small.loads > 0, small.stores > 0) == (big.loads > 0, big.stores > 0);
        return theirs.is_empty() || (same_memory && small.stride.is_some() && big.stride.is_some());
    }
    let twice = ours.intersection(&theirs).count() * 2;
    // Half is enough when the small loop does all that the big one does, and both are known to walk their data: what the
    // big one does once before it starts, the small one can do in every turn.
    let all_of_theirs = theirs.len() > 1 && theirs.is_subset(&ours) && small.stride.and(big.stride).is_some();
    twice > ours.len() || (twice == ours.len() && all_of_theirs)
}

/// Whether the loop `small` is a loop of its own for all that it looks small: nothing says that it walks the data of
/// `big`, and it asks or does something that `big` does not. Each side is a loop followed by the loops inside it.
fn on_its_own(small: &[&Shape], big: &[&Shape]) -> bool {
    let (Some(head), Some(whole)) = (small.first(), big.first()) else { return false };
    // A loop for any step walks the same data as the vector loop beside it.
    if head.stride.is_some() || head.any_step || whole.stride.is_none() {
        return false;
    }
    let checks = |nest: &[&Shape]| nest.iter().flat_map(|s| s.checks.iter().map(|c| c.kind)).collect::<BTreeSet<_>>();
    let only_small = |has: fn(&Shape) -> bool| small.iter().any(|s| has(s)) && !big.iter().any(|s| has(s));
    !checks(small).is_subset(&checks(big))
        || only_small(|s| !s.calls.is_empty())
        || only_small(|s| !s.branches.is_empty())
        || only_small(|s| s.early_exits() > 0)
        || (big.iter().any(|s| s.loads > 0) && small.iter().all(|s| s.loads == 0 && s.stores == 0))
}

/// Whether the two loops do as much in memory, and ask as much, for each time the body is there.
fn same_per_copy(a: &Shape, b: &Shape) -> bool {
    let of = |s: &Shape| [u64::from(s.loads), u64::from(s.stores), u64::try_from(s.branches.len()).unwrap_or(u64::MAX)];
    let (ours, theirs) = (u64::from(a.copies.max(1)), u64::from(b.copies.max(1)));
    of(a).into_iter().zip(of(b)).all(|(x, y)| x.saturating_mul(theirs) == y.saturating_mul(ours))
}

/// Whether the loop stores at a place that a byte or two it has loaded choose, as a count for each value does. Vector
/// code has no such store, so a loop with vectors leaves no work of this sort over.
fn scatters(body: &Body, id: usize) -> bool {
    let blocks = body.loops.get(id).map(|l| l.blocks.as_slice()).unwrap_or_default();
    blocks.iter().any(|&block| {
        let mut loaded = RegSet::default();
        body.cfg.insns_of(block).iter().any(|insn| {
            let facts = &insn.facts;
            if facts.mem.is_some_and(|m| m.write && m.index.is_some_and(|index| loaded.has(index))) {
                return true;
            }
            loaded = if facts.mem.is_some_and(|m| m.read && !m.write && m.size <= 2) {
                loaded.union(facts.writes)
            } else {
                RegSet(loaded.0 & !facts.writes.0)
            };
            false
        })
    })
}

/// Whether the two loops get as far in a turn and do the same there.
fn same_turn(a: &Shape, b: &Shape) -> bool {
    a.stride.is_some()
        && (a.stride, a.packed, a.loads, a.stores) == (b.stride, b.packed, b.loads, b.stores)
        && work_classes(a) == work_classes(b)
}

/// For each loop of `siblings`, the positions in `siblings` of the loops that control gets to next.
fn neighbours(body: &Body, parent: Option<usize>, siblings: &[usize]) -> Vec<BTreeSet<usize>> {
    let mut owner = BTreeMap::new();
    for (at, &id) in siblings.iter().enumerate() {
        for &block in body.loops.get(id).map(|l| l.blocks.as_slice()).unwrap_or_default() {
            owner.insert(block, at);
        }
    }
    // The way back around the outer loop would make the last loop a neighbour of the first.
    let around = parent.and_then(|p| body.loops.get(p)).map(|l| l.header);
    let next = |block: usize| body.cfg.blocks.get(block).map(|b| b.next.as_slice()).unwrap_or_default();
    siblings
        .iter()
        .enumerate()
        .map(|(at, &id)| {
            let mut reached = BTreeSet::new();
            let mut seen = BTreeSet::new();
            let mut todo: Vec<usize> = body.loops.get(id).map(|l| l.blocks.clone()).unwrap_or_default();
            while let Some(block) = todo.pop() {
                for &to in next(block) {
                    if Some(to) == around || !seen.insert(to) {
                        continue;
                    }
                    match owner.get(&to) {
                        Some(&other) if other != at => {
                            reached.insert(other);
                        }
                        Some(_) => {}
                        None => todo.push(to),
                    }
                }
            }
            reached
        })
        .collect()
}

fn root(up: &[usize], mut at: usize) -> usize {
    while let Some(&next) = up.get(at) {
        if next == at {
            break;
        }
        at = next;
    }
    at
}

/// Lines of the source, each with the calls that it was inlined through: file, line and function, innermost first.
type Chains = BTreeSet<Vec<(Option<usize>, u32, Option<usize>)>>;

/// The lines of a loop, its inner loops included. A chain without a line of the user's own code says nothing about
/// which source loop it is in: without the call, all loops that use a library function share its lines.
fn chains(body: &Body, lines: &Lines, users: &mut BTreeMap<usize, bool>, id: usize) -> Chains {
    let Some(found) = body.loops.get(id) else { return Chains::new() };
    found
        .blocks
        .iter()
        .flat_map(|&block| body.cfg.insns_of(block))
        .map(|insn| lines.at(insn.address))
        .filter(|frames| {
            frames.first().is_some_and(|inner| inner.line > 0)
                && frames.iter().filter_map(|frame| frame.file).any(|at| {
                    *users.entry(at).or_insert_with(|| {
                        lines.files.get(at).is_some_and(|file| reasons::is_users(&reasons::normal(file)))
                    })
                })
        })
        .map(|frames| frames.iter().map(|frame| (frame.file, frame.line, frame.function)).collect())
        .collect()
}

/// Nearly all of `small` is in `big`: a compiler gives a few instructions the line of something that it merged them with.
fn lines_within(small: &Chains, big: &Chains) -> bool {
    !small.is_empty() && small.difference(big).count().saturating_mul(8) <= small.len()
}

/// Whether control gets from the loop `from` to the loop `to` without going through the block `stop`.
fn reaches(body: &Body, from: usize, to: usize, stop: Option<usize>) -> bool {
    let (Some(from), Some(to)) = (body.loops.get(from), body.loops.get(to)) else { return false };
    let mut todo = from.blocks.clone();
    let mut seen = BTreeSet::new();
    while let Some(block) = todo.pop() {
        for &next in body.cfg.blocks.get(block).map(|b| b.next.as_slice()).unwrap_or_default() {
            if Some(next) == stop || !seen.insert(next) {
                continue;
            }
            if to.blocks.binary_search(&next).is_ok() {
                return true;
            }
            todo.push(next);
        }
    }
    false
}

/// Pairs of loops that are versions of one source loop: they are inside the same source loop or none, one turn of that
/// never runs both, and the lines of the one with fewer are lines of the other.
fn versions(body: &Body, lines: &Lines) -> Vec<(usize, usize)> {
    let count = body.loops.len();
    if lines.ranges.is_empty() || !(2..=MOST_VERSIONED).contains(&count) {
        return Vec::new();
    }
    let mut users = BTreeMap::new();
    let sets: Vec<Chains> = (0..count).map(|id| chains(body, lines, &mut users, id)).collect();
    let parent = |id: usize| body.loops.get(id).and_then(|l| l.parent).filter(|&p| p < count && p != id);
    // All loops around each one. A chain of parents can go in a circle.
    let around: Vec<Vec<usize>> =
        (0..count).map(|id| std::iter::successors(parent(id), |&p| parent(p)).take(count).collect()).collect();
    let outer = |id: usize| around.get(id).map(Vec::as_slice).unwrap_or_default();
    let apart = |a: usize, b: usize| {
        let common = outer(a).iter().find(|&&p| outer(b).contains(&p));
        let stop = common.and_then(|&p| body.loops.get(p)).map(|l| l.header);
        !reaches(body, a, b, stop) && !reaches(body, b, a, stop)
    };
    let alike_in_lines = |a: usize, b: usize| {
        let (Some(of_a), Some(of_b)) = (sets.get(a), sets.get(b)) else { return false };
        let (small, big, whole) = if of_a.len() <= of_b.len() { (of_a, of_b, b) } else { (of_b, of_a, a) };
        // A copy of a loop inside the bigger one is a version of that loop, not of the bigger one.
        lines_within(small, big)
            && !(0..count).any(|c| outer(c).contains(&whole) && sets.get(c).is_some_and(|s| lines_within(small, s)))
    };

    // Outer loops first: whether two loops are inside the same source loop must be known.
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by_key(|&id| (outer(id).len(), body.loops.get(id).map_or(0, |l| l.header), id));
    let mut up: Vec<usize> = (0..count).collect();
    let mut pairs = Vec::new();
    for (at, &a) in order.iter().enumerate() {
        for &b in order.iter().take(at) {
            let (from, to) = (root(&up, a), root(&up, b));
            let inside_one = match (parent(a), parent(b)) {
                (None, None) => true,
                (Some(x), Some(y)) => root(&up, x) == root(&up, y),
                _ => false,
            };
            if from == to || !inside_one || outer(a).len() != outer(b).len() || !alike_in_lines(a, b) {
                continue;
            }
            // Loops that run one after the other stay two, also where each is a version of a third.
            let class = |of: usize| (0..count).filter(|&id| root(&up, id) == of).collect::<Vec<_>>();
            let theirs = class(to);
            if !class(from).iter().all(|&x| theirs.iter().all(|&y| apart(x, y))) {
                continue;
            }
            if let Some(slot) = up.get_mut(from) {
                *slot = to;
            }
            pairs.push((a, b));
        }
    }
    pairs
}

fn families(body: &Body, lines: &Lines) -> Vec<Family> {
    let count = body.loops.len();
    let mut levels: BTreeMap<Option<usize>, Vec<usize>> = BTreeMap::new();
    for (id, l) in body.loops.iter().enumerate() {
        levels.entry(l.parent.filter(|&p| p < count && p != id)).or_default().push(id);
    }
    let empty = Shape::default();
    let shape = |id: usize| body.shapes.get(id).unwrap_or(&empty);
    let header = |id: usize| body.loops.get(id).map_or(0, |l| l.header);

    let inside = |id: usize| levels.get(&Some(id)).map(Vec::as_slice).unwrap_or_default();
    let nest =
        |id: usize| std::iter::once(shape(id)).chain(inside(id).iter().map(|&inner| shape(inner))).collect::<Vec<_>>();
    // A scalar loop that walks data has nothing left over for a loop that touches no memory, and the other way round.
    // A vector loop may read a constant from memory in every turn, so nothing is said about one.
    let idle = |nest: &[&Shape]| nest.iter().all(|s| s.loads == 0 && s.stores == 0);
    let moves = |s: &Shape| {
        let more = |all: u32, fixed: &[u64]| usize::try_from(all).is_ok_and(|all| all > fixed.len());
        more(s.loads, &s.fixed_loads) || more(s.stores, &s.fixed_stores)
    };
    let walks_and_stores =
        |nest: &[&Shape]| nest.iter().any(|s| usize::try_from(s.stores).is_ok_and(|all| all > s.fixed_stores.len()));
    // A loop without inner loops that is like one inside the nest beside it is a turn of that one, done outside the
    // nest: neither of the two is left over from the other.
    let turn_of = |flat: usize, around: usize| {
        inside(flat).is_empty() && inside(around).iter().any(|&id| same_turn(shape(flat), shape(id)))
    };
    // A loop on its own level does not end a nest that has no such exit by one of its own.
    let leaves = |small: usize, big: usize| {
        !inside(big).is_empty()
            && inside(small).is_empty()
            && shape(small).early_exits() > 0
            && shape(big).early_exits() == 0
    };
    let scattered = |small: usize, big: usize| {
        scatters(body, small) && !scatters(body, big) && nest(big).iter().all(|s| s.shuffles.is_empty())
    };
    // What is left over reaches memory and works as its main loop does, also in a loop inside it: it has elements to
    // store when the main loop has, none when that has none, and no work of a kind that is new.
    let left_over = |small: usize, big: usize| {
        let whole = shape(big);
        let apart =
            whole.packed == 0 && ((idle(&nest(small)) && moves(whole)) || (idle(&nest(big)) && moves(shape(small))));
        serves(shape(small), whole)
            && !apart
            && !turn_of(small, big)
            && !turn_of(big, small)
            && !leaves(small, big)
            && !scattered(small, big)
            && walks_and_stores(&nest(small)) == walks_and_stores(&nest(big))
            && !on_its_own(&nest(small), &nest(big))
            && inside(small).iter().all(|&id| {
                let inner = shape(id);
                (inner.loads == 0 || whole.loads > 0)
                    && (inner.stores == 0 || whole.stores > 0)
                    && work_classes(inner).is_subset(&nest(big).iter().flat_map(|s| work_classes(s)).collect())
            })
    };

    // The loops of each family, level by level.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (&parent, level) in &levels {
        let mut siblings = level.clone();
        siblings.sort_by_key(|&id| (header(id), id));
        let reach = neighbours(body, parent, &siblings);
        let mut up: Vec<usize> = (0..siblings.len()).collect();
        for (at, (&id, reached)) in siblings.iter().zip(&reach).enumerate() {
            let serving = |other: usize| siblings.get(other).is_some_and(|&big| left_over(id, big));
            // What is left over mostly follows its main loop, so a loop before this one is asked first; the nearest
            // one, so that the rest of one source loop does not go to the one before it. A loop that runs up to where
            // its main loop starts is ahead of it, so of one before and one after, the one that does for each copy
            // what this loop does is taken.
            let before = (0..siblings.len())
                .rev()
                .find(|&other| other != at && reach.get(other).is_some_and(|r| r.contains(&at)) && serving(other));
            let after = reached.iter().copied().find(|&other| serving(other));
            let same = |other: usize| siblings.get(other).is_some_and(|&big| same_per_copy(shape(id), shape(big)));
            let big = match (before, after) {
                (Some(before), Some(after)) if !same(before) && same(after) => Some(after),
                _ => before.or(after),
            };
            let Some(big) = big else { continue };
            let (from, to) = (root(&up, at), root(&up, big));
            if let Some(slot) = up.get_mut(from) {
                *slot = to;
            }
        }
        let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (at, &id) in siblings.iter().enumerate() {
            members.entry(root(&up, at)).or_default().push(id);
        }
        groups.extend(members.into_values());
    }

    // The versions of one source loop are one family, whichever loops they are inside.
    let mut owner = vec![0; count];
    for (at, ids) in groups.iter().enumerate() {
        for &id in ids {
            if let Some(slot) = owner.get_mut(id) {
                *slot = at;
            }
        }
    }
    let mut up: Vec<usize> = (0..groups.len()).collect();
    for (a, b) in versions(body, lines) {
        let (Some(&of_a), Some(&of_b)) = (owner.get(a), owner.get(b)) else { continue };
        let (from, to) = (root(&up, of_a), root(&up, of_b));
        if let Some(slot) = up.get_mut(from.max(to)) {
            *slot = from.min(to);
        }
    }
    let mut joined: BTreeMap<usize, Vec<Vec<usize>>> = BTreeMap::new();
    for (at, ids) in groups.into_iter().enumerate() {
        joined.entry(root(&up, at)).or_default().push(ids);
    }

    let mut families = Vec::new();
    // Of the versions, the one that does more is the main loop: a nest before a loop, then as between any two.
    let more = |id: usize| {
        let s = shape(id);
        let blocks = body.loops.get(id).map(|l| l.blocks.as_slice()).unwrap_or_default();
        let whole: usize = blocks.iter().map(|&block| body.cfg.insns_of(block).len()).sum();
        (!inside(id).is_empty(), advance(s), s.packed, whole, Reverse((header(id), id)))
    };
    for parts in joined.into_values() {
        let best = |ids: &Vec<usize>| {
            ids.iter().copied().max_by_key(|&id| {
                let s = shape(id);
                (advance(s), s.packed, s.insns, Reverse((header(id), id)))
            })
        };
        let main = match parts.as_slice() {
            [ids] => best(ids),
            _ => parts.iter().filter_map(best).max_by_key(|&id| more(id)),
        };
        let Some(main) = main else { continue };
        let ids = parts.concat();
        let main = general(&ids, main, &shape);
        let others = parts.iter().filter(|ids| !ids.contains(&main));
        let versions: Vec<usize> = others.filter_map(best).collect();
        let head = shape(main);
        let all: Vec<&Shape> = ids.iter().map(|&id| shape(id)).collect();
        families.push(Family {
            main,
            rest: ids.iter().copied().filter(|&id| id != main && !versions.contains(&id)).collect(),
            versions,
            parent: body.loops.get(main).and_then(|l| l.parent).filter(|&p| p < count && p != main),
            first: ids.iter().map(|&id| (header(id), id)).min().unwrap_or_default(),
            kinds: all.iter().flat_map(|s| work_classes(s)).fold(0, |bits, class| bits | kind(class)),
            checks: all.iter().flat_map(|s| s.checks.iter().map(|c| c.kind)).collect(),
            calls: all.iter().flat_map(|s| s.calls.iter().filter_map(|c| c.name.as_deref())).map(names::key).collect(),
            loads: all.iter().any(|s| s.loads > 0),
            stores: all.iter().any(|s| s.stores > 0),
            nest: None,
            work: head.classes.iter().filter(|&(&c, _)| kind(c) != 0).map(|(_, &n)| u64::from(n)).sum(),
            advance: advance(head),
            copies: u64::from(head.copies.max(1)),
            height: 0,
            like: Like {
                classes: head.classes.clone(),
                loads: head.loads,
                stores: head.stores,
                packed: head.packed,
                stride: head.stride,
                copies: head.copies,
                exits: head.exits.len(),
                branches: head.branches.len(),
            },
        });
    }
    join_inner_rests(&mut families, &shape);
    families.sort_by_key(|f| f.first);
    mark_nests(&mut families, &body.loops, &shape);
    families
}

/// The main loop of a family in place of `main`, the one that gets furthest in a turn.
///
/// What is left over from a vector loop walks the same data, so it gets on by a step that is known where the vector
/// loop's is. A scalar loop beside it that steps by a register is there for every value of that step, and the vector
/// loop for one value of it, however much either loads in a turn.
fn general<'a>(ids: &[usize], main: usize, shape: &impl Fn(usize) -> &'a Shape) -> usize {
    let head = shape(main);
    if head.packed == 0 || head.stride.is_none() {
        return main;
    }
    ids.iter()
        .copied()
        .filter(|&id| {
            let s = shape(id);
            s.packed == 0 && s.stride.is_none() && s.any_step
        })
        .max_by_key(|&id| (shape(id).loads, Reverse(id)))
        .unwrap_or(main)
}

fn mark_nests<'a>(families: &mut [Family], loops: &[Loop], shape: &impl Fn(usize) -> &'a Shape) {
    let mut owner = vec![None; loops.len()];
    for (at, family) in families.iter().enumerate() {
        for &id in std::iter::once(&family.main).chain(&family.rest).chain(&family.versions) {
            if let Some(slot) = owner.get_mut(id) {
                *slot = Some(at);
            }
        }
    }
    for (id, inner) in loops.iter().enumerate() {
        let own = owner.get(id).copied().flatten();
        let mut up = inner.parent;
        let (mut last, mut levels) = (own, 0);
        // No further than there are loops: a chain of parents can go in a circle.
        for _ in 0..loops.len() {
            let Some(parent) = up else { break };
            let around = owner.get(parent).copied().flatten();
            if around != last
                && let Some(family) = around.and_then(|at| families.get_mut(at))
            {
                last = around;
                levels += 1;
                family.height = family.height.max(levels);
            }
            if around != own
                && let Some(family) = around.and_then(|at| families.get_mut(at))
            {
                let (loads, stores) = family.nest.unwrap_or((family.loads, family.stores));
                family.nest = Some((loads || shape(id).loads > 0, stores || shape(id).stores > 0));
            }
            up = loops.get(parent).and_then(|l| l.parent);
        }
    }
}

/// A loop inside a rest loop is one too, when it does the work of the main loop: the jumps of a rest that takes its
/// elements from two places can make two loops of it.
fn join_inner_rests<'a>(families: &mut Vec<Family>, shape: &impl Fn(usize) -> &'a Shape) {
    let mut at = 0;
    while let Some(inner) = families.get(at) {
        let owner = families.iter().position(|f| {
            inner.parent.is_some_and(|p| f.rest.contains(&p)) && serves(shape(inner.main), shape(f.main))
        });
        let Some(owner) = owner.filter(|&owner| owner != at) else {
            at += 1;
            continue;
        };
        let inner = families.remove(at);
        // Everything after the removed one moved down.
        if let Some(family) = families.get_mut(if owner > at { owner - 1 } else { owner }) {
            family.rest.push(inner.main);
            family.rest.extend(inner.rest);
            family.versions.extend(inner.versions);
        }
        // A loop looked at before may be inside this one.
        at = 0;
    }
}

fn roots(families: &[Family]) -> Vec<usize> {
    families.iter().enumerate().filter(|(_, f)| f.parent.is_none()).map(|(id, _)| id).collect()
}

/// The families directly inside each loop.
fn children(families: &[Family]) -> BTreeMap<usize, Vec<usize>> {
    let mut children: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (id, family) in families.iter().enumerate() {
        if let Some(parent) = family.parent {
            children.entry(parent).or_default().push(id);
        }
    }
    children
}

/// The families inside the loops of `ids`, in their order.
fn below(families: &[Family], children: &BTreeMap<usize, Vec<usize>>, ids: &[usize]) -> Vec<usize> {
    let mut inner: Vec<usize> = ids
        .iter()
        .filter_map(|&id| families.get(id))
        .flat_map(|f| std::iter::once(&f.main).chain(&f.rest).chain(&f.versions))
        .filter_map(|l| children.get(l))
        .flatten()
        .copied()
        .collect();
    // Ids are in the order of the families.
    inner.sort_unstable();
    inner
}

/// `None`: nothing says that the two are the same loop.
fn score(old: &Family, new: &Family) -> Option<u32> {
    let shared = (old.kinds & new.kinds).count_ones();
    let either = (old.kinds | new.kinds).count_ones();
    let calls = u32::try_from(old.calls.intersection(&new.calls).take(4).count()).unwrap_or(4);
    let checks = u32::try_from(old.checks.intersection(&new.checks).take(4).count()).unwrap_or(4);
    if shared == 0 && either != 0 && calls == 0 {
        let vectors = old.like.packed != 0 && old.like.packed == new.like.packed;
        return (vectors && checks != 0).then_some(1 + checks);
    }
    // A loop that reads or writes memory and one that does not are seldom one loop, however alike their arithmetic.
    if (old.loads || old.stores) != (new.loads || new.stores) {
        return Some(1 + 2 * calls + checks);
    }
    let near = near(old, new);
    let kinds = (shared * 8).checked_div(either).unwrap_or(4);
    let memory = u32::from(old.loads == new.loads) + u32::from(old.stores == new.stores);
    let exits = u32::from(old.like.exits == new.like.exits);
    // Enough that a loop that did not change finds itself among loops that only look like it.
    let same = if old.like == new.like && old.calls == new.calls && old.checks == new.checks { 8 } else { 0 };
    Some(1 + kinds + 2 * calls + checks + memory + u32::from(near) + exits + same)
}

/// About as much work for each copy.
fn near(old: &Family, new: &Family) -> bool {
    // Per copy, cross-multiplied.
    let ours = old.work.saturating_mul(new.copies);
    let theirs = new.work.saturating_mul(old.copies);
    ours <= theirs.saturating_mul(2) && theirs <= ours.saturating_mul(2)
}

/// Whether two loops look like one loop, not only like two that could be: the same use of memory, at least half of the
/// kinds of work, and about as much of it.
fn alike(old: &Family, new: &Family) -> bool {
    let shared = (old.kinds & new.kinds).count_ones();
    let either = (old.kinds | new.kinds).count_ones();
    (old.loads, old.stores) == (new.loads, new.stores) && shared * 2 >= either && near(old, new)
}

/// The loops directly inside each loop of `ids`. A few of them, as the score of every pair asks about them.
fn held<'a>(side: &Side<'a>, ids: &[usize]) -> Vec<Vec<&'a Family>> {
    ids.iter()
        .filter(|&&id| id < side.families.len())
        .map(|&id| {
            let inner = below(side.families, side.children, &[id]);
            inner.into_iter().take(4).filter_map(|inner| side.families.get(inner)).collect()
        })
        .collect()
}

/// Whether `part` can be one of the loops that `whole` was split into: the same work, less of it for each byte.
fn part_of(part: &Family, whole: &Family) -> bool {
    let shared = (part.kinds & whole.kinds).count_ones();
    let either = (part.kinds | whole.kinds).count_ones();
    shared * 2 >= either && part.work.saturating_mul(whole.advance) < whole.work.saturating_mul(part.advance)
}

/// The order-keeping pairs of positions with the highest sum of scores. `old_held` and `new_held` have the loops inside
/// each position.
fn align(
    old: &[&Family],
    new: &[&Family],
    old_held: &[Vec<&Family>],
    new_held: &[Vec<&Family>],
) -> Vec<(usize, usize)> {
    if old.len() == 1 && new.len() == 1 {
        return vec![(0, 0)];
    }
    let fit = |i: usize, j: usize| -> Option<u32> {
        let own = score(old.get(i)?, new.get(j)?);
        let inside = old_held.get(i).zip(new_held.get(j));
        if inside.is_some_and(|(x, y)| x.iter().any(|a| y.iter().any(|b| alike(a, b)))) {
            Some(own.unwrap_or(0).saturating_add(NESTED))
        } else {
            own
        }
    };
    // The table grows with the product. Past this many cells, loops are paired by their places.
    if old.len().saturating_mul(new.len()) > 1 << 18 {
        return (0..old.len().min(new.len())).filter(|&at| fit(at, at).is_some()).map(|at| (at, at)).collect();
    }
    // best[i][j]: the highest sum for `old` from i and `new` from j.
    let mut best = vec![vec![0u64; new.len() + 1]; old.len() + 1];
    let at = |best: &[Vec<u64>], i: usize, j: usize| best.get(i).and_then(|row| row.get(j)).copied().unwrap_or(0);
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            let paired = fit(i, j).map_or(0, |s| at(&best, i + 1, j + 1) + u64::from(s));
            let value = paired.max(at(&best, i + 1, j)).max(at(&best, i, j + 1));
            if let Some(slot) = best.get_mut(i).and_then(|row| row.get_mut(j)) {
                *slot = value;
            }
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if fit(i, j).is_some_and(|s| at(&best, i + 1, j + 1) + u64::from(s) == at(&best, i, j)) {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if at(&best, i + 1, j) == at(&best, i, j) {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// The groups of the families that are inside the same pair of loops.
fn level(old: &Side, new: &Side, olds: &[usize], news: &[usize]) -> Vec<Group> {
    let a: Vec<&Family> = olds.iter().filter_map(|&id| old.families.get(id)).collect();
    let b: Vec<&Family> = news.iter().filter_map(|&id| new.families.get(id)).collect();
    let mut groups = Vec::new();
    // The group of each position.
    let mut in_old = vec![None; olds.len()];
    let mut in_new = vec![None; news.len()];
    for (i, j) in align(&a, &b, &held(old, olds), &held(new, news)) {
        let (Some(&x), Some(&y)) = (olds.get(i), news.get(j)) else { continue };
        if let (Some(p), Some(q)) = (in_old.get_mut(i), in_new.get_mut(j)) {
            *p = Some(groups.len());
            *q = Some(groups.len());
            groups.push(Group { old: vec![x], new: vec![y] });
        }
    }
    join_split(&mut groups, &mut in_new, &b, news, |g| (&mut g.new, &g.old), &a, olds);
    join_split(&mut groups, &mut in_old, &a, olds, |g| (&mut g.old, &g.new), &b, news);
    if let Some((i, j)) = lone(&a, &b, &in_old, &in_new)
        && let (Some(&x), Some(&y)) = (olds.get(i), news.get(j))
        && let (Some(p), Some(q)) = (in_old.get_mut(i), in_new.get_mut(j))
    {
        *p = Some(groups.len());
        *q = Some(groups.len());
        groups.push(Group { old: vec![x], new: vec![y] });
    }
    groups.extend(
        olds.iter().zip(&in_old).filter(|(_, g)| g.is_none()).map(|(&id, _)| Group { old: vec![id], new: Vec::new() }),
    );
    groups.extend(
        news.iter().zip(&in_new).filter(|(_, g)| g.is_none()).map(|(&id, _)| Group { old: Vec::new(), new: vec![id] }),
    );
    groups
}

/// The one loop of each side that has no partner, when both stand between the same groups.
///
/// What a nest does is in its inner loops, and the little that its outer loop does itself can have nothing in common
/// with the other build, for one when the two loops of the nest changed places. A loop without inner loops can lose all
/// of its kinds of work to a function that it calls, or get one that it did not have.
fn lone(
    old: &[&Family],
    new: &[&Family],
    in_old: &[Option<usize>],
    in_new: &[Option<usize>],
) -> Option<(usize, usize)> {
    let only = |in_group: &[Option<usize>]| {
        let mut free = in_group.iter().enumerate().filter(|(_, group)| group.is_none()).map(|(at, _)| at);
        match (free.next(), free.next()) {
            (Some(at), None) => Some(at),
            _ => None,
        }
    };
    let (i, j) = (only(in_old)?, only(in_new)?);
    let before = |in_group: &[Option<usize>], at: usize| in_group.iter().take(at).copied().collect::<BTreeSet<_>>();
    let (a, b) = (old.get(i)?, new.get(j)?);
    let same_memory = match (a.nest, b.nest) {
        (Some(a), Some(b)) => a == b,
        (None, None) => (a.loads, a.stores) == (b.loads, b.stores),
        _ => false,
    };
    (same_memory && before(in_old, i) == before(in_new, j)).then_some((i, j))
}

/// A group's list of the side that gets a family, and its list of the other side.
type Sides = fn(&mut Group) -> (&mut Vec<usize>, &Vec<usize>);

/// Puts a family without a partner into the group of a neighbour, when both are parts of the one loop over there. Where
/// the neighbours on both sides qualify and their loops over there look the same, as two copies of an inlined function
/// do, it goes to the group that has fewer parts: such copies are split alike.
fn join_split(
    groups: &mut [Group],
    in_group: &mut [Option<usize>],
    families: &[&Family],
    ids: &[usize],
    sides: Sides,
    others: &[&Family],
    other_ids: &[usize],
) {
    for (at, (&id, &family)) in ids.iter().zip(families).enumerate() {
        if in_group.get(at).copied().flatten().is_some() {
            continue;
        }
        // The group, how many parts it has, and its loop over there.
        let mut chosen: Option<(usize, usize, &Family)> = None;
        for near in [at.checked_sub(1), at.checked_add(1)].into_iter().flatten() {
            let Some(group) = in_group.get(near).copied().flatten() else { continue };
            let Some((mine, theirs)) = groups.get_mut(group).map(sides) else { continue };
            let [whole] = theirs.as_slice() else { continue };
            let whole = other_ids.iter().position(|x| x == whole).and_then(|p| others.get(p));
            let neighbour = families.get(near);
            if let (Some(&whole), Some(&neighbour)) = (whole, neighbour)
                && score(family, whole).is_some()
                && part_of(family, whole)
                && part_of(neighbour, whole)
                && chosen.is_none_or(|(_, parts, first)| {
                    let twins = first.like == whole.like && first.calls == whole.calls && first.checks == whole.checks;
                    mine.len() < parts && twins
                })
            {
                chosen = Some((group, mine.len(), whole));
            }
        }
        if let Some((group, ..)) = chosen
            && let Some((mine, _)) = groups.get_mut(group).map(sides)
            && let Some(slot) = in_group.get_mut(at)
        {
            mine.push(id);
            *slot = Some(group);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Cfg, Facts, Flow, Frame, Insn, LineRange, Mem, Ranges, Reg};

    /// Parent, stride, packed, and the number of multiplies.
    type Spec = (Option<usize>, u64, u8, u32);

    /// Loop i is block i + 1, which goes to itself and to the block after it.
    fn body(specs: &[Spec]) -> Body {
        let block = |next| Block { first: 0, end: 0, next, before: Vec::new(), never_returns: false };
        let mut blocks = vec![block(vec![1])];
        blocks.extend((1..=specs.len()).map(|i| block(vec![i, i + 1])));
        blocks.push(block(Vec::new()));
        let loops = specs
            .iter()
            .enumerate()
            .map(|(i, s)| Loop { header: i + 1, blocks: vec![i + 1], parent: s.0, other_entries: Vec::new() })
            .collect();
        let shapes = specs
            .iter()
            .map(|&(_, stride, packed, muls)| Shape {
                classes: BTreeMap::from([(Class::IntMul, muls)]),
                stride: Some(stride),
                packed,
                copies: 1,
                ..Shape::default()
            })
            .collect();
        Body { cfg: Cfg { insns: Vec::new(), blocks }, loops, shapes, outside: Shape::default() }
    }

    const USERS: &str = "k.rs";

    /// Loop i is block i + 1, with one instruction for each of its lines. `in_turn`: each loop goes on to the next one;
    /// else each is in an arm of its own.
    fn with_lines(specs: &[&[u32]], in_turn: bool, file: &str) -> (Body, Lines) {
        let mut side = body(&vec![(None, 4, 0, 1); specs.len()]);
        let end = specs.len() + 1;
        if !in_turn {
            if let Some(entry) = side.cfg.blocks.first_mut() {
                entry.next = (1..end).collect();
            }
            for (i, block) in side.cfg.blocks.iter_mut().enumerate().take(end).skip(1) {
                block.next = vec![i, end];
            }
        }
        let mut lines = Lines { files: vec![file.to_owned()], ..Lines::default() };
        for (spec, block) in specs.iter().zip(side.cfg.blocks.iter_mut().skip(1)) {
            block.first = side.cfg.insns.len();
            for &line in *spec {
                let address = u64::try_from(side.cfg.insns.len()).unwrap();
                let facts = Facts::nothing(Class::Other);
                side.cfg.insns.push(Insn { address, len: 1, flow: Flow::Next, facts });
                let frames = &[Frame { file: Some(0), line, function: None }];
                lines.ranges.push(LineRange { address, end: address + 1, frames });
            }
            block.end = side.cfg.insns.len();
        }
        (side, lines)
    }

    /// Without source lines.
    fn loops(old: &Body, new: &Body) -> Vec<LoopGroup> {
        super::loops(old, &Lines::default(), new, &Lines::default())
    }

    /// The families of the new side, where the old one has no loops.
    fn alone(side: &(Body, Lines)) -> Vec<LoopGroup> {
        super::loops(&body(&[]), &side.1, &side.0, &side.1)
    }

    fn two() -> [LoopGroup; 2] {
        [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])])]
    }

    #[test]
    fn a_loop_in_another_arm_with_lines_of_the_first_is_its_version() {
        let side = with_lines(&[&[1, 2], &[1, 2, 3]], false, USERS);
        assert_eq!(alone(&side), [group(&[], &[LoopFamily { main: 1, rest: Vec::new(), versions: vec![0] }])]);
        // Without lines of both sides nothing says so.
        assert_eq!(loops(&body(&[]), &side.0), two());
        assert_eq!(super::loops(&body(&[]), &Lines::default(), &side.0, &side.1), two());
    }

    #[test]
    fn loops_that_run_one_after_the_other_stay_two() {
        assert_eq!(alone(&with_lines(&[&[1, 2], &[1, 2]], true, USERS)), two());
    }

    #[test]
    fn loops_of_other_lines_or_of_library_lines_only_stay_two() {
        assert_eq!(alone(&with_lines(&[&[1, 2], &[3, 4]], false, USERS)), two());
        assert_eq!(alone(&with_lines(&[&[1, 2], &[1, 2]], false, "/rustc/0/library/core/src/iter.rs")), two());
        // The same line, called from two places.
        let mut side = with_lines(&[&[1], &[1]], false, USERS);
        let frame = |line| Frame { file: Some(0), line, function: None };
        let first = side.1.ranges.get(0).unwrap().address;
        let called = |(address, line)| (address, address + 1, vec![frame(1), frame(line)]);
        side.1.ranges = Ranges::of((first..).zip([7, 8]).map(called));
        assert_eq!(alone(&side), two());
    }

    fn family(main: usize, rest: &[usize]) -> LoopFamily {
        LoopFamily { main, rest: rest.to_vec(), versions: Vec::new() }
    }

    fn group(old: &[LoopFamily], new: &[LoopFamily]) -> LoopGroup {
        LoopGroup { old: old.to_vec(), new: new.to_vec() }
    }

    #[test]
    fn vector_loop_and_its_rests_are_one_family() {
        let old = body(&[(None, 4, 0, 1)]);
        let new = body(&[(None, 128, 32, 4), (None, 16, 16, 1), (None, 4, 0, 1)]);
        assert_eq!(loops(&old, &new), [group(&[family(0, &[])], &[family(0, &[1, 2])])]);
    }

    #[test]
    fn loop_up_to_the_main_one_is_its_rest() {
        let new = body(&[(None, 4, 0, 1), (None, 32, 0, 8)]);
        assert_eq!(loops(&body(&[]), &new), [group(&[], &[family(1, &[0])])]);
    }

    #[test]
    fn each_rest_stays_with_its_own_main_loop() {
        let new = body(&[(None, 32, 0, 8), (None, 4, 0, 1), (None, 32, 0, 8), (None, 4, 0, 1)]);
        assert_eq!(loops(&body(&[]), &new), [group(&[], &[family(0, &[1])]), group(&[], &[family(2, &[3])])]);
    }

    #[test]
    fn split_loop_is_one_group() {
        let old = body(&[(None, 8, 0, 16)]);
        let new = body(&[(None, 8, 0, 8), (None, 8, 0, 8)]);
        assert_eq!(loops(&old, &new), [group(&[family(0, &[])], &[family(0, &[]), family(1, &[])])]);
        assert_eq!(loops(&new, &old), [group(&[family(0, &[]), family(1, &[])], &[family(0, &[])])]);
    }

    #[test]
    fn a_second_loop_with_as_much_work_is_new() {
        let old = body(&[(None, 8, 0, 8)]);
        let new = body(&[(None, 8, 0, 8), (None, 8, 0, 8)]);
        assert_eq!(loops(&old, &new), [group(&[family(0, &[])], &[family(0, &[])]), group(&[], &[family(1, &[])])]);
    }

    #[test]
    fn inner_loops_match_inside_their_parents() {
        let side = body(&[(None, 64, 0, 1), (Some(0), 4, 0, 1)]);
        assert_eq!(
            loops(&side, &side),
            [group(&[family(0, &[])], &[family(0, &[])]), group(&[family(1, &[])], &[family(1, &[])])]
        );
    }

    #[test]
    fn a_loop_inside_a_rest_is_a_rest() {
        let new = body(&[(None, 256, 32, 8), (None, 8, 0, 1), (Some(1), 4, 0, 1)]);
        assert_eq!(loops(&body(&[]), &new), [group(&[], &[family(0, &[1, 2])])]);
        let other = body(&[(None, 256, 32, 8), (None, 8, 0, 1), (Some(1), 512, 0, 1)]);
        assert_eq!(loops(&body(&[]), &other), [group(&[], &[family(0, &[1])]), group(&[], &[family(2, &[])])]);
    }

    /// Loop `i` of `body` loads and stores this often in a turn.
    fn memory(mut body: Body, accesses: &[(u32, u32)]) -> Body {
        for (shape, &(loads, stores)) in body.shapes.iter_mut().zip(accesses) {
            shape.loads = loads;
            shape.stores = stores;
        }
        body
    }

    #[test]
    fn a_nest_that_loads_is_no_rest_of_a_loop_that_only_stores() {
        let new = body(&[(None, 128, 32, 0), (None, 4, 0, 0), (Some(1), 128, 32, 0)]);
        let new = memory(new, &[(0, 4), (0, 0), (4, 4)]);
        assert_eq!(
            loops(&body(&[]), &new),
            [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])]), group(&[], &[family(2, &[])])]
        );
    }

    #[test]
    fn the_one_nest_left_on_each_side_is_paired() {
        let accesses = [(0, 4), (1, 1), (4, 4)];
        // Neither the outer loops nor the inner ones have their work in common.
        let old = memory(body(&[(None, 128, 32, 0), (None, 4, 0, 1), (Some(1), 4, 0, 1)]), &accesses);
        let new = memory(body(&[(None, 128, 32, 0), (None, 4, 0, 0), (Some(1), 128, 32, 8)]), &accesses);
        assert_eq!(
            loops(&old, &new),
            [
                group(&[family(0, &[])], &[family(0, &[])]),
                group(&[family(1, &[])], &[family(1, &[])]),
                group(&[family(2, &[])], &[family(2, &[])]),
            ]
        );
    }

    /// Two vector loops and a scalar one, loop 2, that steps by a register.
    fn any_step(loads: u32) -> Body {
        let mut side = body(&[(None, 128, 32, 0), (None, 16, 16, 0), (None, 4, 0, 0)]);
        if let Some(shape) = side.shapes.last_mut() {
            shape.stride = None;
            shape.any_step = true;
        }
        memory(side, &[(4, 0), (1, 0), (loads, 0)])
    }

    #[test]
    fn a_loop_for_any_step_is_the_main_one_beside_a_vector_loop_for_one_step() {
        for loads in [1, 4, 8] {
            assert_eq!(loops(&body(&[]), &any_step(loads)), [group(&[], &[family(2, &[0, 1])])]);
        }
    }

    #[test]
    fn a_loop_without_a_stride_that_may_be_a_rest_stays_one() {
        let vector_main = [group(&[], &[family(0, &[1, 2])])];
        let mut unknown = any_step(2);
        if let Some(shape) = unknown.shapes.last_mut() {
            shape.any_step = false;
        }
        assert_eq!(loops(&body(&[]), &unknown), vector_main);
    }

    #[test]
    fn of_two_loops_for_any_step_the_one_that_loads_more_is_the_main_one() {
        // One on each side of the vector loop.
        let mut side = body(&[(None, 4, 0, 0), (None, 128, 32, 0), (None, 4, 0, 0)]);
        for shape in side.shapes.iter_mut().step_by(2) {
            shape.stride = None;
            shape.any_step = true;
        }
        for (loads, main, rest) in [([8, 4, 1], 0, [1, 2]), ([1, 4, 8], 2, [0, 1])] {
            let side = memory(side.clone(), &loads.map(|loads| (loads, 0)));
            assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(main, &rest)])]);
        }
    }

    fn bounds_check() -> crate::model::Check {
        crate::model::Check { address: 0, kind: CheckKind::Bounds, name: None }
    }

    #[test]
    fn a_search_loop_after_a_table_fill_is_no_rest_of_it() {
        let apart = [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])])];
        let mut side = memory(body(&[(None, 8, 0, 0), (None, 4, 0, 0)]), &[(1, 1), (1, 1)]);
        if let Some(shape) = side.shapes.last_mut() {
            shape.stride = None;
        }
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[1])])]);
        if let Some(shape) = side.shapes.last_mut() {
            shape.checks = vec![bounds_check()];
        }
        assert_eq!(loops(&body(&[]), &side), apart);
        // The same check in a loop inside it.
        let mut nest = body(&[(None, 8, 0, 0), (None, 4, 0, 0), (Some(1), 1, 0, 0)]);
        if let Some(shape) = nest.shapes.get_mut(1) {
            shape.stride = None;
        }
        if let Some(shape) = nest.shapes.get_mut(2) {
            shape.checks = vec![bounds_check()];
        }
        assert_eq!(
            loops(&body(&[]), &nest),
            [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])]), group(&[], &[family(2, &[])])]
        );
    }

    #[test]
    fn a_rest_with_a_known_stride_may_check_more_than_its_main_loop() {
        let mut side = body(&[(None, 128, 32, 0), (None, 4, 0, 0)]);
        if let Some(shape) = side.shapes.last_mut() {
            shape.checks = vec![bounds_check()];
        }
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[1])])]);
    }

    #[test]
    fn a_loop_without_memory_and_stride_is_no_rest_of_a_loop_that_loads() {
        let mut side = memory(body(&[(None, 8, 0, 0), (None, 4, 0, 0)]), &[(2, 0), (0, 0)]);
        if let Some(shape) = side.shapes.last_mut() {
            shape.stride = None;
        }
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])])]);
    }

    #[test]
    fn a_guessed_advance_does_not_make_a_scalar_loop_stand_in_for_a_vector_loop() {
        let mut side = body(&[(None, 4, 16, 0), (None, 4, 0, 0)]);
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[1])])]);
        if let Some(shape) = side.shapes.last_mut() {
            shape.stride = None;
        }
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])])]);
    }

    #[test]
    fn half_of_the_work_is_enough_for_a_rest_that_does_all_of_the_main_work() {
        let mut side = body(&[(None, 64, 32, 0), (None, 4, 0, 0)]);
        let both = [(Class::FloatAdd, 1), (Class::FloatMul, 1)];
        if let Some(shape) = side.shapes.first_mut() {
            shape.classes = BTreeMap::from(both);
        }
        if let Some(shape) = side.shapes.last_mut() {
            shape.classes = BTreeMap::from(both);
            shape.classes.extend([(Class::FloatDiv, 1), (Class::FloatOther, 1)]);
        }
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[1])])]);
        // One class of two is shared, and it is not all that the main loop does twice over.
        if let Some(shape) = side.shapes.first_mut() {
            shape.classes = BTreeMap::from([(Class::FloatAdd, 1)]);
        }
        if let Some(shape) = side.shapes.last_mut() {
            shape.classes = BTreeMap::from(both);
        }
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])])]);
    }

    #[test]
    fn a_level_that_one_side_lacks_is_left_without_partner() {
        let nest = body(&[(None, 64, 0, 1), (Some(0), 512, 0, 4), (Some(1), 16, 0, 1)]);
        let nest = memory(nest, &[(0, 0), (0, 0), (8, 0)]);
        let flat = memory(body(&[(None, 64, 0, 1), (Some(0), 4, 0, 1)]), &[(0, 0), (2, 0)]);
        assert_eq!(
            loops(&nest, &flat),
            [
                group(&[family(0, &[])], &[family(0, &[])]),
                group(&[family(2, &[])], &[family(1, &[])]),
                group(&[family(1, &[])], &[]),
            ]
        );
        assert_eq!(
            loops(&flat, &nest),
            [
                group(&[family(0, &[])], &[family(0, &[])]),
                group(&[], &[family(1, &[])]),
                group(&[family(1, &[])], &[family(2, &[])]),
            ]
        );
    }

    #[test]
    fn a_loop_whose_inner_loops_stay_beside_its_like_is_no_level_that_is_new() {
        // An inner loop of the new build does the work of the old outer loop, and has a small loop of its own. What
        // was inside the old outer loop is beside it, not inside.
        let old = body(&[(None, 4, 0, 4), (Some(0), 4, 0, 2)]);
        let new = body(&[(None, 4, 0, 0), (Some(0), 4, 0, 4), (Some(1), 4, 0, 0), (Some(0), 4, 0, 2)]);
        assert_eq!(
            loops(&old, &new),
            [
                group(&[family(0, &[])], &[family(0, &[])]),
                group(&[], &[family(1, &[])]),
                group(&[], &[family(2, &[])]),
                group(&[family(1, &[])], &[family(3, &[])]),
            ]
        );
    }

    #[test]
    fn checks_and_vectors_that_moved_into_a_new_inner_loop_are_followed() {
        let mut flat = memory(body(&[(None, 1, 16, 1)]), &[(2, 0)]);
        let mut nest = memory(body(&[(None, 1, 0, 1), (Some(0), 1, 16, 0)]), &[(1, 0), (1, 0)]);
        // What finds the next element is all the counted work.
        nest.shapes[1].classes = BTreeMap::from([(Class::Logic, 2)]);
        flat.shapes[0].checks = vec![bounds_check()];
        assert_eq!(loops(&flat, &nest), [group(&[family(0, &[])], &[family(0, &[])]), group(&[], &[family(1, &[])])]);
        nest.shapes[1].checks = vec![bounds_check()];
        assert_eq!(loops(&flat, &nest), [group(&[], &[family(0, &[])]), group(&[family(0, &[])], &[family(1, &[])])]);
    }

    #[test]
    fn a_loop_that_took_in_its_inner_loop_stays_with_the_outer_one() {
        let nest = memory(body(&[(None, 64, 0, 1), (Some(0), 16, 0, 1)]), &[(0, 0), (8, 0)]);
        let flat = memory(body(&[(None, 64, 0, 1)]), &[(8, 0)]);
        assert_eq!(loops(&nest, &flat), [group(&[family(0, &[])], &[family(0, &[])]), group(&[family(1, &[])], &[])]);
    }

    #[test]
    fn loops_that_did_not_change_find_each_other_past_a_new_one() {
        let old = body(&[(None, 8, 0, 2), (None, 8, 0, 6)]);
        let new = body(&[(None, 8, 0, 3), (None, 8, 0, 2), (None, 8, 0, 6)]);
        assert_eq!(
            loops(&old, &new),
            [
                group(&[], &[family(0, &[])]),
                group(&[family(0, &[])], &[family(1, &[])]),
                group(&[family(1, &[])], &[family(2, &[])]),
            ]
        );
    }

    #[test]
    fn a_loop_that_touches_no_memory_is_no_rest_of_a_scalar_loop_that_walks_data() {
        let side = memory(body(&[(None, 8, 0, 1), (None, 4, 0, 1)]), &[(2, 0), (0, 0)]);
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])])]);
    }

    #[test]
    fn a_loop_that_is_gone_comes_last() {
        let mut old = body(&[(None, 4, 0, 1), (None, 4, 0, 1)]);
        if let Some(shape) = old.shapes.first_mut() {
            shape.classes = BTreeMap::from([(Class::FloatAdd, 1)]);
        }
        let new = body(&[(None, 4, 0, 1)]);
        assert_eq!(loops(&old, &new), [group(&[family(1, &[])], &[family(0, &[])]), group(&[family(0, &[])], &[])]);
    }

    #[test]
    fn a_loop_with_the_inner_loop_fits_better_than_a_copy_without_it() {
        let old = body(&[(None, 8, 0, 1), (Some(0), 4, 0, 2)]);
        let new = body(&[(None, 8, 0, 1), (None, 8, 0, 3), (Some(1), 4, 0, 2)]);
        assert_eq!(
            loops(&old, &new),
            [
                group(&[], &[family(0, &[])]),
                group(&[family(0, &[])], &[family(1, &[])]),
                group(&[family(1, &[])], &[family(2, &[])]),
            ]
        );
    }

    #[test]
    fn a_loop_that_does_not_store_is_no_rest_of_one_that_does() {
        let side = memory(body(&[(None, 128, 32, 0), (None, 4, 0, 0)]), &[(1, 1), (1, 0)]);
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])])]);
    }

    #[test]
    fn a_loop_whose_inner_loop_does_other_work_is_no_rest() {
        let side = body(&[(None, 128, 32, 0), (None, 8, 0, 0), (Some(1), 4, 0, 2)]);
        assert_eq!(
            loops(&body(&[]), &side),
            [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])]), group(&[], &[family(2, &[])])]
        );
    }

    #[test]
    fn a_rest_ahead_of_its_main_loop_goes_to_the_one_that_it_is_like() {
        let mut side = body(&[(None, 16, 0, 1), (None, 4, 0, 1), (None, 16, 0, 1)]);
        for shape in side.shapes.iter_mut().skip(1) {
            shape.branches = vec![0];
        }
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(0, &[])]), group(&[], &[family(2, &[1])])]);
    }

    #[test]
    fn two_loops_that_look_the_same_are_split_alike() {
        let old = body(&[(None, 8, 0, 16), (None, 8, 0, 16)]);
        let new = body(&[(None, 8, 0, 8), (None, 8, 0, 4), (None, 8, 0, 4), (None, 8, 0, 8)]);
        assert_eq!(
            loops(&old, &new),
            [
                group(&[family(0, &[])], &[family(0, &[]), family(1, &[])]),
                group(&[family(1, &[])], &[family(2, &[]), family(3, &[])]),
            ]
        );
    }

    #[test]
    fn damaged_input_keeps_every_loop_once() {
        let mut odd = body(&[(Some(1), 0, 0, 1), (Some(0), 0, 0, 1), (Some(9), 4, 0, 1)]);
        odd.shapes.truncate(1);
        if let Some(l) = odd.loops.last_mut() {
            l.header = usize::MAX;
            l.blocks = vec![usize::MAX];
        }
        let groups = loops(&odd, &body(&[]));
        let mut seen: Vec<usize> = groups
            .iter()
            .flat_map(|g| &g.old)
            .flat_map(|f| std::iter::once(f.main).chain(f.rest.iter().chain(&f.versions).copied()))
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, [0, 1, 2]);
    }

    #[test]
    fn a_loop_like_one_inside_the_nest_beside_it_is_no_rest_of_the_nest() {
        let side = body(&[(None, 24, 0, 0), (Some(0), 12, 0, 0), (None, 12, 0, 0)]);
        let side = memory(side, &[(1, 1), (3, 2), (3, 2)]);
        assert_eq!(
            loops(&body(&[]), &side),
            [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])]), group(&[], &[family(2, &[])])]
        );
    }

    #[test]
    fn a_loop_that_leaves_early_is_no_rest_of_a_nest_that_does_not() {
        let side = body(&[(None, 16, 0, 0), (Some(0), 4, 0, 0), (None, 8, 0, 0)]);
        let mut side = memory(side, &[(1, 1), (1, 1), (1, 1)]);
        side.shapes[2].early_passed = 1;
        assert_eq!(
            loops(&body(&[]), &side),
            [group(&[], &[family(0, &[])]), group(&[], &[family(1, &[])]), group(&[], &[family(2, &[])])]
        );
    }

    #[test]
    fn a_count_for_each_byte_is_no_rest_of_a_vector_loop() {
        let mut side = memory(body(&[(None, 8, 0, 0), (None, 128, 32, 0)]), &[(2, 1), (4, 1)]);
        assert_eq!(loops(&body(&[]), &side), [group(&[], &[family(1, &[0])])]);
        let mem =
            |index, size, write| Some(Mem { base: Some(Reg(0)), index, scale: 4, disp: 0, size, read: true, write });
        let mut load = Facts { mem: mem(None, 1, false), ..Facts::nothing(Class::Move) };
        load.writes.add(Reg(1));
        let count = Facts { mem: mem(Some(Reg(1)), 4, true), ..Facts::nothing(Class::IntAdd) };
        side.cfg.insns = [load, count].map(|facts| Insn { address: 0, len: 1, flow: Flow::Next, facts }).to_vec();
        side.cfg.blocks[1].end = 2;
        assert_eq!(loops(&body(&[]), &side), two());
    }

    #[test]
    fn the_one_loop_left_on_each_side_is_paired_if_it_uses_memory_as_the_other_does() {
        let mut old = memory(body(&[(None, 4, 0, 8), (None, 4, 0, 2)]), &[(1, 1), (1, 1)]);
        let mut new = memory(body(&[(None, 4, 0, 8), (None, 4, 0, 0)]), &[(1, 1), (1, 1)]);
        new.shapes[1].classes = BTreeMap::from([(Class::Logic, 1)]);
        assert_eq!(
            loops(&old, &new),
            [group(&[family(0, &[])], &[family(0, &[])]), group(&[family(1, &[])], &[family(1, &[])])]
        );
        old.shapes[1].stores = 0;
        assert_eq!(
            loops(&old, &new),
            [group(&[family(0, &[])], &[family(0, &[])]), group(&[], &[family(1, &[])]), group(&[family(1, &[])], &[]),]
        );
    }
}
