//! What the registers hold during one turn of a loop, as sums of what they held when it began.
//!
//! An address is often made anew in each turn from something that steps, and steps can go through other registers. Put
//! back to the values at the start of the turn, both are plain.

use std::collections::BTreeMap;

use crate::model::{Cfg, Flow, Insn, Loop, Mem, Reg};

/// A sum with more registers says too little to follow it.
const MAX_PARTS: usize = 4;

/// The registers at the start of the turn, each times a number that is not 0, and a constant.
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

/// The registers that no longer hold what they held at the start, sorted. `None`: what they hold is not known.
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

    fn after(&mut self, insn: &Insn) {
        let facts = &insn.facts;
        let set = facts.sets.map(|s| (s.to, self.sum(s.base, s.index, s.scale, s.disp)));
        for reg in (0..64).map(Reg).filter(|&reg| facts.writes.has(reg)) {
            // A call leaves the stack pointer as it was.
            if reg == Reg::SP && (facts.sp_change != 0 || matches!(insn.flow, Flow::Call(_))) {
                let moved = self.sum(Some(Reg::SP), None, 1, facts.sp_change);
                self.write(reg, moved);
            } else {
                self.write(reg, None);
            }
        }
        if let Some((to, value)) = set {
            self.write(to, value);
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
        let mut starts: BTreeMap<usize, State> = BTreeMap::from([(around.header, State::default())]);
        let mut end: Option<State> = None;
        let mut work = vec![around.header];
        // Ends: what a block starts with only goes from known to unknown.
        while let Some(at) = work.pop() {
            let (Some(state), Some(here)) = (starts.get(&at), cfg.blocks.get(at)) else { continue };
            let mut state = state.clone();
            for insn in cfg.insns_of(at) {
                state.after(insn);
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
                state.after(insn);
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
    use crate::model::{Block, Class, Facts, RegSet, Sum};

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
