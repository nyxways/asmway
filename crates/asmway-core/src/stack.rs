//! Which stack accesses are spills.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{Cfg, Class, Facts, Flow, FrameAddress, Reg, RegSet, Spills};

/// Of x86-64, then of AArch64. The numbers of the two do not meet, and what AArch64 has under the first ones is
/// seldom stored unwritten in the entry block.
const CALLEE_SAVED: RegSet = RegSet(0xf0e8 | 0x7ff8_0000);
/// Bytes below the stack pointer that the System V ABI lets a function use.
const RED_ZONE: i64 = 128;

/// What rbp holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Frame {
    /// No stack address.
    Unset,
    /// The stack pointer of the entry plus this.
    At(i64),
    /// A stack address that differs between paths.
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct State {
    /// The stack pointer less its value at the entry. `None`: not known.
    sp: Option<i64>,
    frame: Frame,
}

impl State {
    fn meet(self, other: Self) -> Self {
        Self {
            sp: self.sp.filter(|_| self.sp == other.sp),
            frame: if self.frame == other.frame { self.frame } else { Frame::Lost },
        }
    }

    /// What a `FrameAddress` is, less the stack pointer at the entry. `None`: no stack address. `Some(None)`: one, but
    /// not known which.
    fn resolve(self, address: FrameAddress) -> Option<Option<i64>> {
        let base = match (address.base, self.frame) {
            (Reg::SP, _) => self.sp,
            (_, Frame::At(at)) => Some(at),
            (_, Frame::Lost) => None,
            (_, Frame::Unset) => return None,
        };
        Some(base.zip(address.offset).and_then(|(base, offset)| base.checked_add(offset)))
    }

    fn after(self, facts: &Facts) -> Self {
        let mut next = self;
        let made = facts.frame_address.and_then(|address| self.resolve(address));
        if facts.writes.has(Reg::BP) {
            next.frame = made.map_or(Frame::Unset, |at| at.map_or(Frame::Lost, Frame::At));
        }
        if facts.sp_change != 0 {
            next.sp = self.sp.and_then(|sp| sp.checked_add(facts.sp_change));
        } else if facts.writes.has(Reg::SP) && facts.class != Class::Control {
            next.sp = made.flatten();
        }
        next
    }
}

/// Whether there are any and all of them are in `all`.
fn within(some: RegSet, all: RegSet) -> bool {
    some.0 & all.0 == some.0 && some.0 != 0
}

fn only(reg: Reg) -> RegSet {
    let mut set = RegSet::default();
    set.add(reg);
    set
}

/// Offset from the entry stack pointer, size.
type Key = (i64, i64);

#[derive(Debug, Default)]
struct Slot {
    stores: Vec<usize>,
    /// With the registers that the load writes, if its block leaves the function.
    loads: Vec<(usize, RegSet)>,
    moved_in: bool,
    /// The registers, two for a pair, that the entry block puts here before changing them.
    saved: Option<RegSet>,
}

#[derive(Debug)]
struct Accesses {
    slots: BTreeMap<Key, Slot>,
    /// From here up, other code or an index could reach any slot: where an array or a struct ends is not known, only
    /// where it starts. What the compiler parks itself mostly lies below them.
    open: i64,
    /// Each access without an index, with its offset.
    all: Vec<(usize, i64)>,
}

impl Accesses {
    fn add(&mut self, index: usize, facts: &Facts, state: State, entry: Option<RegSet>, leaves: bool) {
        if let Some(from) = given_away(facts, state) {
            self.open = self.open.min(from);
        }
        let Some(mem) = facts.mem else { return };
        let Some(base) = mem.base.filter(|&base| base == Reg::SP || base == Reg::BP) else { return };
        let Some(offset) = state.resolve(FrameAddress { base, offset: Some(mem.disp) }) else { return };
        if mem.index.is_some() {
            self.open = self.open.min(offset.unwrap_or(i64::MIN));
            return;
        }
        let Some(offset) = offset else { return };
        self.all.push((index, offset));
        if base == Reg::SP && mem.disp < -RED_ZONE {
            return;
        }
        let addresses = only(Reg::SP).0 | only(base).0;
        let value = RegSet(if mem.write { facts.reads.0 & !addresses } else { facts.writes.0 & !only(Reg::SP).0 });
        // A store or load of a pair is two of one register: what one of them stores, a load of one register can take.
        let pair = facts.class == Class::Move && value.0.count_ones() == 2;
        let size = i64::from(mem.size);
        let size = if pair { size / 2 } else { size };
        self.add_slot(index, facts, (offset, size), value, entry, leaves);
        if pair {
            self.add_slot(index, facts, (offset.saturating_add(size), size), value, entry, leaves);
        }
    }

    fn add_slot(&mut self, index: usize, facts: &Facts, key: Key, value: RegSet, entry: Option<RegSet>, leaves: bool) {
        let Some(mem) = facts.mem else { return };
        let slot = self.slots.entry(key).or_default();
        if mem.write {
            slot.stores.push(index);
            if facts.class == Class::Move && !mem.read {
                slot.moved_in = true;
                if let Some(written) = entry {
                    let saved = within(value, CALLEE_SAVED) && value.0 & written.0 == 0;
                    slot.saved = slot.saved.or(saved.then_some(value));
                }
            }
        }
        if mem.read {
            let restored = if leaves { facts.writes } else { RegSet::default() };
            slot.loads.push((index, restored));
        }
    }

    /// Slots that share bytes with a slot of another offset or size.
    fn mixed(&self) -> BTreeSet<Key> {
        let mut mixed = BTreeSet::new();
        // The slot so far that ends last.
        let mut open: Option<(Key, i64)> = None;
        for &key in self.slots.keys() {
            let (offset, size) = key;
            let end = offset.saturating_add(size);
            if let Some((other, other_end)) = open
                && offset < other_end
            {
                mixed.insert(other);
                mixed.insert(key);
            }
            if open.is_none_or(|(_, other_end)| end > other_end) {
                open = Some((key, end));
            }
        }
        mixed
    }

    fn spills(&self) -> Spills {
        let mixed = self.mixed();
        let mut spills = Spills::default();
        // An address that is not known says nothing about which slots are meant.
        if self.open > i64::MIN {
            spills.shared.extend(self.all.iter().filter(|(_, offset)| *offset >= self.open).map(|(index, _)| index));
        }
        for (key, slot) in &self.slots {
            let &(offset, size) = key;
            let end = offset.saturating_add(size);
            let restore_only =
                slot.saved.is_some_and(|saved| slot.loads.iter().all(|&(_, restored)| within(saved, restored)));
            if end <= 0
                && slot.moved_in
                && !slot.loads.is_empty()
                && !restore_only
                && end <= self.open
                && !mixed.contains(key)
            {
                spills.stores.extend(&slot.stores);
                spills.loads.extend(slot.loads.iter().map(|&(index, _)| index));
            }
        }
        spills
    }
}

/// The lowest stack address that the instruction puts where other code can use it. Making a frame pointer or setting the
/// stack pointer does not count.
fn given_away(facts: &Facts, state: State) -> Option<i64> {
    let kept = facts.writes == only(Reg::BP) || facts.writes.has(Reg::SP);
    if kept {
        return None;
    }
    if let Some(address) = facts.frame_address {
        return state.resolve(address).map(|at| at.unwrap_or(i64::MIN));
    }
    // Arithmetic on a copy of rbp: `add rcx, rbp`.
    let addresses_with_bp = facts.mem.is_some_and(|m| m.base == Some(Reg::BP) || m.index == Some(Reg::BP));
    let copies = facts.writes != RegSet::default() || facts.mem.is_some_and(|m| m.write);
    let given = state.frame != Frame::Unset
        && matches!(facts.class, Class::Move | Class::IntAdd)
        && facts.reads.has(Reg::BP)
        && !addresses_with_bp
        && copies;
    given.then_some(i64::MIN)
}

/// The state at the start of each block. `None`: no path from the entry.
fn entry_states(cfg: &Cfg) -> Vec<Option<State>> {
    let mut states = vec![None; cfg.blocks.len()];
    if let Some(first) = states.first_mut() {
        *first = Some(State { sp: Some(0), frame: Frame::Unset });
    }
    let mut work = vec![0];
    // Ends: a state only goes from known to unknown.
    while let Some(block) = work.pop() {
        let (Some(&Some(mut state)), Some(b)) = (states.get(block), cfg.blocks.get(block)) else { continue };
        for insn in cfg.insns_of(block) {
            state = state.after(&insn.facts);
        }
        for &next in &b.next {
            let Some(known) = states.get_mut(next) else { continue };
            let merged = Some(known.map_or(state, |k| k.meet(state)));
            if *known != merged {
                *known = merged;
                work.push(next);
            }
        }
    }
    states
}

#[must_use]
pub fn spills(cfg: &Cfg) -> Spills {
    let mut accesses = Accesses { slots: BTreeMap::new(), open: i64::MAX, all: Vec::new() };
    for (block, (b, state)) in cfg.blocks.iter().zip(entry_states(cfg)).enumerate() {
        let Some(mut state) = state else { continue };
        let insns = cfg.insns_of(block);
        let leaves = insns.last().is_some_and(|i| matches!(i.flow, Flow::Return | Flow::TailCall(_)));
        let mut written = RegSet::default();
        for (index, insn) in (b.first..).zip(insns) {
            accesses.add(index, &insn.facts, state, (block == 0).then_some(written), leaves);
            written = written.union(insn.facts.writes);
            state = state.after(&insn.facts);
        }
    }
    accesses.spills()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Insn, Mem, VecSet};

    const AX: Reg = Reg(0);
    const CX: Reg = Reg(1);
    const BX: Reg = Reg(3);

    fn regs(list: &[Reg]) -> RegSet {
        list.iter().fold(RegSet::default(), |set, &r| set.union(only(r)))
    }

    fn facts(class: Class, reads: &[Reg], writes: &[Reg]) -> Facts {
        Facts {
            class,
            packed: 0,
            mem: None,
            reads: regs(reads),
            writes: regs(writes),
            sets: None,
            frame_address: None,
            vectors_read: VecSet::default(),
            vectors_written: VecSet::default(),
            sp_change: 0,
            kind: 0,
        }
    }

    fn mem(base: Reg, disp: i64, size: u16, read: bool, write: bool) -> Mem {
        Mem { base: Some(base), index: None, scale: 1, disp, size, read, write }
    }

    fn store(base: Reg, disp: i64, size: u16, from: Reg) -> Facts {
        Facts { mem: Some(mem(base, disp, size, false, true)), ..facts(Class::Move, &[base, from], &[]) }
    }

    fn load(base: Reg, disp: i64, size: u16, to: Reg) -> Facts {
        Facts { mem: Some(mem(base, disp, size, true, false)), ..facts(Class::Move, &[base], &[to]) }
    }

    fn indexed(disp: i64) -> Facts {
        let m = Mem { index: Some(CX), ..mem(Reg::SP, disp, 4, true, false) };
        Facts { mem: Some(m), ..facts(Class::Move, &[Reg::SP, CX], &[AX]) }
    }

    fn sp(by: i64) -> Facts {
        Facts { sp_change: by, ..facts(Class::IntAdd, &[Reg::SP], &[Reg::SP]) }
    }

    fn address(offset: i64, to: Reg) -> Facts {
        let made = FrameAddress { base: Reg::SP, offset: Some(offset) };
        Facts { frame_address: Some(made), ..facts(Class::IntAdd, &[Reg::SP], &[to]) }
    }

    /// Each block: its instructions and the blocks after it. A block with none after it returns.
    fn cfg(blocks: Vec<(Vec<Facts>, Vec<usize>)>) -> Cfg {
        let mut out = Cfg::default();
        for (list, next) in blocks {
            let first = out.insns.len();
            let count = list.len();
            for (i, facts) in list.into_iter().enumerate() {
                let flow = if next.is_empty() && i + 1 == count { Flow::Return } else { Flow::Next };
                let address = out.insns.len() as u64;
                out.insns.push(Insn { address, len: 1, flow, facts });
            }
            let end = out.insns.len();
            out.blocks.push(Block { first, end, next, before: Vec::new(), never_returns: false });
        }
        out
    }

    fn found(blocks: Vec<(Vec<Facts>, Vec<usize>)>) -> (Vec<usize>, Vec<usize>) {
        let s = spills(&cfg(blocks));
        (s.stores.into_iter().collect(), s.loads.into_iter().collect())
    }

    fn line(list: Vec<Facts>) -> (Vec<usize>, Vec<usize>) {
        found(vec![(list, vec![])])
    }

    #[test]
    fn parked_value_reloaded_in_a_loop() {
        let compare =
            Facts { mem: Some(mem(Reg::SP, 8, 8, true, false)), ..facts(Class::Compare, &[Reg::SP, AX], &[]) };
        let shift = Facts { mem: Some(mem(Reg::SP, 8, 8, true, true)), ..facts(Class::Shift, &[Reg::SP], &[]) };
        let got = found(vec![
            (vec![sp(-72), store(Reg::SP, 0, 8, AX), store(Reg::SP, 8, 8, CX), shift], vec![1]),
            (vec![load(Reg::SP, 0, 8, AX), store(Reg::SP, 0, 8, AX), compare], vec![1, 2]),
            (vec![sp(72)], vec![]),
        ]);
        assert_eq!(got, (vec![1, 2, 3, 5], vec![3, 4, 6]));
    }

    #[test]
    fn a_store_or_a_load_alone_and_the_callers_stack_are_nothing() {
        let got = line(vec![
            sp(-24),
            store(Reg::SP, 0, 8, AX),
            load(Reg::SP, 8, 8, AX),
            store(Reg::SP, 32, 8, CX),
            load(Reg::SP, 32, 8, AX),
        ]);
        assert_eq!(got, (vec![], vec![]));
    }

    #[test]
    fn saved_register_is_no_spill_until_it_is_changed() {
        let body = |first: Facts| {
            found(vec![
                (vec![sp(-24), first, store(Reg::SP, 0, 8, BX)], vec![1]),
                (vec![load(Reg::SP, 0, 8, BX), sp(24)], vec![]),
            ])
        };
        assert_eq!(body(facts(Class::Nothing, &[], &[])), (vec![], vec![]));
        assert_eq!(body(facts(Class::Move, &[], &[BX])), (vec![2], vec![3]));
    }

    #[test]
    fn a_given_address_rules_out_what_is_at_or_above_it() {
        let got = line(vec![
            sp(-72),
            store(Reg::SP, 0, 32, AX),
            load(Reg::SP, 0, 32, AX),
            store(Reg::SP, 40, 8, CX),
            load(Reg::SP, 40, 8, CX),
            address(40, AX),
        ]);
        assert_eq!(got, (vec![1], vec![2]));
    }

    #[test]
    fn indexed_access_rules_out_what_is_at_or_above_it() {
        let got = line(vec![
            sp(-72),
            store(Reg::SP, 0, 8, AX),
            load(Reg::SP, 0, 8, AX),
            store(Reg::SP, 16, 4, AX),
            load(Reg::SP, 16, 4, AX),
            indexed(8),
        ]);
        assert_eq!(got, (vec![1], vec![2]));
    }

    #[test]
    fn a_pair_is_two_slots() {
        let pair = |write: bool, a: Reg, b: Reg| {
            let (reads, writes): (&[Reg], &[Reg]) = if write { (&[Reg::SP, a, b], &[]) } else { (&[Reg::SP], &[a, b]) };
            Facts { mem: Some(mem(Reg::SP, 0, 16, !write, write)), ..facts(Class::Move, reads, writes) }
        };
        let got = line(vec![sp(-24), pair(true, AX, CX), load(Reg::SP, 8, 8, AX), load(Reg::SP, 0, 8, CX)]);
        assert_eq!(got, (vec![1], vec![2, 3]));
        // Two registers of the caller.
        let kept = line(vec![sp(-24), pair(true, Reg(19), Reg(20)), pair(false, Reg(19), Reg(20)), sp(24)]);
        assert_eq!(kept, (vec![], vec![]));
    }

    #[test]
    fn overlapping_slots_are_nothing() {
        let got = line(vec![
            sp(-40),
            store(Reg::SP, 0, 16, AX),
            load(Reg::SP, 4, 4, AX),
            load(Reg::SP, 12, 4, AX),
            load(Reg::SP, 0, 16, AX),
            store(Reg::SP, 16, 8, AX),
            load(Reg::SP, 16, 8, AX),
        ]);
        assert_eq!(got, (vec![5], vec![6]));
    }

    #[test]
    fn two_depths_at_one_block_report_nothing_there() {
        let got = found(vec![
            (vec![sp(-16)], vec![1, 2]),
            (vec![sp(-8)], vec![2]),
            (vec![store(Reg::SP, 0, 8, AX), load(Reg::SP, 0, 8, AX)], vec![2, 3]),
            (vec![sp(16)], vec![]),
        ]);
        assert_eq!(got, (vec![], vec![]));
    }

    #[test]
    fn frame_pointer_from_mov_shares_the_slots_of_rsp() {
        let got = line(vec![sp(-8), address(0, Reg::BP), sp(-32), store(Reg::BP, -8, 8, AX), load(Reg::SP, 24, 8, AX)]);
        assert_eq!(got, (vec![3], vec![4]));
    }

    #[test]
    fn frame_pointer_from_lea_shares_the_slots_of_rsp() {
        let got = line(vec![
            sp(-200),
            address(196, Reg::BP),
            store(Reg::BP, -8, 8, AX),
            load(Reg::SP, 188, 8, AX),
            store(Reg::BP, 8, 8, AX),
            load(Reg::BP, 8, 8, AX),
        ]);
        assert_eq!(got, (vec![2], vec![3]));
    }

    #[test]
    fn rbp_as_a_plain_register_and_wild_values_are_nothing() {
        assert_eq!(line(vec![store(Reg::BP, -8, 8, AX), load(Reg::BP, -8, 8, AX)]), (vec![], vec![]));
        let wild = line(vec![sp(i64::MIN), sp(-8), store(Reg::SP, i64::MAX, 8, AX), indexed(i64::MIN)]);
        assert_eq!(wild, (vec![], vec![]));
        assert_eq!(spills(&Cfg::default()), Spills::default());
    }
}
