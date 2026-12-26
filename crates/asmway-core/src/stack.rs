//! Which stack accesses are spills: a value parked in a slot of the own frame, and an argument that the caller put on
//! the stack and that is read from there again.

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

/// The stack memory that begins at one offset from the entry stack pointer. Accesses of several widths that begin there
/// are of one value: a part of a spilled register can be read or written alone.
#[derive(Debug, Default)]
struct Slot {
    /// Of the widest access.
    size: i64,
    /// Accessed in more than one width.
    uneven: bool,
    /// Written by something else than a move from a general register.
    worked_on: bool,
    stores: Vec<usize>,
    /// With the registers that the load writes, if its block leaves the function.
    loads: Vec<(usize, RegSet)>,
    moved_in: bool,
    /// The registers, two for a pair, that the entry block puts here before changing them.
    saved: Option<RegSet>,
}

#[derive(Debug)]
struct Accesses {
    slots: BTreeMap<i64, Slot>,
    /// From here up, other code or an index could reach any slot: where an array or a struct ends is not known, only
    /// where it starts. What the compiler parks itself mostly lies below them.
    open: i64,
    /// The lowest offset that an index is added to.
    indexed: i64,
    /// The offsets whose address is put in a register or in memory.
    given: BTreeSet<i64>,
    /// An index or a given address reaches the arguments, from the return address up: a struct passed by value.
    args_reached: bool,
    /// Some call returns: without one, no other code ever has an address of this frame.
    calls: bool,
    /// Each access without an index, with its offset.
    all: Vec<(usize, i64)>,
}

impl Accesses {
    fn add(&mut self, index: usize, facts: &Facts, state: State, entry: Option<RegSet>, leaves: bool) {
        let Some(mem) = facts.mem else { return };
        let Some(base) = mem.base.filter(|&base| base == Reg::SP || base == Reg::BP) else { return };
        let Some(offset) = state.resolve(FrameAddress { base, offset: Some(mem.disp) }) else { return };
        if mem.index.is_some() {
            let from = offset.unwrap_or(i64::MIN);
            self.open = self.open.min(from);
            self.indexed = self.indexed.min(from);
            self.args_reached |= from >= 0;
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

    fn give(&mut self, from: i64) {
        self.open = self.open.min(from);
        self.given.insert(from);
        self.args_reached |= from >= 0;
    }

    fn give_array(&mut self, from: i64) {
        self.give(from);
        self.indexed = self.indexed.min(from);
    }

    fn add_slot(
        &mut self,
        index: usize,
        facts: &Facts,
        (offset, size): (i64, i64),
        value: RegSet,
        entry: Option<RegSet>,
        leaves: bool,
    ) {
        let Some(mem) = facts.mem else { return };
        let slot = self.slots.entry(offset).or_default();
        slot.uneven |= slot.size != 0 && slot.size != size;
        slot.size = slot.size.max(size);
        slot.worked_on |= mem.write && (facts.class != Class::Move || mem.read || value.0 == 0);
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

    /// Where slots begin that share bytes with a slot that begins elsewhere.
    fn mixed(&self) -> BTreeSet<i64> {
        let mut mixed = BTreeSet::new();
        // The slot so far that ends last.
        let mut last: Option<(i64, i64)> = None;
        for (&offset, slot) in &self.slots {
            let end = offset.saturating_add(slot.size);
            if let Some((other, other_end)) = last
                && offset < other_end
            {
                mixed.insert(other);
                mixed.insert(offset);
            }
            if last.is_none_or(|(_, other_end)| end > other_end) {
                last = Some((offset, end));
            }
        }
        mixed
    }

    /// Where slots begin that share bytes with another one which makes them no plain argument: one of the two is
    /// written, or they begin inside one word of 8 bytes. Each argument has such words of its own, so a read of several
    /// at once, as into a vector register, leaves them arguments.
    fn torn(&self) -> BTreeSet<i64> {
        let mut torn = BTreeSet::new();
        for (&low, head) in &self.slots {
            let end = low.saturating_add(head.size);
            for (&high, tail) in self.slots.range(low..).skip(1).take_while(|&(&high, _)| high < end) {
                if high.wrapping_sub(low) % 8 != 0 || !head.stores.is_empty() || !tail.stores.is_empty() {
                    torn.extend([low, high]);
                }
            }
        }
        torn
    }

    /// Whether a slot above the lowest address that is given or indexed is still the compiler's own. How far an array
    /// reaches is not in the code. In a function without calls, a whole register that is only moved there and read back,
    /// at an address that nobody takes and below every index, is taken for one.
    fn beyond(&self, offset: i64, slot: &Slot) -> bool {
        !self.calls
            && self.open > i64::MIN
            && offset.saturating_add(slot.size) <= self.indexed
            && !self.given.contains(&offset)
            && slot.size == 8
            && !slot.uneven
            && !slot.worked_on
    }

    fn spills(&self) -> Spills {
        let mixed = self.mixed();
        let mut spills = Spills::default();
        if !self.calls {
            // Without a call only the function's own pointers use a given address. They make a variable of the slot
            // there; what else they reach is not in the code. Several widths that begin there are of a larger object,
            // of which one element would be a false count.
            let variable = |offset: &i64| {
                self.given.contains(offset)
                    && !mixed.contains(offset)
                    && self.slots.get(offset).is_some_and(|slot| !slot.uneven)
            };
            spills.shared.extend(self.all.iter().filter(|(_, offset)| variable(offset)).map(|(index, _)| index));
        } else if self.open > i64::MIN {
            // An address that is not known says nothing about which slots are meant.
            spills.shared.extend(self.all.iter().filter(|(_, offset)| *offset >= self.open).map(|(index, _)| index));
        }
        // An address that is not known can be one of an argument.
        let args_own = self.open > i64::MIN && !self.args_reached;
        let torn = self.torn();
        let mut parked = Vec::new();
        for (&offset, slot) in &self.slots {
            let end = offset.saturating_add(slot.size);
            let restore_only =
                slot.saved.is_some_and(|saved| slot.loads.iter().all(|&(_, restored)| within(saved, restored)));
            // WHY: offset 0 is the first argument on AArch64; on x86-64 it is the return address, which is not read.
            // The caller stored the argument, so a load is enough.
            if offset >= 0 {
                if args_own && !slot.loads.is_empty() && !restore_only && !torn.contains(&offset) {
                    spills.stores.extend(&slot.stores);
                    spills.loads.extend(slot.loads.iter().map(|&(index, _)| index));
                }
            } else if end <= 0
                && slot.moved_in
                && !slot.loads.is_empty()
                && !restore_only
                && (end <= self.open || self.beyond(offset, slot))
                && !mixed.contains(&offset)
            {
                parked.push((offset, slot));
            }
        }
        let in_pieces: BTreeSet<i64> = parked
            .windows(2)
            .filter_map(|pair| match *pair {
                [(low, head), (high, tail)] if pieces(low, head, high, tail) => Some([low, high]),
                _ => None,
            })
            .flatten()
            .collect();
        for (_, slot) in parked.iter().filter(|(offset, _)| !in_pieces.contains(offset)) {
            spills.stores.extend(&slot.stores);
            spills.loads.extend(slot.loads.iter().map(|&(index, _)| index));
        }
        // Arguments lie above every address that the own frame gives away, and are no variable of it.
        spills.shared.retain(|index| !spills.loads.contains(index) && !spills.stores.contains(index));
        spills
    }
}

/// Whether two slots hold the pieces of one value that is copied through the stack, such as 6 bytes as 4 and 2: a
/// smaller one right after a larger one, each stored and loaded next to the other.
fn pieces(low: i64, head: &Slot, high: i64, tail: &Slot) -> bool {
    // One instruction between them: the load or store of the other piece's other end.
    let near = |a: usize, b: usize| a.abs_diff(b) <= 2;
    low.saturating_add(head.size) == high
        && tail.size < head.size
        && head.stores.len() == tail.stores.len()
        && head.stores.iter().zip(&tail.stores).all(|(&a, &b)| near(a, b))
        && head.loads.len() == tail.loads.len()
        && head.loads.iter().zip(&tail.loads).all(|(&(a, _), &(b, _))| near(a, b))
}

/// The register that gets an address of the frame plus an index, as of an element of an array there, and where the
/// array begins: the constant in it, as for an access with an index. More of the constant can be added afterwards.
fn indexed_address(facts: &Facts, state: State) -> Option<(Reg, i64)> {
    let address = facts.frame_address.filter(|address| address.offset.is_none())?;
    let sum = facts.sets.filter(|sum| sum.base == Some(address.base) && sum.index.is_some())?;
    // A frame pointer as the index is a second address of the frame, and no index.
    if sum.to == Reg::BP || (sum.index == Some(Reg::BP) && state.frame != Frame::Unset) {
        return None;
    }
    let at = state.resolve(FrameAddress { base: address.base, offset: Some(sum.disp) })??;
    Some((sum.to, at))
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

/// The stack pointer and the frame pointer before each instruction, less the stack pointer at the entry. `None`: not known, or
/// no stack address.
pub(crate) fn frames(cfg: &Cfg) -> Vec<[Option<i64>; 2]> {
    let mut frames = vec![[None; 2]; cfg.insns.len()];
    for (block, state) in cfg.blocks.iter().zip(entry_states(cfg)) {
        let Some(mut state) = state else { continue };
        let own = cfg.insns.get(block.first..block.end).unwrap_or_default();
        for (insn, slot) in own.iter().zip(frames.iter_mut().skip(block.first)) {
            let frame = if let Frame::At(at) = state.frame { Some(at) } else { None };
            *slot = [state.sp, frame];
            state = state.after(&insn.facts);
        }
    }
    frames
}

#[must_use]
pub fn spills(cfg: &Cfg) -> Spills {
    accesses(cfg).spills()
}

/// From here up, other code can write the frame, less the stack pointer at the entry.
pub(crate) fn open(cfg: &Cfg) -> i64 {
    accesses(cfg).open
}

fn accesses(cfg: &Cfg) -> Accesses {
    let mut accesses = Accesses {
        slots: BTreeMap::new(),
        open: i64::MAX,
        indexed: i64::MAX,
        given: BTreeSet::new(),
        args_reached: false,
        calls: false,
        all: Vec::new(),
    };
    for (block, (b, state)) in cfg.blocks.iter().zip(entry_states(cfg)).enumerate() {
        let Some(mut state) = state else { continue };
        let insns = cfg.insns_of(block);
        let leaves = insns.last().is_some_and(|i| matches!(i.flow, Flow::Return | Flow::TailCall(_)));
        let mut written = RegSet::default();
        // Indexed addresses of the frame that nothing has used yet, so that a constant added to them moves the array.
        let mut arrays: Vec<(Reg, i64)> = Vec::new();
        for (index, insn) in (b.first..).zip(insns) {
            accesses.calls |= matches!(insn.flow, Flow::Call(_)) && !b.never_returns;
            arrays.retain_mut(|(reg, from)| {
                if let Some(step) = insn.facts.step().filter(|step| step.reg == *reg) {
                    *from = from.saturating_add(step.by);
                    return true;
                }
                let used = insn.facts.reads.has(*reg) || insn.facts.writes.has(*reg);
                if used {
                    accesses.give_array(*from);
                }
                !used
            });
            if let Some(array) = indexed_address(&insn.facts, state) {
                arrays.push(array);
            } else if let Some(from) = given_away(&insn.facts, state) {
                accesses.give(from);
            }
            accesses.add(index, &insn.facts, state, (block == 0).then_some(written), leaves);
            written = written.union(insn.facts.writes);
            state = state.after(&insn.facts);
        }
        for (_, from) in arrays {
            accesses.give_array(from);
        }
    }
    accesses
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, Insn, Mem, Sum, VecSet};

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
    fn a_store_or_a_load_alone_is_nothing() {
        let got = line(vec![
            sp(-24),
            store(Reg::SP, 0, 8, AX),
            load(Reg::SP, 8, 8, AX),
            // The return address.
            store(Reg::SP, 24, 8, CX),
        ]);
        assert_eq!(got, (vec![], vec![]));
    }

    #[test]
    fn arguments_of_the_caller_are_reloaded() {
        let compare =
            Facts { mem: Some(mem(Reg::SP, 40, 8, true, false)), ..facts(Class::Compare, &[Reg::SP, AX], &[]) };
        let got = found(vec![
            (vec![sp(-24)], vec![1]),
            (vec![load(Reg::SP, 32, 8, AX), compare, store(Reg::SP, 32, 8, CX)], vec![1, 2]),
            (vec![sp(24)], vec![]),
        ]);
        assert_eq!(got, (vec![3], vec![1, 2]));
        // The first argument of AArch64 is where the stack pointer of the entry points.
        assert_eq!(line(vec![load(Reg::SP, 0, 8, AX)]), (vec![], vec![0]));
    }

    #[test]
    fn an_indexed_or_given_struct_on_the_callers_stack_is_nothing() {
        let field = || load(Reg::SP, 32, 8, AX);
        assert_eq!(line(vec![sp(-24), field(), indexed(40)]), (vec![], vec![]));
        assert_eq!(line(vec![sp(-24), field(), address(48, AX)]), (vec![], vec![]));
        let unknown = FrameAddress { base: Reg::SP, offset: None };
        let unknown = Facts { frame_address: Some(unknown), ..facts(Class::IntAdd, &[Reg::SP], &[AX]) };
        assert_eq!(line(vec![sp(-24), field(), unknown]), (vec![], vec![]));
        // Loads that share bytes and begin apart.
        assert_eq!(line(vec![sp(-24), field(), load(Reg::SP, 36, 4, CX)]), (vec![], vec![]));
    }

    #[test]
    fn a_read_of_several_arguments_at_once_leaves_them_arguments() {
        let got = line(vec![sp(-24), load(Reg::SP, 32, 16, AX), load(Reg::SP, 32, 8, CX), load(Reg::SP, 40, 8, BX)]);
        assert_eq!(got, (vec![], vec![1, 2, 3]));
        let written =
            line(vec![sp(-24), load(Reg::SP, 32, 16, AX), store(Reg::SP, 40, 8, CX), load(Reg::SP, 32, 8, BX)]);
        assert_eq!(written, (vec![], vec![]));
    }

    #[test]
    fn an_argument_is_no_variable_of_a_frame_that_gives_an_address() {
        let mut body = cfg(vec![(
            vec![sp(-72), address(8, AX), facts(Class::Control, &[], &[]), load(Reg::SP, 80, 8, CX)],
            vec![],
        )]);
        body.insns[2].flow = Flow::Call(None);
        assert_eq!(spills(&body), Spills { loads: [3].into(), ..Spills::default() });
    }

    #[test]
    fn a_shadow_slot_that_saves_a_register_is_no_spill() {
        let got = found(vec![
            (vec![store(Reg::SP, 8, 8, BX), sp(-24)], vec![1]),
            (vec![load(Reg::SP, 32, 8, BX), sp(24)], vec![]),
        ]);
        assert_eq!(got, (vec![], vec![]));
    }

    #[test]
    fn arithmetic_on_a_parked_register_above_a_given_address() {
        let add = Facts { mem: Some(mem(Reg::SP, 56, 8, true, false)), ..facts(Class::IntAdd, &[Reg::SP, AX], &[AX]) };
        let got = line(vec![sp(-72), address(40, CX), store(Reg::SP, 56, 8, AX), add]);
        assert_eq!(got, (vec![2], vec![3]));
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
    fn an_indexed_address_begins_at_its_constant() {
        const DX: Reg = Reg(2);
        let made = FrameAddress { base: Reg::SP, offset: None };
        let element = Sum { to: DX, base: Some(Reg::SP), index: Some(CX), scale: 4, disp: 0 };
        let lea =
            || Facts { frame_address: Some(made), sets: Some(element), ..facts(Class::IntAdd, &[Reg::SP, CX], &[DX]) };
        let more = Sum { to: DX, base: Some(DX), index: None, scale: 1, disp: 40 };
        let add = || Facts { sets: Some(more), ..facts(Class::IntAdd, &[DX], &[DX]) };
        let slots = |between: Facts| {
            line(vec![
                sp(-72),
                lea(),
                between,
                store(Reg::SP, 32, 8, AX),
                load(Reg::SP, 32, 8, AX),
                store(Reg::SP, 48, 8, AX),
                load(Reg::SP, 48, 8, AX),
            ])
        };
        assert_eq!(slots(add()), (vec![3], vec![4]));
        // Used before anything is added: the array can begin where the stack pointer is.
        assert_eq!(slots(facts(Class::Move, &[DX], &[AX])), (vec![], vec![]));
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
    fn widths_that_begin_at_one_offset_are_one_slot() {
        let got = line(vec![sp(-24), store(Reg::SP, 0, 8, AX), load(Reg::SP, 0, 4, AX), store(Reg::SP, 0, 1, AX)]);
        assert_eq!(got, (vec![1, 3], vec![2]));
    }

    #[test]
    fn above_a_given_address_a_moved_register_is_a_spill_without_calls() {
        let list = || {
            vec![
                sp(-72),
                address(40, AX),
                store(Reg::SP, 40, 8, CX),
                load(Reg::SP, 40, 8, CX),
                store(Reg::SP, 56, 8, CX),
                load(Reg::SP, 56, 8, CX),
                facts(Class::Control, &[], &[]),
                facts(Class::Nothing, &[], &[]),
            ]
        };
        let mut body = cfg(vec![(list(), vec![])]);
        let leaf = spills(&body);
        // The slot at the given address is a variable; the one above it is not known to be.
        assert_eq!(leaf, Spills { stores: [4].into(), loads: [5].into(), shared: [2, 3].into() });
        body.insns[6].flow = Flow::Call(None);
        let calls = spills(&body);
        assert_eq!(calls, Spills { shared: [2, 3, 4, 5].into(), ..Spills::default() });
    }

    #[test]
    fn a_given_address_of_several_widths_is_no_variable_without_calls() {
        let body =
            cfg(vec![(vec![sp(-72), address(0, AX), store(Reg::SP, 0, 32, AX), load(Reg::SP, 0, 4, CX)], vec![])]);
        assert_eq!(spills(&body), Spills::default());
        // Slots that share bytes and begin apart.
        let body =
            cfg(vec![(vec![sp(-72), address(0, AX), store(Reg::SP, 0, 8, AX), load(Reg::SP, 4, 8, CX)], vec![])]);
        assert_eq!(spills(&body), Spills::default());
    }

    #[test]
    fn pieces_of_a_copy_are_nothing() {
        let got = line(vec![
            sp(-24),
            store(Reg::SP, 4, 2, AX),
            store(Reg::SP, 0, 4, CX),
            load(Reg::SP, 4, 2, AX),
            load(Reg::SP, 0, 4, CX),
            store(Reg::SP, 8, 8, AX),
            load(Reg::SP, 8, 8, AX),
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
        // The second pair is above the return address: an argument.
        assert_eq!(got, (vec![2, 4], vec![3, 5]));
    }

    #[test]
    fn rbp_as_a_plain_register_and_wild_values_are_nothing() {
        assert_eq!(line(vec![store(Reg::BP, -8, 8, AX), load(Reg::BP, -8, 8, AX)]), (vec![], vec![]));
        let wild = line(vec![sp(i64::MIN), sp(-8), store(Reg::SP, i64::MAX, 8, AX), indexed(i64::MIN)]);
        assert_eq!(wild, (vec![], vec![]));
        assert_eq!(spills(&Cfg::default()), Spills::default());
    }
}
