//! The loops of a function.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::model::{Cfg, Class, Flow, Insn, Loop, Reg, VecSet};

/// No block, no number.
const NONE: usize = usize::MAX;

/// Loops of more blocks keep their inner loops as they are: the work to judge one grows with them.
const LOOKED_AT: usize = 1024;

/// Sorted by header, an outer loop before its inner ones.
#[must_use]
pub fn find(cfg: &Cfg) -> Vec<Loop> {
    let order = reverse_postorder(cfg);
    let dom = Dominators::new(cfg, &order);
    let count = cfg.blocks.len();

    let mut loops = Vec::new();
    // For each block, the loop it is the header of.
    let mut headed = vec![NONE; count];
    // For each block, the header of the last natural loop that took it in.
    let mut taken = vec![NONE; count];
    for &header in &order {
        let mut work: Vec<usize> =
            before_of(cfg, header).iter().copied().filter(|&from| dom.dominates(header, from)).collect();
        if work.is_empty() {
            continue;
        }
        set(&mut taken, header, header);
        let mut blocks = vec![header];
        while let Some(block) = work.pop() {
            if at(&taken, block) != header {
                set(&mut taken, block, header);
                blocks.push(block);
                work.extend(before_of(cfg, block).iter().copied().filter(|&from| dom.reaches(from)));
            }
        }
        blocks.sort_unstable();
        set(&mut headed, header, loops.len());
        loops.push(Loop { header, blocks, parent: None, other_entries: Vec::new() });
    }

    add_irreducible(cfg, &order, &dom, &mut loops, &mut headed);
    join_repeats(cfg, &order, nest(cfg, loops))
}

fn at(list: &[usize], index: usize) -> usize {
    list.get(index).copied().unwrap_or(NONE)
}

fn set(list: &mut [usize], index: usize, value: usize) {
    if let Some(slot) = list.get_mut(index) {
        *slot = value;
    }
}

fn next_of(cfg: &Cfg, block: usize) -> &[usize] {
    cfg.blocks.get(block).map_or(&[], |b| b.next.as_slice())
}

fn before_of(cfg: &Cfg, block: usize) -> &[usize] {
    cfg.blocks.get(block).map_or(&[], |b| b.before.as_slice())
}

fn address_of(cfg: &Cfg, block: usize) -> u64 {
    cfg.insns_of(block).first().map_or(0, |i| i.address)
}

/// The blocks that can be reached from block 0.
fn reverse_postorder(cfg: &Cfg) -> Vec<usize> {
    let mut seen = vec![false; cfg.blocks.len()];
    let mut order = Vec::new();
    // A block and how many of its successors are done.
    let mut stack = Vec::new();
    if let Some(first) = seen.first_mut() {
        *first = true;
        stack.push((0, 0));
    }
    while let Some((block, done)) = stack.pop() {
        if let Some(&to) = next_of(cfg, block).get(done) {
            stack.push((block, done + 1));
            if let Some(seen) = seen.get_mut(to)
                && !*seen
            {
                *seen = true;
                stack.push((to, 0));
            }
        } else {
            order.push(block);
        }
    }
    order.reverse();
    order
}

/// The dominator tree, as the interval of preorder numbers that each subtree takes.
struct Dominators {
    /// Block to its place in reverse postorder.
    number: Vec<usize>,
    /// Both by that place.
    pre: Vec<usize>,
    size: Vec<usize>,
}

impl Dominators {
    /// Cooper, Harvey and Kennedy, "A Simple, Fast Dominance Algorithm": iteration over reverse postorder.
    fn new(cfg: &Cfg, order: &[usize]) -> Self {
        let mut number = vec![NONE; cfg.blocks.len()];
        for (place, &block) in order.iter().enumerate() {
            set(&mut number, block, place);
        }
        let count = order.len();
        // Latest first: along a chain of branches to one block, each step of the intersection is then short.
        let before: Vec<Vec<usize>> = order
            .iter()
            .map(|&block| {
                let places = before_of(cfg, block).iter().map(|&from| at(&number, from));
                let mut places: Vec<usize> = places.filter(|&place| place != NONE).collect();
                places.sort_unstable_by_key(|&place| Reverse(place));
                places
            })
            .collect();

        let mut parent = vec![NONE; count];
        set(&mut parent, 0, 0);
        // The places already walked over for the current block. A path that meets one adds nothing, so a block
        // with many predecessors costs no more than the part of the tree above them.
        let mut walked = vec![0; count];
        let mut round = 0_usize;
        let mut changed = true;
        while changed {
            changed = false;
            for (place, before) in before.iter().enumerate().skip(1) {
                round = round.wrapping_add(1);
                let mut common = NONE;
                for &from in before {
                    if at(&parent, from) == NONE {
                        continue;
                    }
                    if common == NONE {
                        common = from;
                        continue;
                    }
                    let mut other = from;
                    while other != common && at(&walked, other) != round {
                        if other > common {
                            set(&mut walked, other, round);
                            other = at(&parent, other);
                        } else {
                            set(&mut walked, common, round);
                            common = at(&parent, common);
                        }
                    }
                }
                if common != NONE && at(&parent, place) != common {
                    set(&mut parent, place, common);
                    changed = true;
                }
            }
        }

        // A parent has a lower place than its children, so two passes give the intervals without a walk.
        let mut size = vec![1; count];
        for place in (1..count).rev() {
            let above = at(&parent, place);
            let total = at(&size, above).saturating_add(at(&size, place));
            set(&mut size, above, total);
        }
        let mut pre = vec![0; count];
        let mut free = vec![1; count];
        for place in 1..count {
            let above = at(&parent, place);
            let mine = at(&free, above);
            set(&mut pre, place, mine);
            set(&mut free, above, mine.saturating_add(at(&size, place)));
            set(&mut free, place, mine.saturating_add(1));
        }
        Self { number, pre, size }
    }

    fn reaches(&self, block: usize) -> bool {
        at(&self.number, block) != NONE
    }

    /// False when either block cannot be reached.
    fn dominates(&self, over: usize, block: usize) -> bool {
        let (over, block) = (at(&self.number, over), at(&self.number, block));
        if over == NONE || block == NONE {
            return false;
        }
        let (from, inner) = (at(&self.pre, over), at(&self.pre, block));
        from <= inner && inner < from.saturating_add(at(&self.size, over))
    }
}

/// Strongly connected components of more than one block, after the edges back to a dominator are taken away
/// (Tarjan, without recursion).
fn components(cfg: &Cfg, order: &[usize], dom: &Dominators) -> Vec<Vec<usize>> {
    let count = cfg.blocks.len();
    let mut index = vec![NONE; count];
    let mut low = vec![NONE; count];
    let mut open = vec![0; count];
    let mut members = Vec::new();
    let mut calls = Vec::new();
    let mut found = Vec::new();
    let mut seen = 0_usize;
    for &start in order {
        if at(&index, start) != NONE {
            continue;
        }
        calls.push((start, 0));
        while let Some((block, done)) = calls.pop() {
            if done == 0 {
                set(&mut index, block, seen);
                set(&mut low, block, seen);
                set(&mut open, block, 1);
                members.push(block);
                seen = seen.saturating_add(1);
            }
            if let Some(&to) = next_of(cfg, block).get(done) {
                calls.push((block, done + 1));
                if dom.reaches(to) && !dom.dominates(to, block) {
                    if at(&index, to) == NONE {
                        calls.push((to, 0));
                    } else if at(&open, to) == 1 {
                        let lowest = at(&low, block).min(at(&index, to));
                        set(&mut low, block, lowest);
                    }
                }
                continue;
            }
            if at(&low, block) == at(&index, block) {
                let from = members.iter().rposition(|&m| m == block).unwrap_or(0);
                let component = members.split_off(from.min(members.len()));
                for &member in &component {
                    set(&mut open, member, 0);
                }
                if component.len() > 1 {
                    found.push(component);
                }
            }
            if let Some(&(caller, _)) = calls.last() {
                let lowest = at(&low, caller).min(at(&low, block));
                set(&mut low, caller, lowest);
            }
        }
    }
    found
}

/// Adds the cycles with several entries. Each takes in the whole of the natural loops whose header it holds.
fn add_irreducible(cfg: &Cfg, order: &[usize], dom: &Dominators, loops: &mut Vec<Loop>, headed: &mut [usize]) {
    let mut held = vec![NONE; cfg.blocks.len()];
    for (round, mut blocks) in components(cfg, order, dom).into_iter().enumerate() {
        for &block in &blocks {
            set(&mut held, block, round);
        }
        let mut inner = Vec::new();
        for natural in blocks.iter().filter_map(|&b| loops.get(at(headed, b))) {
            for &block in &natural.blocks {
                if at(&held, block) != round {
                    set(&mut held, block, round);
                    inner.push(block);
                }
            }
        }
        blocks.append(&mut inner);
        blocks.sort_unstable();

        let outside = |&from: &usize| dom.reaches(from) && at(&held, from) != round;
        let mut entries: Vec<usize> =
            blocks.iter().copied().filter(|&b| b == 0 || before_of(cfg, b).iter().any(outside)).collect();
        entries.sort_unstable_by_key(|&b| address_of(cfg, b));
        let Some((&header, others)) = entries.split_first() else {
            continue;
        };
        let mut other_entries = others.to_vec();
        other_entries.sort_unstable();
        let found = Loop { header, blocks, parent: None, other_entries };
        // Loops with the same header are one, and this one holds the natural loop.
        if let Some(natural) = loops.get_mut(at(headed, header)) {
            *natural = found;
        } else {
            set(headed, header, loops.len());
            loops.push(found);
        }
    }
}

/// Sets the parents and puts the list in order. Any two loops are apart or one holds the other.
fn nest(cfg: &Cfg, mut loops: Vec<Loop>) -> Vec<Loop> {
    let mut by_size: Vec<usize> = (0..loops.len()).collect();
    by_size.sort_by_key(|&id| Reverse(loops.get(id).map_or(0, |l| l.blocks.len())));
    let mut innermost = vec![NONE; cfg.blocks.len()];
    let mut children = vec![Vec::new(); loops.len()];
    let mut ready = BinaryHeap::new();
    for id in by_size {
        let Some(found) = loops.get_mut(id) else {
            continue;
        };
        let around = at(&innermost, found.header);
        for &block in &found.blocks {
            set(&mut innermost, block, id);
        }
        if let Some(inside) = children.get_mut(around) {
            inside.push(id);
            found.parent = Some(around);
        } else {
            ready.push(Reverse((address_of(cfg, found.header), id)));
        }
    }

    // The lowest header next, among the loops whose parent is already in the list: a rotated outer loop can
    // have its header above the header of an inner one.
    let mut waiting: Vec<Option<Loop>> = loops.into_iter().map(Some).collect();
    let mut place = vec![NONE; waiting.len()];
    let mut sorted = Vec::with_capacity(waiting.len());
    while let Some(Reverse((_, id))) = ready.pop() {
        let Some(mut found) = waiting.get_mut(id).and_then(Option::take) else {
            continue;
        };
        found.parent = found.parent.map(|p| at(&place, p));
        set(&mut place, id, sorted.len());
        sorted.push(found);
        for &child in children.get(id).into_iter().flatten() {
            let header = waiting.get(child).and_then(Option::as_ref).map_or(0, |l| l.header);
            ready.push(Reverse((address_of(cfg, header), child)));
        }
    }
    sorted
}

/// What the registers hold on a way round an outer loop, as the bits of a `RegSet`. In neither: a value made anew.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Values {
    /// What the inner loop left, or a constant away from it.
    carried: u64,
    /// Is the same in each turn of the outer loop: it writes no other value there, or a constant.
    same: u64,
}

impl Values {
    fn meet(self, other: Self) -> Self {
        Self { carried: self.carried & other.carried, same: self.same & other.same }
    }
}

/// Takes out each inner loop that only goes round the outer one again without its header: a `continue`, which compilers
/// can make a loop of its own. `loops` has each parent before its children.
fn join_repeats(cfg: &Cfg, order: &[usize], loops: Vec<Loop>) -> Vec<Loop> {
    let mut place = vec![NONE; cfg.blocks.len()];
    for (number, &block) in order.iter().enumerate() {
        set(&mut place, block, number);
    }
    let repeats: Vec<bool> = loops
        .iter()
        .map(|inner| {
            let outer = inner.parent.and_then(|parent| loops.get(parent));
            outer.is_some_and(|outer| only_repeats(cfg, &place, outer, inner))
        })
        .collect();
    // For each loop, its new index, or that of the loop which takes it in.
    let mut index: Vec<Option<usize>> = Vec::with_capacity(loops.len());
    let mut kept = Vec::new();
    for (mut found, joined) in loops.into_iter().zip(repeats) {
        found.parent = found.parent.and_then(|parent| index.get(parent).copied().flatten());
        if joined {
            index.push(found.parent);
        } else {
            index.push(Some(kept.len()));
            kept.push(found);
        }
    }
    kept
}

fn bit(reg: Reg) -> u64 {
    1 << (reg.0 & 63)
}

/// Whether the inner loop has no start of its own: the registers it hands from turn to turn hold on entry what it left
/// there on an earlier way round the outer loop, and it reads nothing that the outer loop makes anew.
///
/// A loop that calls, uses vector registers or stores to the frame is left alone: it can have state that is not followed.
fn only_repeats(cfg: &Cfg, place: &[usize], outer: &Loop, inner: &Loop) -> bool {
    if outer.blocks.len() > LOOKED_AT || !outer.other_entries.is_empty() || !inner.other_entries.is_empty() {
        return false;
    }
    let mut written = 0;
    for insn in inner.blocks.iter().flat_map(|&block| cfg.insns_of(block)) {
        let facts = &insn.facts;
        let to_frame = facts.mem.is_some_and(|mem| mem.write && matches!(mem.base, Some(Reg::SP | Reg::BP)));
        let vectors = facts.vectors_read != VecSet::default() || facts.vectors_written != VecSet::default();
        if to_frame || vectors || matches!(insn.flow, Flow::Call(_)) {
            return false;
        }
        written |= facts.writes.0;
    }
    let live = read_first(cfg, inner) & !bit(Reg::SP);
    let carried = live & written;
    let entry = entered(cfg, place, outer, inner, written);
    carried != 0 && carried & !entry.carried == 0 && live & !(entry.carried | entry.same) == 0
}

/// The registers that the loop can read, from its header on, before it writes them.
fn read_first(cfg: &Cfg, inner: &Loop) -> u64 {
    let mut before = vec![0_u64; inner.blocks.len()];
    let position = |block: &usize| inner.blocks.binary_search(block).ok();
    let mut changed = true;
    while changed {
        changed = false;
        for (at, &block) in inner.blocks.iter().enumerate().rev() {
            let after = next_of(cfg, block).iter().filter_map(position);
            let mut live = after.fold(0, |all, to| all | before.get(to).copied().unwrap_or(0));
            for insn in cfg.insns_of(block).iter().rev() {
                live = (live & !insn.facts.writes.0) | insn.facts.reads.0;
            }
            if let Some(slot) = before.get_mut(at)
                && *slot != live
            {
                *slot = live;
                changed = true;
            }
        }
    }
    position(&inner.header).and_then(|at| before.get(at)).copied().unwrap_or(0)
}

/// What the registers hold where the outer loop enters the inner one, whose registers `written` are. The first turn of
/// the outer loop is not looked at.
fn entered(cfg: &Cfg, place: &[usize], outer: &Loop, inner: &Loop, written: u64) -> Values {
    let within = |block: usize| inner.blocks.binary_search(&block).is_ok();
    let compares: Vec<u64> = outer
        .blocks
        .iter()
        .flat_map(|&block| cfg.insns_of(block))
        .filter(|insn| insn.facts.class == Class::Compare)
        .map(|insn| insn.facts.reads.0)
        .collect();
    // The inner loop stands for itself by its header.
    let mut blocks: Vec<usize> =
        outer.blocks.iter().copied().filter(|&block| block == inner.header || !within(block)).collect();
    blocks.sort_unstable_by_key(|&block| at(place, block));
    // What the outer loop writes itself, as its counter, is another value in each turn.
    let steps =
        outer.blocks.iter().flat_map(|&block| cfg.insns_of(block)).fold(0, |all, insn| all | insn.facts.writes.0);

    let mut after: Vec<Option<Values>> = vec![None; outer.blocks.len()];
    let mut entry = Values { carried: written, same: u64::MAX };
    // Values only get lost from one round to the next, so this ends.
    let mut changed = true;
    while changed {
        changed = false;
        for &block in &blocks {
            let mut values: Option<Values> = None;
            for &from in before_of(cfg, block) {
                let come = if within(from) {
                    if block == inner.header {
                        continue;
                    }
                    Some(Values { carried: entry.carried | written, same: entry.same & !written })
                } else {
                    outer.blocks.binary_search(&from).ok().and_then(|i| after.get(i).copied().flatten())
                };
                values = match (values, come) {
                    (Some(a), Some(b)) => Some(a.meet(b)),
                    (a, b) => a.or(b),
                };
            }
            let Some(mut values) = values else {
                continue;
            };
            if block == outer.header {
                values.same &= !steps;
            }
            if block == inner.header {
                changed |= entry != values;
                entry = values;
                continue;
            }
            for insn in cfg.insns_of(block) {
                pass(&mut values, insn, &compares);
            }
            if let Ok(i) = outer.blocks.binary_search(&block)
                && let Some(slot) = after.get_mut(i)
                && *slot != Some(values)
            {
                *slot = Some(values);
                changed = true;
            }
        }
    }
    entry
}

/// What the registers hold after the instruction. `compares`: what each compare of the outer loop reads.
fn pass(values: &mut Values, insn: &Insn, compares: &[u64]) {
    let facts = &insn.facts;
    let written = facts.writes.0;
    if written == 0 {
        return;
    }
    let anew = matches!(insn.flow, Flow::Call(_)) || facts.sp_change != 0 || facts.mem.is_some_and(|mem| mem.read);
    let sources = match facts.sets {
        Some(sum) => [sum.base, sum.index].into_iter().flatten().fold(0, |all, reg| all | bit(reg)),
        None => facts.reads.0,
    };
    // A copy of a bound that the register is compared with puts it where a loop up to that bound leaves it.
    let plain = facts.sets.filter(|sum| sum.index.is_none());
    let copy = plain.filter(|sum| sum.disp == 0).and_then(|sum| sum.base);
    // What is worked out from what the inner loop left is a start of its own, as the first child of the best node is.
    let goes_on = plain.is_some_and(|sum| sum.base.is_some());
    let to_bound = copy.is_some_and(|from| {
        let both = written | bit(from);
        values.same & bit(from) != 0 && both != bit(from) && compares.iter().any(|&read| read & both == both)
    });
    let (carried, same) = if to_bound {
        (true, false)
    } else if anew || sources & !(values.carried | values.same) != 0 {
        (false, false)
    } else {
        let carried = sources & values.carried != 0;
        (carried && goes_on, !carried)
    };
    values.carried = if carried { values.carried | written } else { values.carried & !written };
    values.same = if same { values.same | written } else { values.same & !written };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Facts, Mem, Sum};

    /// One instruction in each block, at the given address.
    fn graph_at(addresses: &[u64], edges: &[(usize, usize)]) -> Cfg {
        let facts = Facts::nothing(Class::Other);
        let insns =
            addresses.iter().map(|&address| Insn { address, len: 1, flow: Flow::Next, facts: facts.clone() }).collect();
        let mut blocks: Vec<Block> = (0..addresses.len())
            .map(|i| Block { first: i, end: i + 1, next: Vec::new(), before: Vec::new(), never_returns: false })
            .collect();
        for &(from, to) in edges {
            blocks[from].next.push(to);
            blocks[to].before.push(from);
        }
        Cfg { insns, blocks }
    }

    fn graph(count: u64, edges: &[(usize, usize)]) -> Cfg {
        graph_at(&(0..count).collect::<Vec<_>>(), edges)
    }

    fn a_loop(header: usize, blocks: &[usize], parent: Option<usize>, other_entries: &[usize]) -> Loop {
        Loop { header, blocks: blocks.to_vec(), parent, other_entries: other_entries.to_vec() }
    }

    fn facts(class: Class, reads: &[u8], writes: &[u8]) -> Facts {
        let mut facts = Facts::nothing(class);
        reads.iter().for_each(|&reg| facts.reads.add(Reg(reg)));
        writes.iter().for_each(|&reg| facts.writes.add(Reg(reg)));
        facts
    }

    fn sets(to: u8, base: Option<u8>, disp: i64) -> Facts {
        let reads: Vec<u8> = base.into_iter().collect();
        let mut facts = facts(Class::Move, &reads, &[to]);
        facts.sets = Some(Sum { to: Reg(to), base: base.map(Reg), index: None, scale: 1, disp });
        facts
    }

    /// An outer loop of blocks 1 to 3 around the loop of block 2, which steps r2 up to r3 and copies it to r1.
    fn around(head: Vec<Facts>, latch: Vec<Facts>) -> Vec<Loop> {
        let inner = vec![facts(Class::Compare, &[2, 3], &[]), sets(2, Some(2), 1), sets(1, Some(2), 0)];
        let mut cfg = Cfg::default();
        for (block, list) in [Vec::new(), head, inner, latch, Vec::new()].into_iter().enumerate() {
            let first = cfg.insns.len();
            for facts in list {
                let address = cfg.insns.len() as u64;
                cfg.insns.push(Insn { address, len: 1, flow: Flow::Next, facts });
            }
            let next = [&[1][..], &[2], &[2, 3], &[1, 4], &[]][block].to_vec();
            let before = [&[][..], &[0, 3], &[1, 2], &[2], &[3]][block].to_vec();
            cfg.blocks.push(Block { first, end: cfg.insns.len(), next, before, never_returns: false });
        }
        find(&cfg)
    }

    #[test]
    fn a_way_round_that_takes_up_where_it_stood_is_no_inner_loop() {
        let one = [a_loop(1, &[1, 2, 3], None, &[])];
        assert_eq!(around(vec![sets(2, Some(1), 0)], Vec::new()), one);
        // Put at its bound at the end of the outer turn.
        let bound = vec![sets(2, Some(3), 0), facts(Class::Compare, &[2, 3], &[])];
        assert_eq!(around(Vec::new(), bound), one);
    }

    #[test]
    fn a_loop_that_the_outer_turn_sets_up_stays() {
        let both = [a_loop(1, &[1, 2, 3], None, &[]), a_loop(2, &[2], Some(0), &[])];
        assert_eq!(around(vec![sets(2, None, 0)], Vec::new()), both);
        assert_eq!(around(Vec::new(), vec![sets(2, None, 0)]), both);
        // Twice what the inner loop left.
        let mut twice = facts(Class::Move, &[1], &[2]);
        twice.sets = Some(Sum { to: Reg(2), base: Some(Reg(1)), index: Some(Reg(1)), scale: 1, disp: 0 });
        assert_eq!(around(vec![twice], Vec::new()), both);
        // The outer loop's own counter.
        assert_eq!(around(vec![sets(2, Some(4), 0)], vec![sets(4, Some(4), 1)]), both);
        // A copy of a register that stays, which nothing compares it with.
        assert_eq!(around(vec![sets(2, Some(4), 0)], Vec::new()), both);
        // The bound is loaded anew in each turn.
        let mut load = facts(Class::Move, &[5], &[3]);
        load.mem = Some(Mem { base: Some(Reg(5)), index: None, scale: 1, disp: 0, size: 8, read: true, write: false });
        assert_eq!(around(vec![load], Vec::new()), both);
    }

    #[test]
    fn no_blocks_and_no_cycle_have_no_loops() {
        assert!(find(&Cfg::default()).is_empty());
        assert!(find(&graph(3, &[(0, 1), (0, 2), (1, 2)])).is_empty());
    }

    #[test]
    fn nested_loops_and_a_self_loop() {
        let cfg = graph(5, &[(0, 1), (1, 2), (2, 2), (2, 3), (3, 1), (3, 4)]);
        assert_eq!(find(&cfg), [a_loop(1, &[1, 2, 3], None, &[]), a_loop(2, &[2], Some(0), &[])]);
    }

    #[test]
    fn two_back_edges_to_one_header_are_one_loop() {
        let cfg = graph(4, &[(0, 1), (1, 2), (1, 3), (2, 1), (3, 1)]);
        assert_eq!(find(&cfg), [a_loop(1, &[1, 2, 3], None, &[])]);
    }

    #[test]
    fn an_outer_loop_stands_first_also_with_a_higher_header() {
        // The outer header is at address 30, the inner one at 10.
        let cfg = graph_at(&[0, 30, 10, 20], &[(0, 1), (1, 2), (2, 2), (2, 3), (3, 1)]);
        assert_eq!(find(&cfg), [a_loop(1, &[1, 2, 3], None, &[]), a_loop(2, &[2], Some(0), &[])]);
    }

    #[test]
    fn a_cycle_with_two_entries() {
        let cfg = graph(3, &[(0, 1), (0, 2), (1, 2), (2, 1)]);
        assert_eq!(find(&cfg), [a_loop(1, &[1, 2], None, &[2])]);
    }

    #[test]
    fn a_cycle_with_two_entries_holds_the_loop_inside_it() {
        let cfg = graph(4, &[(0, 1), (0, 2), (1, 2), (2, 1), (2, 3), (3, 2)]);
        assert_eq!(find(&cfg), [a_loop(1, &[1, 2, 3], None, &[2]), a_loop(2, &[2, 3], Some(0), &[])]);
    }

    #[test]
    fn a_cycle_that_cannot_be_reached_is_no_loop() {
        assert!(find(&graph(3, &[(1, 2), (2, 1)])).is_empty());
    }

    #[test]
    fn a_long_loop_with_a_shared_exit() {
        let count = 100_000;
        let mut edges: Vec<(usize, usize)> = (0..count - 2).map(|i| (i, i + 1)).collect();
        edges.extend((0..count - 2).map(|i| (i, count - 1)));
        edges.push((count - 2, 1));
        let loops = find(&graph(100_000, &edges));
        assert_eq!(loops.len(), 1);
        assert_eq!((loops[0].header, loops[0].blocks.len()), (1, count - 2));
    }
}
