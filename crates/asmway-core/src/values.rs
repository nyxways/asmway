//! What a loop hands from one turn to the next, and where a value comes from.

use crate::model::{Cfg, Facts, Loop, Reg};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holder {
    General(Reg),
    /// By number.
    Vector(u8),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoopValues {
    /// Sorted by holder.
    pub carried: Vec<Carried>,
    /// Read in the loop and never written there.
    pub constant: Vec<Holder>,
}

/// Read in a turn before it is written there, and written in the loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    pub holder: Holder,
    pub turn: Turn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    /// Each turn adds this and nothing else: a counter or a pointer.
    Step(i64),
    /// The longest chain of instructions, by their index in `Cfg::insns`, that takes the value of one turn to the one of
    /// the next. They cannot run at the same time, so they bound how fast the loop can go.
    Chain(Vec<usize>),
}

/// One for each of `loops`.
#[must_use]
pub fn of_loops(cfg: &Cfg, loops: &[Loop]) -> Vec<LoopValues> {
    // For each block, the loop it is the header of.
    let mut headed = vec![None; cfg.blocks.len()];
    for (index, one) in loops.iter().enumerate() {
        if let Some(slot) = headed.get_mut(one.header) {
            *slot = Some(index);
        }
    }
    // Scratch that the loops share: the place of a block in a pass, and the link of an instruction in a chain.
    let mut place = vec![NONE; cfg.blocks.len()];
    let mut link = vec![NONE; cfg.insns.len()];
    loops.iter().map(|one| values(cfg, loops, &headed, one, &mut place, &mut link)).collect()
}

/// The instructions that may have written what the instruction `at` reads from `holder`. Sorted. `None` among them: the
/// value is there when the function starts.
#[must_use]
pub fn origins(cfg: &Cfg, at: usize, holder: Holder) -> Vec<Option<usize>> {
    let wanted = bit(holder);
    let start = cfg.blocks.iter().enumerate().find(|(_, block)| (block.first..block.end).contains(&at));
    let Some((start, block)) = start.filter(|_| wanted != 0) else {
        return Vec::new();
    };
    let last_write = |from: usize, to: usize| {
        let insns = cfg.insns.get(from..to).unwrap_or_default();
        insns.iter().rposition(|insn| writes(&insn.facts) & wanted != 0).map(|found| from.saturating_add(found))
    };
    if let Some(write) = last_write(block.first, at) {
        return vec![Some(write)];
    }

    // Code that cannot run writes nothing that code which runs could read.
    let reachable = reachable(cfg);
    let runs = |block: usize| reachable.get(block) == Some(&true);
    let mut found = Vec::new();
    let mut seen = vec![false; cfg.blocks.len()];
    let mut entry = start == 0;
    let mut work = vec![start];
    while let Some(block) = work.pop() {
        for &from in before_of(cfg, block) {
            if runs(start) && !runs(from) {
                continue;
            }
            let Some(seen) = seen.get_mut(from).filter(|seen| !**seen) else {
                continue;
            };
            *seen = true;
            let write = cfg.blocks.get(from).and_then(|b| last_write(b.first, b.end));
            if let Some(write) = write {
                found.push(Some(write));
            } else {
                entry |= from == 0;
                work.push(from);
            }
        }
    }
    if entry {
        found.push(None);
    }
    found.sort_unstable();
    found
}

/// Holders as bits: the general registers first, then the vector registers.
type Set = u128;
const GENERAL: usize = 64;
const HOLDERS: usize = 96;
/// No block, no instruction.
const NONE: usize = usize::MAX;

/// Something for each holder.
type State<T> = [T; HOLDERS];
/// The longest chain that made a value: its length and its last instruction. `None`: the value does not depend on where
/// the chains start.
type Chain = Option<(usize, usize)>;

/// 0 for the stack pointer and for numbers that no register has.
fn bit(holder: Holder) -> Set {
    match holder {
        Holder::General(reg) if reg.0 < 64 && reg != Reg::SP => 1 << reg.0,
        Holder::Vector(number) if number < 32 => (1 << GENERAL) << number,
        Holder::General(_) | Holder::Vector(_) => 0,
    }
}

fn holder(index: usize) -> Holder {
    let number = |index: usize| u8::try_from(index).unwrap_or(u8::MAX);
    match index.checked_sub(GENERAL) {
        Some(vector) => Holder::Vector(number(vector)),
        None => Holder::General(Reg(number(index))),
    }
}

fn set_of(general: u64, vectors: u32) -> Set {
    Set::from(general & !(1 << Reg::SP.0)) | (Set::from(vectors) << GENERAL)
}

fn reads(facts: &Facts) -> Set {
    set_of(facts.reads.0, facts.vectors_read.0)
}

fn writes(facts: &Facts) -> Set {
    set_of(facts.writes.0, facts.vectors_written.0)
}

fn members(set: Set) -> impl Iterator<Item = usize> {
    (0..HOLDERS).filter(move |&index| (set >> index) & 1 != 0)
}

fn next_of(cfg: &Cfg, block: usize) -> &[usize] {
    cfg.blocks.get(block).map_or(&[], |b| b.next.as_slice())
}

fn before_of(cfg: &Cfg, block: usize) -> &[usize] {
    cfg.blocks.get(block).map_or(&[], |b| b.before.as_slice())
}

/// The blocks that can be reached from block 0.
fn reachable(cfg: &Cfg) -> Vec<bool> {
    let mut seen = vec![false; cfg.blocks.len()];
    let mut work = Vec::new();
    if let Some(first) = seen.first_mut() {
        *first = true;
        work.push(0);
    }
    while let Some(block) = work.pop() {
        for &to in next_of(cfg, block) {
            if let Some(seen) = seen.get_mut(to).filter(|seen| !**seen) {
                *seen = true;
                work.push(to);
            }
        }
    }
    seen
}

fn values(
    cfg: &Cfg,
    loops: &[Loop],
    headed: &[Option<usize>],
    one: &Loop,
    place: &mut [usize],
    link: &mut [usize],
) -> LoopValues {
    let mut read: Set = 0;
    let mut written: Set = 0;
    let mut written_twice: Set = 0;
    // For each holder, the last instruction that writes it and the block of that one.
    let mut writer = [(NONE, NONE); HOLDERS];
    for &block in &one.blocks {
        let first = cfg.blocks.get(block).map_or(0, |b| b.first);
        for (offset, insn) in cfg.insns_of(block).iter().enumerate() {
            let writes = writes(&insn.facts);
            read |= reads(&insn.facts);
            written_twice |= written & writes;
            written |= writes;
            for index in members(writes) {
                if let Some(slot) = writer.get_mut(index) {
                    *slot = (first.saturating_add(offset), block);
                }
            }
        }
    }
    let constant = members(read & !written).map(holder).collect();
    let carried = exposed(cfg, one) & written;
    if carried == 0 {
        return LoopValues { carried: Vec::new(), constant };
    }

    let mut steps: State<Option<i64>> = [None; HOLDERS];
    for index in members(carried & !written_twice) {
        let Some(&(at, block)) = writer.get(index) else {
            continue;
        };
        let step = cfg.insns.get(at).and_then(|insn| insn.facts.step());
        let Some(step) = step.filter(|step| usize::from(step.reg.0) == index) else {
            continue;
        };
        if once_each_turn(cfg, one, block)
            && let Some(slot) = steps.get_mut(index)
        {
            *slot = Some(step.by);
        }
    }

    let pass = Pass::new(cfg, loops, headed, one, place);
    let group = groups(cfg, &pass, carried);
    let carried = members(carried)
        .map(|index| {
            let turn = match steps.get(index).copied().flatten() {
                Some(by) => Turn::Step(by),
                None => Turn::Chain(chain(cfg, &pass, index, group.get(index).copied().unwrap_or(0), link)),
            };
            Carried { holder: holder(index), turn }
        })
        .collect();
    LoopValues { carried, constant }
}

/// What a path from the header, inside the loop, reads before it writes it.
fn exposed(cfg: &Cfg, one: &Loop) -> Set {
    let local = |block: usize| one.blocks.binary_search(&block).ok();
    // For each block of the loop: what it reads before writing it, and what it writes.
    let summaries: Vec<(Set, Set)> = one
        .blocks
        .iter()
        .map(|&block| {
            cfg.insns_of(block).iter().fold((0, 0), |(used, defined), insn| {
                (used | (reads(&insn.facts) & !defined), defined | writes(&insn.facts))
            })
        })
        .collect();
    let mut live: Vec<Set> = vec![0; one.blocks.len()];
    let mut queued = vec![true; one.blocks.len()];
    let mut work: Vec<usize> = (0..one.blocks.len()).collect();
    while let Some(at) = work.pop() {
        let (Some(&block), Some(&(used, defined))) = (one.blocks.get(at), summaries.get(at)) else {
            continue;
        };
        if let Some(queued) = queued.get_mut(at) {
            *queued = false;
        }
        let after = next_of(cfg, block)
            .iter()
            .filter_map(|&to| local(to).and_then(|to| live.get(to)))
            .fold(0, |all, &set| all | set);
        let new = used | (after & !defined);
        let Some(slot) = live.get_mut(at).filter(|slot| **slot != new) else {
            continue;
        };
        *slot = new;
        for from in before_of(cfg, block).iter().filter_map(|&from| local(from)) {
            if let Some(queued) = queued.get_mut(from).filter(|queued| !**queued) {
                *queued = true;
                work.push(from);
            }
        }
    }
    local(one.header).and_then(|at| live.get(at)).copied().unwrap_or(0)
}

/// Whether every turn runs the block, and no turn runs it twice.
fn once_each_turn(cfg: &Cfg, one: &Loop, block: usize) -> bool {
    block == one.header || (!path(cfg, one, one.header, one.header, block) && !path(cfg, one, block, block, one.header))
}

/// Whether there is a path of at least one edge inside the loop from `from` to `to` that does not go through `avoid`.
fn path(cfg: &Cfg, one: &Loop, from: usize, to: usize, avoid: usize) -> bool {
    let mut seen = vec![false; one.blocks.len()];
    let mut work = vec![from];
    while let Some(block) = work.pop() {
        for &next in next_of(cfg, block) {
            if next == to {
                return true;
            }
            let local = one.blocks.binary_search(&next).ok().filter(|_| next != avoid);
            if let Some(seen) = local.and_then(|at| seen.get_mut(at)).filter(|seen| !**seen) {
                *seen = true;
                work.push(next);
            }
        }
    }
    false
}

/// One turn of a loop: its blocks in an order in which every edge that counts goes forward. An inner loop is passed
/// through once.
struct Pass {
    /// The header first.
    order: Vec<usize>,
    /// For each of `order`, the places in it that lead there.
    before: Vec<Vec<usize>>,
    /// The places that lead back to the header.
    latches: Vec<usize>,
}

impl Pass {
    /// `place` is all `NONE`, before and after.
    fn new(cfg: &Cfg, loops: &[Loop], headed: &[Option<usize>], one: &Loop, place: &mut [usize]) -> Self {
        // Where a block goes within the turn, and whether it ends the turn.
        let successors = |block: usize| {
            let mut found = Vec::new();
            let mut ends = false;
            let mut add = |to: usize| {
                if to == one.header {
                    ends = true;
                } else if one.blocks.binary_search(&to).is_ok() {
                    found.push(to);
                }
            };
            for &to in next_of(cfg, block) {
                let inner = headed
                    .get(to)
                    .copied()
                    .flatten()
                    .filter(|_| to != one.header && one.blocks.binary_search(&to).is_ok())
                    .and_then(|index| loops.get(index))
                    .filter(|inner| inner.blocks.binary_search(&block).is_ok());
                if let Some(inner) = inner {
                    // Back to an inner header: what was computed leaves the inner loop from there.
                    let exits = next_of(cfg, to).iter().filter(|&after| inner.blocks.binary_search(after).is_err());
                    exits.for_each(|&after| add(after));
                } else {
                    add(to);
                }
            }
            (found, ends)
        };

        // Reverse postorder, without recursion. Until the places are known, 0 marks a block as seen.
        let mut done_blocks = Vec::new();
        if let Some(slot) = place.get_mut(one.header) {
            *slot = 0;
        }
        let mut stack = vec![(one.header, successors(one.header), 0_usize)];
        while let Some((block, after, done)) = stack.pop() {
            if let Some(&to) = after.0.get(done) {
                stack.push((block, after, done.saturating_add(1)));
                if let Some(slot) = place.get_mut(to).filter(|slot| **slot == NONE) {
                    *slot = 0;
                    stack.push((to, successors(to), 0));
                }
            } else {
                done_blocks.push((block, after));
            }
        }
        done_blocks.reverse();
        for (at, &(block, _)) in done_blocks.iter().enumerate() {
            if let Some(slot) = place.get_mut(block) {
                *slot = at;
            }
        }

        let mut before = vec![Vec::new(); done_blocks.len()];
        let mut latches = Vec::new();
        for (at, (_, (after, ends))) in done_blocks.iter().enumerate() {
            for &to in after {
                let to = place.get(to).copied().unwrap_or(NONE);
                // An edge that goes back closes a cycle.
                if let Some(list) = before.get_mut(to).filter(|_| to > at) {
                    list.push(at);
                }
            }
            if *ends {
                latches.push(at);
            }
        }
        let order: Vec<usize> = done_blocks.into_iter().map(|(block, _)| block).collect();
        for &block in &order {
            if let Some(slot) = place.get_mut(block) {
                *slot = NONE;
            }
        }
        Self { order, before, latches }
    }

    /// Runs `through` over the blocks, and gives what the next turn gets.
    fn forward<T: Copy + Default>(
        &self,
        start: State<T>,
        join: impl Fn(T, T) -> T,
        mut through: impl FnMut(&mut State<T>, usize),
    ) -> State<T> {
        let merge = |out: &[State<T>], from: &[usize]| {
            let mut state = [T::default(); HOLDERS];
            for other in from.iter().filter_map(|&at| out.get(at)) {
                for (slot, &value) in state.iter_mut().zip(other) {
                    *slot = join(*slot, value);
                }
            }
            state
        };
        let mut out: Vec<State<T>> = Vec::with_capacity(self.order.len());
        for (at, (&block, before)) in self.order.iter().zip(&self.before).enumerate() {
            let mut state = if at == 0 { start } else { merge(&out, before) };
            through(&mut state, block);
            out.push(state);
        }
        merge(&out, &self.latches)
    }
}

/// For each carried holder, the holders that it feeds and is fed by, over any number of turns.
fn groups(cfg: &Cfg, pass: &Pass, carried: Set) -> State<Set> {
    // For each holder, the carried values of the last turn that its value depends on.
    let mut start: State<Set> = [0; HOLDERS];
    for (index, slot) in start.iter_mut().enumerate() {
        *slot = carried & (1 << index);
    }
    let end = pass.forward(
        start,
        |a, b| a | b,
        |state, block| {
            for insn in cfg.insns_of(block) {
                let from = members(reads(&insn.facts)).filter_map(|i| state.get(i)).fold(0, |all, &set| all | set);
                for index in members(writes(&insn.facts)) {
                    if let Some(slot) = state.get_mut(index) {
                        *slot = from;
                    }
                }
            }
        },
    );

    let mut feeds: State<Set> = [0; HOLDERS];
    for (index, slot) in feeds.iter_mut().enumerate() {
        for (other, &set) in end.iter().enumerate() {
            *slot |= ((set >> index) & 1) << other;
        }
    }
    for through in 0..HOLDERS {
        let onward = feeds.get(through).copied().unwrap_or(0);
        for slot in &mut feeds {
            if (*slot >> through) & 1 != 0 {
                *slot |= onward;
            }
        }
    }
    let mut groups: State<Set> = [0; HOLDERS];
    for (index, group) in groups.iter_mut().enumerate() {
        let fed = feeds.get(index).copied().unwrap_or(0);
        let back = members(fed).filter(|&other| feeds.get(other).is_some_and(|set| (set >> index) & 1 != 0));
        *group = back.fold(0, |all, other| all | (1 << other));
    }
    groups
}

/// The longest chain of one turn from the value that `source` has at the header to a value that the next turn gets in
/// one of `group`.
fn chain(cfg: &Cfg, pass: &Pass, source: usize, group: Set, link: &mut [usize]) -> Vec<usize> {
    if group == 0 {
        return Vec::new();
    }
    let mut start: State<Chain> = [None; HOLDERS];
    if let Some(slot) = start.get_mut(source) {
        *slot = Some((0, NONE));
    }
    let end = pass.forward(start, Ord::max, |state, block| {
        let first = cfg.blocks.get(block).map_or(0, |b| b.first);
        for (offset, insn) in cfg.insns_of(block).iter().enumerate() {
            let writes = writes(&insn.facts);
            if writes == 0 {
                continue;
            }
            let at = first.saturating_add(offset);
            let longest = members(reads(&insn.facts)).filter_map(|i| state.get(i).copied().flatten()).max();
            let made = longest.map(|(length, last)| {
                if let Some(slot) = link.get_mut(at) {
                    *slot = last;
                }
                (length.saturating_add(1), at)
            });
            for index in members(writes) {
                if let Some(slot) = state.get_mut(index) {
                    *slot = made;
                }
            }
        }
    });

    let longest = members(group).filter_map(|i| end.get(i).copied().flatten()).max();
    let (length, mut at) = longest.unwrap_or((0, NONE));
    let mut found = Vec::new();
    while found.len() < length && at != NONE {
        found.push(at);
        at = link.get(at).copied().unwrap_or(NONE);
    }
    found.reverse();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Class, Flow, Insn, RegSet, Sum, VecSet};

    const RAX: u8 = 0;
    const RCX: u8 = 1;
    const RDX: u8 = 2;
    const RBX: u8 = 3;
    const RSI: u8 = 6;
    const RDI: u8 = 7;
    const XMM0: u8 = 64;
    const XMM1: u8 = 65;

    /// Registers below 64 are general ones, those from 64 on vector ones.
    fn op(reads: &[u8], writes: &[u8]) -> Facts {
        let sets = |numbers: &[u8]| {
            let (mut general, mut vectors) = (RegSet::default(), VecSet::default());
            for &number in numbers {
                if number < 64 {
                    general.add(Reg(number));
                } else {
                    vectors.add(number - 64);
                }
            }
            (general, vectors)
        };
        let ((reads, vectors_read), (writes, vectors_written)) = (sets(reads), sets(writes));
        Facts {
            class: Class::Other,
            packed: 0,
            mem: None,
            reads,
            writes,
            vectors_read,
            vectors_written,
            sets: None,
            frame_address: None,
            sp_change: 0,
            kind: 0,
        }
    }

    fn add(reg: u8, by: i64) -> Facts {
        let sum = Sum { to: Reg(reg), base: Some(Reg(reg)), index: None, scale: 1, disp: by };
        Facts { sets: Some(sum), ..op(&[reg], &[reg]) }
    }

    fn graph(blocks: &[Vec<Facts>], edges: &[(usize, usize)]) -> Cfg {
        let mut cfg = Cfg::default();
        for block in blocks {
            let first = cfg.insns.len();
            for facts in block {
                let address = cfg.insns.len() as u64;
                cfg.insns.push(Insn { address, len: 1, flow: Flow::Next, facts: facts.clone() });
            }
            let end = cfg.insns.len();
            cfg.blocks.push(Block { first, end, next: Vec::new(), before: Vec::new(), never_returns: false });
        }
        for &(from, to) in edges {
            cfg.blocks[from].next.push(to);
            cfg.blocks[to].before.push(from);
        }
        cfg
    }

    fn a_loop(header: usize, blocks: &[usize], parent: Option<usize>) -> Loop {
        Loop { header, blocks: blocks.to_vec(), parent, other_entries: Vec::new() }
    }

    fn step(reg: u8, by: i64) -> Carried {
        Carried { holder: holder(usize::from(reg)), turn: Turn::Step(by) }
    }

    fn chained(reg: u8, insns: &[usize]) -> Carried {
        Carried { holder: holder(usize::from(reg)), turn: Turn::Chain(insns.to_vec()) }
    }

    /// The values of a loop of one block, which starts at instruction 1.
    fn single(body: Vec<Facts>) -> LoopValues {
        let cfg = graph(&[vec![op(&[], &[])], body, vec![]], &[(0, 1), (1, 1), (1, 2)]);
        of_loops(&cfg, &[a_loop(1, &[1], None)]).remove(0)
    }

    #[test]
    fn a_counter_a_vector_accumulator_and_constants() {
        let values = single(vec![op(&[XMM0, RDI, RCX], &[XMM0]), add(RCX, 8), op(&[RCX, RSI, Reg::SP.0], &[])]);
        assert_eq!(values.carried, [step(RCX, 8), chained(XMM0, &[1])]);
        assert_eq!(values.constant, [Holder::General(Reg(RSI)), Holder::General(Reg(RDI))]);
    }

    #[test]
    fn registers_that_feed_each_other_are_one_chain() {
        let values = single(vec![op(&[RAX, RBX], &[RAX]), op(&[RBX, RAX], &[RBX])]);
        assert_eq!(values.carried, [chained(RAX, &[1, 2]), chained(RBX, &[1, 2])]);
    }

    #[test]
    fn a_swap_is_followed_for_one_turn() {
        let values = single(vec![op(&[RAX], &[RDX]), op(&[RBX], &[RAX]), op(&[RDX], &[RBX])]);
        assert_eq!(values.carried, [chained(RAX, &[1, 3]), chained(RBX, &[2])]);
    }

    #[test]
    fn a_value_that_does_not_depend_on_the_last_one() {
        let values = single(vec![op(&[XMM0], &[XMM1]), op(&[RDI], &[XMM0])]);
        assert_eq!(values.carried, [chained(XMM0, &[])]);
        // Written before it is read: nothing is handed on.
        assert_eq!(single(vec![op(&[], &[RAX]), op(&[RAX], &[])]), LoopValues::default());
    }

    #[test]
    fn two_writes_or_a_skipped_step_are_no_step() {
        assert_eq!(single(vec![add(RCX, 1), add(RCX, 2)]).carried, [chained(RCX, &[1, 2])]);

        let blocks = [vec![], vec![op(&[RCX], &[])], vec![add(RCX, 1)], vec![]];
        let cfg = graph(&blocks, &[(0, 1), (1, 2), (1, 3), (2, 3), (3, 1)]);
        let values = of_loops(&cfg, &[a_loop(1, &[1, 2, 3], None)]);
        assert_eq!(values[0].carried, [chained(RCX, &[1])]);
    }

    #[test]
    fn an_inner_loop_that_is_tested_at_its_top() {
        let blocks = [vec![], vec![], vec![op(&[RSI], &[])], vec![op(&[RAX, RDX], &[RAX]), add(RCX, 1)], vec![]];
        let cfg = graph(&blocks, &[(0, 1), (1, 2), (2, 3), (3, 2), (2, 4), (4, 1)]);
        let values = of_loops(&cfg, &[a_loop(1, &[1, 2, 3, 4], None), a_loop(2, &[2, 3], Some(0))]);
        assert_eq!(values[0].carried, [chained(RAX, &[1]), chained(RCX, &[2])]);
        assert_eq!(values[1].carried, [chained(RAX, &[1]), step(RCX, 1)]);
    }

    #[test]
    fn a_loop_with_two_entries() {
        let blocks = [vec![], vec![op(&[RAX], &[RBX])], vec![op(&[RBX], &[RAX]), add(RCX, -1)]];
        let cfg = graph(&blocks, &[(0, 1), (0, 2), (1, 2), (2, 1)]);
        let found = Loop { other_entries: vec![2], ..a_loop(1, &[1, 2], None) };
        let values = of_loops(&cfg, &[found]);
        assert_eq!(values[0].carried, [chained(RAX, &[0, 1]), step(RCX, -1)]);
    }

    #[test]
    fn blocks_that_are_not_there() {
        assert_eq!(of_loops(&Cfg::default(), &[a_loop(7, &[7], None)]), [LoopValues::default()]);
    }

    #[test]
    fn origins_over_a_loop_and_from_the_entry() {
        // Block 2 cannot be reached.
        let blocks = [vec![op(&[], &[RAX])], vec![op(&[RAX], &[]), op(&[], &[RAX])], vec![op(&[], &[RAX, RBX])]];
        let cfg = graph(&blocks, &[(0, 1), (1, 1), (2, 1)]);
        assert_eq!(origins(&cfg, 1, Holder::General(Reg(RAX))), [Some(0), Some(2)]);
        assert_eq!(origins(&cfg, 2, Holder::General(Reg(RAX))), [Some(0), Some(2)]);
        assert_eq!(origins(&cfg, 1, Holder::General(Reg(RBX))), [None]);
        assert_eq!(origins(&cfg, 0, Holder::Vector(0)), [None]);
        assert!(origins(&cfg, 9, Holder::General(Reg(RAX))).is_empty());
        assert!(origins(&cfg, 1, Holder::General(Reg::SP)).is_empty());
        assert!(origins(&cfg, 1, Holder::Vector(40)).is_empty());
    }
}
