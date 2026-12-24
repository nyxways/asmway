//! What the registers hold during one turn of a loop, as sums of what they held when it began.
//!
//! An address is often made anew in each turn from something that steps, and steps can go through other registers. Put
//! back to the values at the start of the turn, both are plain.
//!
//! Where registers ran out, a turn reloads a base or an index from the stack. So the slots of the own frame that the
//! loop loads whole registers from are followed like registers, under numbers that no register has.

use std::collections::BTreeMap;

use crate::model::{Cfg, Class, Facts, Flow, Insn, Loop, Mem, Reg, RegSet};

/// A sum with more registers says too little to follow it.
const MAX_PARTS: usize = 4;
/// The number that stands for the first slot. General registers are below it.
const FIRST_SLOT: u8 = 64;
/// Bytes of a general register of a 64-bit machine.
const WHOLE: u16 = 8;
/// A function with more instructions is not searched for addresses of its frame, so that many loops in it stay cheap.
const FRAME_SEARCH: usize = 1 << 16;

/// The registers and slots at the start of the turn, each times a number that is not 0, and a constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Linear {
    /// Sorted by register. The places that are not used are all alike, at the end, with a 0.
    parts: [(Reg, i64); MAX_PARTS],
    pub constant: i64,
}

const NO_PART: (Reg, i64) = (Reg(u8::MAX), 0);

impl Linear {
    fn number(constant: i64) -> Self {
        Self { parts: [NO_PART; MAX_PARTS], constant }
    }

    fn of(reg: Reg) -> Self {
        let mut one = Self::number(0);
        if let Some(first) = one.parts.first_mut() {
            *first = (reg, 1);
        }
        one
    }

    pub fn parts(&self) -> impl Iterator<Item = (Reg, i64)> + use<> {
        self.parts.into_iter().take_while(|&(_, times)| times != 0)
    }

    /// `None`: too many parts.
    fn plus(mut self, other: &Self, times: i64) -> Option<Self> {
        self.constant = self.constant.wrapping_add(other.constant.wrapping_mul(times));
        for (reg, part) in other.parts() {
            let part = part.wrapping_mul(times);
            let slot = self.parts.iter_mut().find(|(there, times)| *there == reg || *times == 0)?;
            *slot = (reg, slot.1.wrapping_add(part));
            if slot.1 == 0 {
                *slot = NO_PART;
            }
            self.parts.sort_unstable();
        }
        Some(self)
    }
}

/// The offsets from the stack pointer of the slots that are followed, sorted. The one at place n has the number
/// `FIRST_SLOT + n`.
///
/// What is assumed: only a store of this function relative to the stack pointer writes such a slot. A call and a store
/// through another register cannot, because no slot is followed from the lowest address on that the function makes of
/// its frame, and compilers do not reload what they put where a callee may write (its arguments). A function with a
/// frame pointer does not write a slot through both registers.
#[derive(Debug, Default)]
struct Slots(Vec<i64>);

impl Slots {
    fn of(cfg: &Cfg, around: &Loop) -> Self {
        let insns = around.blocks.iter().flat_map(|&block| cfg.insns_of(block));
        // An offset from a stack pointer that moves names no one slot.
        let moves = insns.clone().any(|insn| {
            insn.facts.sp_change != 0 || (insn.facts.writes.has(Reg::SP) && !matches!(insn.flow, Flow::Call(_)))
        });
        let mut offsets: Vec<i64> = insns.filter_map(|insn| Some(whole_load(&insn.facts)?.1)).collect();
        if moves || offsets.is_empty() || cfg.insns.len() > FRAME_SEARCH {
            return Self::default();
        }
        let open = lowest_given_away(cfg);
        offsets.retain(|offset| offset.checked_add(WHOLE.into()).is_some_and(|end| end <= open));
        offsets.sort_unstable();
        offsets.dedup();
        // The last number marks a part that is not used.
        offsets.truncate(usize::from(u8::MAX - FIRST_SLOT));
        Self(offsets)
    }

    fn at(&self, offset: i64) -> Option<Reg> {
        let place = u8::try_from(self.0.binary_search(&offset).ok()?).ok()?;
        FIRST_SLOT.checked_add(place).map(Reg)
    }

    /// Those that share a byte with the access.
    fn touched(&self, mem: Mem) -> impl Iterator<Item = (Reg, i64)> {
        let end = mem.disp.saturating_add(mem.size.into());
        (FIRST_SLOT..)
            .map(Reg)
            .zip(self.0.iter().copied())
            .filter(move |&(_, offset)| offset < end && mem.disp < offset.saturating_add(WHOLE.into()))
    }
}

/// The access, if its address is the stack pointer and a constant.
fn own_frame(facts: &Facts) -> Option<Mem> {
    facts.mem.filter(|mem| mem.base == Some(Reg::SP) && mem.index.is_none())
}

/// The register that the instruction loads whole from the own frame, and the offset.
fn whole_load(facts: &Facts) -> Option<(Reg, i64)> {
    let mem = own_frame(facts)?;
    let to = facts.writes.0;
    // A conditional move reads what it writes, and does not always load.
    let loads = facts.class == Class::Move && mem.read && !mem.write && mem.size == WHOLE;
    if !loads || to.count_ones() != 1 || facts.reads.0 & to != 0 {
        return None;
    }
    Some((Reg(u8::try_from(to.trailing_zeros()).ok()?), mem.disp))
}

/// The register that a store to the own frame stores whole.
fn whole_store(facts: &Facts, mem: Mem) -> Option<Reg> {
    let mut from = facts.reads;
    from.0 &= !only(Reg::SP).0;
    let stores = facts.class == Class::Move && !mem.read && mem.size == WHOLE && facts.vectors_read.0 == 0;
    if !stores || from.0.count_ones() != 1 {
        return None;
    }
    Some(Reg(u8::try_from(from.0.trailing_zeros()).ok()?))
}

fn only(reg: Reg) -> RegSet {
    let mut set = RegSet::default();
    set.add(reg);
    set
}

/// The lowest offset from the stack pointer from which on other code or an index may reach the frame.
fn lowest_given_away(cfg: &Cfg) -> i64 {
    let framed = cfg.insns.iter().any(|insn| {
        insn.facts.writes == only(Reg::BP) && insn.facts.frame_address.is_some_and(|made| made.base == Reg::SP)
    });
    let mut lowest = i64::MAX;
    for facts in cfg.insns.iter().map(|insn| &insn.facts) {
        // Where an array ends is not known.
        if let Some(mem) = facts.mem.filter(|mem| mem.index.is_some()) {
            if mem.base == Some(Reg::SP) {
                lowest = lowest.min(mem.disp);
            } else if framed && mem.base == Some(Reg::BP) {
                return i64::MIN;
            }
        }
        // Setting the stack pointer or the frame pointer gives nothing away.
        if facts.writes == only(Reg::BP) || facts.writes.has(Reg::SP) {
            continue;
        }
        if let Some(made) = facts.frame_address {
            if made.base == Reg::SP {
                lowest = lowest.min(made.offset.unwrap_or(i64::MIN));
            } else if framed {
                return i64::MIN;
            }
            continue;
        }
        // Arithmetic on the stack pointer or the frame pointer: `add rcx, rbp`.
        let copies = matches!(facts.class, Class::Move | Class::IntAdd)
            && (facts.writes.0 != 0 || facts.mem.is_some_and(|mem| mem.write));
        let taken = [Some(Reg::SP), framed.then_some(Reg::BP)].into_iter().flatten().any(|reg| {
            facts.reads.has(reg) && !facts.mem.is_some_and(|mem| mem.base == Some(reg) || mem.index == Some(reg))
        });
        if copies && taken {
            return i64::MIN;
        }
    }
    lowest
}

/// The registers and slots that no longer hold what they held at the start, sorted. `None`: what they hold is not known.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct State(Vec<(Reg, Option<Linear>)>);

impl State {
    fn read(&self, reg: Reg) -> Option<Linear> {
        match self.0.binary_search_by_key(&reg, |&(there, _)| there) {
            Ok(at) => self.0.get(at)?.1,
            Err(_) => Some(Linear::of(reg)),
        }
    }

    fn write(&mut self, reg: Reg, value: Option<Linear>) {
        let same = value == Some(Linear::of(reg));
        match self.0.binary_search_by_key(&reg, |&(there, _)| there) {
            Ok(at) if same => {
                self.0.remove(at);
            }
            Ok(at) => {
                if let Some(slot) = self.0.get_mut(at) {
                    slot.1 = value;
                }
            }
            Err(_) if same => {}
            Err(at) => self.0.insert(at, (reg, value)),
        }
    }

    fn sum(&self, base: Option<Reg>, index: Option<Reg>, scale: i64, disp: i64) -> Option<Linear> {
        let mut sum = Linear::number(disp);
        for (reg, times) in [(base, 1), (index, scale)] {
            if let Some(reg) = reg {
                sum = sum.plus(&self.read(reg)?, times)?;
            }
        }
        Some(sum)
    }

    fn after(&mut self, insn: &Insn, slots: &Slots) {
        let facts = &insn.facts;
        let set = facts.sets.map(|s| (s.to, self.sum(s.base, s.index, s.scale, s.disp)));
        let loaded = whole_load(facts).and_then(|(to, offset)| Some((to, self.read(slots.at(offset)?))));
        let stored = own_frame(facts)
            .filter(|mem| mem.write)
            .map(|mem| (mem, whole_store(facts, mem).and_then(|from| self.read(from))));
        for reg in (0..64).map(Reg).filter(|&reg| facts.writes.has(reg)) {
            // A call leaves the stack pointer as it was.
            if reg == Reg::SP && (facts.sp_change != 0 || matches!(insn.flow, Flow::Call(_))) {
                let moved = self.sum(Some(Reg::SP), None, 1, facts.sp_change);
                self.write(reg, moved);
            } else {
                self.write(reg, None);
            }
        }
        if let Some((to, value)) = set.or(loaded) {
            self.write(to, value);
        }
        if let Some((mem, value)) = stored {
            for (slot, offset) in slots.touched(mem) {
                self.write(slot, value.filter(|_| offset == mem.disp && mem.size == WHOLE));
            }
        }
    }

    /// Keeps what both ways agree on, and says whether that is less than before.
    fn meet(&mut self, other: &Self) -> bool {
        let mut less = false;
        for (reg, known) in &mut self.0 {
            if known.is_some() && *known != other.read(*reg) {
                *known = None;
                less = true;
            }
        }
        // What only the other way has changed.
        for &(reg, there) in &other.0 {
            let known = self.read(reg);
            if known.is_some() && known != there {
                self.write(reg, None);
                less = true;
            }
        }
        less
    }
}

#[derive(Debug, Default)]
pub struct Turn {
    /// By the index of the instruction, those of inner loops left out. `None`: not known.
    addresses: BTreeMap<usize, Option<Linear>>,
    end: State,
}

impl Turn {
    /// `own`: the blocks of the loop that are in no inner loop.
    #[must_use]
    pub fn of(cfg: &Cfg, around: &Loop, own: &[usize]) -> Self {
        let slots = Slots::of(cfg, around);
        let mut starts: BTreeMap<usize, State> = BTreeMap::from([(around.header, State::default())]);
        let mut end: Option<State> = None;
        let mut work = vec![around.header];
        // Ends: what a block starts with only goes from known to unknown.
        while let Some(at) = work.pop() {
            let (Some(state), Some(here)) = (starts.get(&at), cfg.blocks.get(at)) else { continue };
            let mut state = state.clone();
            for insn in cfg.insns_of(at) {
                state.after(insn, &slots);
            }
            for &next in &here.next {
                if next == around.header {
                    match &mut end {
                        Some(end) => {
                            end.meet(&state);
                        }
                        None => end = Some(state.clone()),
                    }
                } else if around.blocks.binary_search(&next).is_ok() {
                    match starts.get_mut(&next) {
                        None => {
                            starts.insert(next, state.clone());
                            work.push(next);
                        }
                        Some(known) => {
                            if known.meet(&state) {
                                work.push(next);
                            }
                        }
                    }
                }
            }
        }

        let mut addresses = BTreeMap::new();
        for &block in own {
            let (Some(state), Some(here)) = (starts.get(&block), cfg.blocks.get(block)) else { continue };
            let mut state = state.clone();
            for (index, insn) in (here.first..).zip(cfg.insns_of(block)) {
                if let Some(Mem { base, index: by, scale, disp, .. }) = insn.facts.mem {
                    addresses.insert(index, state.sum(base, by, i64::from(scale), disp));
                }
                state.after(insn, &slots);
            }
        }
        Self { addresses, end: end.unwrap_or_default() }
    }

    /// The address that the instruction with this index reads or writes.
    #[must_use]
    pub fn address(&self, index: usize) -> Option<&Linear> {
        self.addresses.get(&index)?.as_ref()
    }

    /// How much a sum grows from one turn to the next. `None`: not by a constant.
    #[must_use]
    pub fn grows(&self, sum: &Linear) -> Option<i64> {
        let by = self.growth(sum)?;
        by.parts().next().is_none().then_some(by.constant)
    }

    /// Whether a sum grows by the same in every turn, by a number that only the running program knows.
    #[must_use]
    pub fn grows_by_a_register(&self, sum: &Linear) -> bool {
        self.growth(sum).is_some_and(|by| {
            by.parts().next().is_some() && by.parts().all(|(reg, _)| self.end.read(reg) == Some(Linear::of(reg)))
        })
    }

    /// The constants, none of them 0, by which registers and slots grow in every turn.
    pub fn steps(&self) -> impl Iterator<Item = i64> + '_ {
        self.end.0.iter().filter_map(move |&(reg, _)| self.grows(&Linear::of(reg)).filter(|&by| by != 0))
    }

    fn growth(&self, sum: &Linear) -> Option<Linear> {
        sum.parts().try_fold(Linear::number(0), |total, (reg, times)| {
            let by = self.end.read(reg)?.plus(&Linear::of(reg), -1)?;
            total.plus(&by, times)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, FrameAddress, Sum};

    const A: Reg = Reg(0);
    const B: Reg = Reg(1);
    const C: Reg = Reg(2);

    fn sets(to: Reg, base: Option<Reg>, index: Option<(Reg, i64)>, disp: i64) -> Facts {
        let mut facts = Facts::nothing(Class::IntAdd);
        facts.writes.add(to);
        facts.sets = Some(Sum { to, base, index: index.map(|i| i.0), scale: index.map_or(1, |i| i.1), disp });
        facts
    }

    fn load(base: Reg, index: Option<Reg>, disp: i64) -> Facts {
        let mem = Mem { base: Some(base), index, scale: 4, disp, size: 4, read: true, write: false };
        Facts { mem: Some(mem), ..Facts::nothing(Class::Move) }
    }

    /// The first block is the header, and each names the blocks after it.
    fn turn(blocks: Vec<(Vec<Facts>, Vec<usize>)>) -> Turn {
        let mut cfg = Cfg::default();
        for (facts, next) in blocks {
            let first = cfg.insns.len();
            cfg.insns.extend(facts.into_iter().map(|facts| Insn { address: 0, len: 1, flow: Flow::Next, facts }));
            cfg.blocks.push(Block { first, end: cfg.insns.len(), next, before: Vec::new(), never_returns: false });
        }
        let blocks: Vec<usize> = (0..cfg.blocks.len()).collect();
        let around = Loop { header: 0, blocks: blocks.clone(), parent: None, other_entries: Vec::new() };
        Turn::of(&cfg, &around, &blocks)
    }

    fn grows(turn: &Turn, index: usize) -> Option<i64> {
        turn.grows(turn.address(index)?)
    }

    #[test]
    fn an_address_made_in_the_turn() {
        // c = a + b; load [c]; a += 8
        let turn =
            turn(vec![(vec![sets(C, Some(A), Some((B, 1)), 0), load(C, None, 4), sets(A, Some(A), None, 8)], vec![0])]);
        assert_eq!(
            turn.address(1),
            Linear::of(A).plus(&Linear::of(B), 1).and_then(|sum| sum.plus(&Linear::number(4), 1)).as_ref()
        );
        assert_eq!(grows(&turn, 1), Some(8));
    }

    #[test]
    fn a_step_through_another_register() {
        // b = a; load [b]; a = b + 32
        let turn = turn(vec![(vec![sets(B, Some(A), None, 0), load(B, None, 0), sets(A, Some(B), None, 32)], vec![0])]);
        assert_eq!(grows(&turn, 1), Some(32));
    }

    #[test]
    fn an_index_counts_times_its_scale() {
        let turn = turn(vec![(vec![load(A, Some(B), 0), sets(B, Some(B), None, 2)], vec![0])]);
        assert_eq!(grows(&turn, 0), Some(8));
        assert_eq!(turn.grows(&Linear::number(7)), Some(0));
    }

    #[test]
    fn a_step_by_a_register() {
        let by_register = |turn: &Turn| turn.address(0).is_some_and(|sum| turn.grows_by_a_register(sum));
        let step = sets(A, Some(A), Some((B, 4)), 0);
        let steady = turn(vec![(vec![load(A, None, 0), step.clone()], vec![0])]);
        assert_eq!((by_register(&steady), grows(&steady, 0)), (true, None));
        let growing = turn(vec![(vec![load(A, None, 0), step.clone(), sets(B, Some(B), None, 1)], vec![0])]);
        assert!(!by_register(&growing));
        // Not in every turn.
        let at_times = turn(vec![(vec![load(A, None, 0)], vec![0, 1]), (vec![step], vec![0])]);
        assert!(!by_register(&at_times));
        assert!(!by_register(&turn(vec![(vec![load(A, None, 0), sets(A, Some(A), None, 4)], vec![0])])));
    }

    #[test]
    fn ways_that_do_not_agree_leave_nothing_known() {
        let ways = |other| {
            turn(vec![
                (vec![load(A, None, 0)], vec![1, 2]),
                (vec![sets(A, Some(A), None, 4)], vec![3]),
                (vec![sets(A, Some(A), None, other)], vec![3]),
                (vec![], vec![0]),
            ])
        };
        assert_eq!(grows(&ways(4), 0), Some(4));
        assert_eq!(grows(&ways(8), 0), None);
    }

    #[test]
    fn a_meeting_looks_at_every_register_of_both_ways() {
        let state = |regs: &[(u8, i64)]| {
            let mut state = State::default();
            regs.iter().for_each(|&(reg, value)| state.write(Reg(reg), Some(Linear::number(value))));
            state
        };
        let mut one = state(&[(5, 1), (6, 1), (7, 1)]);
        assert!(one.meet(&state(&[(0, 1), (1, 1), (6, 1)])));
        assert_eq!([0, 1, 5, 6, 7].map(|reg| one.read(Reg(reg)).is_some()), [false, false, false, true, false]);
        assert!(!one.clone().meet(&one));
    }

    #[test]
    fn what_an_inner_loop_moves_is_not_known() {
        let blocks = vec![
            (vec![], vec![1]),
            (vec![sets(A, Some(A), None, 4)], vec![1, 2]),
            (vec![load(A, None, 0), load(B, None, 0)], vec![0]),
        ];
        let turn = turn(blocks);
        assert_eq!((grows(&turn, 1), grows(&turn, 2)), (None, Some(0)));
    }

    fn reload(to: Reg, offset: i64) -> Facts {
        let mem = Mem { base: Some(Reg::SP), index: None, scale: 1, disp: offset, size: 8, read: true, write: false };
        let mut facts = Facts { mem: Some(mem), ..Facts::nothing(Class::Move) };
        facts.reads.add(Reg::SP);
        facts.writes.add(to);
        facts
    }

    fn store(from: Reg, offset: i64, size: u16) -> Facts {
        let mem = Mem { base: Some(Reg::SP), index: None, scale: 1, disp: offset, size, read: false, write: true };
        let mut facts = Facts { mem: Some(mem), ..Facts::nothing(Class::Move) };
        facts.reads.add(Reg::SP);
        facts.reads.add(from);
        facts
    }

    #[test]
    fn a_base_reloaded_from_a_slot_that_nothing_writes() {
        let turn = turn(vec![(vec![reload(A, 8), load(A, None, 4), sets(A, Some(A), None, 4)], vec![0])]);
        assert_eq!(grows(&turn, 1), Some(0));
        let parts: Vec<_> = turn.address(1).unwrap().parts().collect();
        assert_eq!(parts, [(Reg(FIRST_SLOT), 1)]);
    }

    #[test]
    fn a_step_through_a_slot() {
        // a = [sp + 8]; load [a]; a += 16; [sp + 8] = a
        let body = vec![reload(A, 8), load(A, None, 0), sets(A, Some(A), None, 16), store(A, 8, 8)];
        assert_eq!(grows(&turn(vec![(body, vec![0])]), 1), Some(16));
    }

    #[test]
    fn a_slot_that_is_written_in_part_is_not_known() {
        for (offset, size) in [(8, 1), (15, 1), (4, 8), (0, 16)] {
            let body = vec![reload(A, 8), load(A, None, 0), store(B, offset, size)];
            assert_eq!(grows(&turn(vec![(body, vec![0])]), 1), None, "{offset} {size}");
        }
        // Next to it.
        let body = vec![reload(A, 8), load(A, None, 0), store(B, 16, 8), store(B, 7, 1)];
        assert_eq!(grows(&turn(vec![(body, vec![0])]), 1), Some(0));
    }

    #[test]
    fn slots_from_an_address_of_the_frame_on_are_not_followed() {
        let mut lea = Facts::nothing(Class::IntAdd);
        lea.writes.add(C);
        lea.frame_address = Some(FrameAddress { base: Reg::SP, offset: Some(32) });
        let of = |offset| turn(vec![(vec![lea.clone(), reload(A, offset), load(A, None, 0)], vec![0])]);
        assert_eq!(grows(&of(24), 2), Some(0));
        assert_eq!(grows(&of(32), 2), None);
        assert_eq!(grows(&of(28), 2), None);
    }

    #[test]
    fn a_stack_pointer_that_moves_names_no_slot() {
        let mut push = Facts::nothing(Class::Move);
        push.writes.add(Reg::SP);
        push.sp_change = -8;
        let body = vec![reload(A, 8), load(A, None, 0), push];
        assert_eq!(grows(&turn(vec![(body, vec![0])]), 1), None);
    }

    #[test]
    fn a_write_that_is_no_sum_and_a_long_sum_are_not_known() {
        let mut other = Facts::nothing(Class::Logic);
        other.writes = RegSet(1);
        assert_eq!(grows(&turn(vec![(vec![other, load(A, None, 0)], vec![0])]), 1), None);
        let add = |from: u8| sets(A, Some(A), Some((Reg(from), 1)), 0);
        let long = turn(vec![(vec![add(1), add(2), add(3), add(5), load(A, None, 0)], vec![0])]);
        assert_eq!(long.address(4), None);
    }
}
