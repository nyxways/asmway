//! The instructions of a function, found by following its control flow.

use std::collections::{BTreeMap, BTreeSet};

use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::{InstDecoder, Instruction, Opcode, Operand, ShiftStyle, SizeCode};

use super::facts::facts;
use crate::model::{Class, Facts, Flow, Function, Image, Insn, Reg, RegSet};
use crate::names::check_kind;

const MAX_TABLE_ENTRIES: u64 = 4096;
/// How many instructions before an indirect jump or call are searched for what made its register.
const LOOKBACK: usize = 32;
/// How many edges are followed, over all paths, to find the address that a register holds.
const MAX_STEPS: u32 = 1 << 16;
/// How often a function is decoded again, with less of the tables that did not hold, before all tables are given up.
const MAX_ROUNDS: u32 = 8;

/// The instructions that can be reached, sorted by address. See `isa::decode`.
#[must_use]
pub fn decode(image: &Image, function: &Function) -> Vec<Insn> {
    let code = code_of(image, function);
    // How many entries to read at most of the table of a jump, by the address of the jump.
    let mut limits = BTreeMap::new();
    let mut round = 0;
    loop {
        let mut walk = Walk {
            image,
            code,
            start: function.address,
            decoded: vec![None; code.len().div_ceil(4)],
            insns: Vec::new(),
            work: vec![0],
            indirect: Vec::new(),
            jumps: BTreeMap::new(),
            tables: BTreeSet::new(),
            limits: &limits,
        };
        walk.follow(round < MAX_ROUNDS);
        // A table is found when not all code is known yet. What it leads to can add a way to its jump.
        let wrong = walk.unconfirmed();
        if wrong.is_empty() {
            return walk.finish();
        }
        limits.extend(wrong);
        round += 1;
    }
}

/// The bytes of the function, as far as its segment has them.
fn code_of<'a>(image: &'a Image, function: &Function) -> &'a [u8] {
    let after = image.segments.partition_point(|s| s.address <= function.address);
    let Some(segment) = after.checked_sub(1).and_then(|at| image.segments.get(at)) else { return &[] };
    let rest = function
        .address
        .checked_sub(segment.address)
        .and_then(|offset| usize::try_from(offset).ok())
        .and_then(|offset| segment.bytes.get(offset..))
        .unwrap_or_default();
    let size = usize::try_from(function.size).unwrap_or(usize::MAX);
    rest.get(..size).unwrap_or(rest)
}

struct Walk<'a> {
    image: &'a Image,
    code: &'a [u8],
    start: u64,
    /// For each word of the code, the index into `insns` once it is decoded.
    decoded: Vec<Option<usize>>,
    /// In the order they were decoded.
    insns: Vec<Insn>,
    /// Words to decode from.
    work: Vec<usize>,
    /// Indexes into `insns` of jumps that may go through a table.
    indirect: Vec<usize>,
    /// For each word that is jumped to, the words that jump to it.
    jumps: BTreeMap<usize, Vec<usize>>,
    /// Where the tables start that were found so far.
    tables: BTreeSet<u64>,
    limits: &'a BTreeMap<u64, usize>,
}

/// An instruction that runs into a later one.
struct Earlier {
    instruction: Instruction,
    address: u64,
    writes: RegSet,
    /// Control leaves it by its jump, not by going on to the next word.
    jumped: bool,
    /// All control to the instruction that it was found from comes from this one.
    alone: bool,
}

/// How an instruction makes an address.
enum Source {
    Made(u64),
    /// The sum of what a register holds and a constant.
    Sum(Reg, u64),
}

struct Table {
    address: u64,
    /// Bytes of one entry.
    width: u8,
    signed: bool,
    /// The address the entries are relative to, and how far they are shifted before they are added to it. `None`: an
    /// entry is the target.
    relative: Option<(u64, u8)>,
    bound: Option<u64>,
}

impl Walk<'_> {
    fn slot_of(&self, address: u64) -> Option<usize> {
        let offset = address.checked_sub(self.start)?;
        let slot = usize::try_from(offset / 4).ok()?;
        (offset % 4 == 0 && slot < self.decoded.len()).then_some(slot)
    }

    fn address_of(&self, slot: usize) -> u64 {
        self.start.wrapping_add((slot as u64).wrapping_mul(4))
    }

    /// `None`: the word is no instruction, or is cut off.
    fn word(&self, slot: usize) -> Option<Instruction> {
        let bytes = self.code.get(slot.checked_mul(4)?..)?;
        InstDecoder::default().decode(&mut U8Reader::new(bytes)).ok()
    }

    fn follow(&mut self, tables: bool) {
        loop {
            while let Some(slot) = self.work.pop() {
                self.run(slot);
            }
            // Only now, so that the instructions before the jump are decoded, whatever order they were reached in.
            let Some(index) = self.indirect.pop() else { break };
            if tables {
                self.resolve(index);
            }
        }
    }

    /// Decodes from `slot` for as long as control goes straight on.
    fn run(&mut self, mut slot: usize) {
        while self.decoded.get(slot) == Some(&None) {
            let address = self.address_of(slot);
            let left = self.code.len().saturating_sub(slot.saturating_mul(4));
            let instruction = self.word(slot);
            let (flow, facts) = match &instruction {
                Some(instruction) => (self.flow(instruction, slot), facts(instruction, address)),
                None => (Flow::Stop, Facts::nothing(Class::Other)),
            };
            let index = self.insns.len();
            if let Some(entry) = self.decoded.get_mut(slot) {
                *entry = Some(index);
            }
            if flow == Flow::TailCall(None) && instruction.is_some_and(|i| is_indirect_jump(i.opcode)) {
                self.indirect.push(index);
            }
            let next = slot.saturating_add(1);
            let then = match flow {
                Flow::Jump(target) => {
                    let to = self.slot_of(target);
                    self.jumps_to(to, slot);
                    to
                }
                Flow::Branch(target) => {
                    let to = self.slot_of(target);
                    self.jumps_to(to, slot);
                    self.work.extend(to);
                    Some(next)
                }
                Flow::Next | Flow::Call(_) | Flow::TailBranch(_) => Some(next),
                Flow::Switch(_) | Flow::TailCall(_) | Flow::LastCall(_) | Flow::Return | Flow::Stop => None,
            };
            self.insns.push(Insn { address, len: u8::try_from(left.min(4)).unwrap_or(4), flow, facts });
            let Some(then) = then else { return };
            slot = then;
        }
    }

    fn jumps_to(&mut self, to: Option<usize>, from: usize) {
        if let Some(to) = to {
            self.jumps.entry(to).or_default().push(from);
        }
    }

    fn flow(&self, instruction: &Instruction, slot: usize) -> Flow {
        let address = self.address_of(slot);
        let [first, second, third, _] = instruction.operands;
        let jump = |operand| match target_of(operand, address) {
            Some(target) if self.slot_of(target).is_some() => Flow::Jump(target),
            target => Flow::TailCall(target),
        };
        let branch = |operand| match target_of(operand, address) {
            Some(target) if self.slot_of(target).is_some() => Flow::Branch(target),
            Some(target) => Flow::TailBranch(target),
            None => Flow::Next,
        };
        match instruction.opcode {
            Opcode::B => jump(first),
            // `al` and `nv` are always taken.
            Opcode::Bcc(condition) | Opcode::BCcc(condition) if condition >= 14 => jump(first),
            Opcode::Bcc(_) | Opcode::BCcc(_) => branch(first),
            Opcode::CBZ | Opcode::CBNZ => branch(second),
            Opcode::TBZ | Opcode::TBNZ => branch(third),
            Opcode::BL => self.call(target_of(first, address), slot),
            Opcode::BLR | Opcode::BLRAA | Opcode::BLRAAZ | Opcode::BLRAB | Opcode::BLRABZ => {
                self.call(self.pointer(first, slot), slot)
            }
            opcode if is_indirect_jump(opcode) => Flow::TailCall(self.pointer(first, slot)),
            Opcode::RET | Opcode::RETAA | Opcode::RETAB | Opcode::ERET => Flow::Return,
            Opcode::BRK | Opcode::UDF | Opcode::HLT => Flow::Stop,
            _ => Flow::Next,
        }
    }

    fn call(&self, target: Option<u64>, slot: usize) -> Flow {
        let named = target.and_then(|address| self.image.name_at(address)).is_some_and(|n| check_kind(n).is_some());
        let next = slot.saturating_add(1);
        // A compiler puts a trap, or nothing, after a call that it knows does not return.
        let trap = self.word(next).is_some_and(|i| matches!(i.opcode, Opcode::BRK | Opcode::UDF));
        if named || next >= self.decoded.len() || trap { Flow::LastCall(target) } else { Flow::Call(target) }
    }

    /// The named address that a jump or call through a register goes to: a slot that the register was loaded from,
    /// such as an import, or else the address that was put into it.
    fn pointer(&self, operand: Operand, slot: usize) -> Option<u64> {
        let register = gpr(operand)?;
        let before = self.before(slot);
        let (writer, rest) = writer_of(&before, register)?;
        let address = if writer.instruction.opcode == Opcode::LDR {
            match writer.instruction.operands {
                [Operand::Register(SizeCode::X, _), Operand::RegPreIndex(base, offset, false), ..] => {
                    value_of(rest, numbered_or_sp(base))?.wrapping_add_signed(i64::from(offset))
                }
                [Operand::Register(SizeCode::X, _), Operand::PCOffset(offset), ..] => {
                    writer.address.wrapping_add_signed(offset)
                }
                _ => return None,
            }
        } else {
            value_of(&before, register)?
        };
        self.image.name_at(address).map(|_| address)
    }

    fn resolve(&mut self, index: usize) {
        let Some(slot) = self.insns.get(index).and_then(|insn| self.slot_of(insn.address)) else { return };
        let Some(table) = self.table_at(slot) else { return };
        self.tables.insert(table.address);
        let (targets, _) = self.targets(&table, slot);
        if targets.is_empty() {
            return;
        }
        let slots: Vec<usize> = targets.iter().rev().filter_map(|&target| self.slot_of(target)).collect();
        for &to in &slots {
            self.jumps_to(Some(to), slot);
        }
        self.work.extend(slots);
        if let Some(insn) = self.insns.get_mut(index) {
            insn.flow = Flow::Switch(targets);
        }
    }

    fn table_at(&self, slot: usize) -> Option<Table> {
        let [first, ..] = self.word(slot)?.operands;
        self.table_of(gpr(first)?, slot)
    }

    /// Where the jump at `slot` can go through its table, and how many entries of the table that is.
    fn targets(&self, table: &Table, slot: usize) -> (Vec<u64>, usize) {
        let landing = |index: u64| self.entry(table, index).filter(|&target| self.slot_of(target).is_some());
        let mut targets: Vec<u64> = match table.bound {
            Some(count) => (0..count).map(landing).collect::<Option<_>>().unwrap_or_default(),
            // Narrow entries nearly all look like places in the function.
            None if table.width < 4 => Vec::new(),
            // Without a test of the index, as when a `match` names every value, the table ends where an entry leads out
            // of the function, or where the next table starts.
            None => {
                let end = self.tables.range(table.address.saturating_add(1)..).next();
                let room = end.map_or(u64::MAX, |end| end.wrapping_sub(table.address)) / u64::from(table.width);
                (0..room.min(MAX_TABLE_ENTRIES)).map_while(landing).collect()
            }
        };
        let jump = self.start.wrapping_add(slot as u64 * 4);
        match self.limits.get(&jump) {
            Some(_) if table.bound.is_some() => targets.clear(),
            Some(&limit) => targets.truncate(limit),
            None => {}
        }
        let count = targets.len();
        targets.sort_unstable();
        targets.dedup();
        (targets, count)
    }

    /// The jumps whose table is not the same when it is searched again in all that is decoded now, with the entries
    /// that hold.
    fn unconfirmed(&self) -> Vec<(u64, usize)> {
        let again = |insn: &Insn| {
            let Flow::Switch(was) = &insn.flow else { return None };
            let slot = self.slot_of(insn.address)?;
            let Some(table) = self.table_at(slot) else { return Some((insn.address, 0)) };
            let (now, count) = self.targets(&table, slot);
            (now != *was).then_some((insn.address, count))
        };
        self.insns.iter().filter_map(again).collect()
    }

    fn entry(&self, table: &Table, index: u64) -> Option<u64> {
        let width = usize::from(table.width);
        let address = table.address.wrapping_add(index.wrapping_mul(u64::from(table.width)));
        let mut raw = [0; 8];
        raw.get_mut(..width)?.copy_from_slice(self.image.read(address, width)?);
        let mut value = u64::from_le_bytes(raw);
        if table.signed {
            let spare = 64u32.saturating_sub(u32::from(table.width) * 8);
            value = (((value << spare) as i64) >> spare) as u64;
        }
        Some(match table.relative {
            Some((base, shift)) => base.wrapping_add(value.wrapping_shl(u32::from(shift))),
            None => value,
        })
    }

    fn insn(&self, slot: usize) -> Option<&Insn> {
        self.decoded.get(slot).copied().flatten().and_then(|at| self.insns.get(at))
    }

    /// The word before `slot`, when control goes on from it.
    fn above(&self, slot: usize) -> Option<usize> {
        let previous = slot.checked_sub(1)?;
        let flow = &self.insn(previous)?.flow;
        matches!(flow, Flow::Next | Flow::Branch(_) | Flow::TailBranch(_) | Flow::Call(_)).then_some(previous)
    }

    /// The instructions that run into the one at `slot`, the nearest first: those above it, and, where nothing comes
    /// from above, the only jump that leads there.
    fn before(&self, slot: usize) -> Vec<Earlier> {
        let mut found = Vec::new();
        let mut at = slot;
        while found.len() < LOOKBACK {
            let jumps = self.jumps.get(&at).map(Vec::as_slice);
            let (previous, jumped) = match (self.above(at), jumps) {
                (Some(previous), _) => (previous, false),
                (None, Some(&[previous])) => (previous, true),
                _ => break,
            };
            let Some(insn) = self.insn(previous) else { break };
            let Some(instruction) = self.word(previous) else { break };
            // The function's entry is a way of its own.
            let alone = at != 0 && (jumped || jumps.is_none());
            found.push(Earlier { instruction, address: insn.address, writes: insn.facts.writes, jumped, alone });
            at = previous;
        }
        found
    }

    /// The address that `register` holds before `slot`, when every known path there made the same one. A compiler can
    /// make the address of a table before the loop that the jump is in.
    fn address_at(&self, slot: usize, register: Reg) -> Option<u64> {
        let mut states = vec![(slot, register, 0u64)];
        let mut seen = BTreeSet::new();
        let mut found = None;
        let mut steps = MAX_STEPS;
        while let Some((at, register, added)) = states.pop() {
            if !seen.insert((at, register.0, added)) {
                continue;
            }
            // The function can be entered with anything in the register.
            if at == 0 {
                return None;
            }
            for previous in self.above(at).into_iter().chain(self.jumps.get(&at).into_iter().flatten().copied()) {
                steps = steps.checked_sub(1)?;
                let insn = self.insn(previous)?;
                if !insn.facts.writes.has(register) {
                    states.push((previous, register, added));
                    continue;
                }
                match source(&self.word(previous)?, insn.address)? {
                    Source::Made(address) => {
                        let address = address.wrapping_add(added);
                        if found.replace(address).is_some_and(|other| other != address) {
                            return None;
                        }
                    }
                    Source::Sum(from, more) => states.push((previous, from, added.wrapping_add(more))),
                }
            }
        }
        found
    }

    /// The table that the jump at `slot` goes through: its register is loaded from it, or is the sum of an entry and
    /// the address that the entries are relative to.
    fn table_of(&self, register: Reg, slot: usize) -> Option<Table> {
        let before = self.before(slot);
        let (writer, rest) = writer_of(&before, register)?;
        match writer.instruction.opcode {
            Opcode::LDR => self.loaded(writer, 8, false, None),
            Opcode::ADD => {
                let [_, first, second, _] = writer.instruction.operands;
                let extension = match second {
                    Operand::RegShift(style, ..) => Some(style),
                    _ => None,
                };
                let first = gpr(first)?;
                let (second, shift) = shifted(second)?;
                let swapped = (shift == 0).then_some((first, second));
                [Some((second, first)), swapped].into_iter().flatten().find_map(|(entry, base)| {
                    let (load, _) = writer_of(rest, entry)?;
                    let (width, signed) = match load.instruction.opcode {
                        Opcode::LDRB => (1, false),
                        Opcode::LDRSB => (1, true),
                        Opcode::LDRH => (2, false),
                        Opcode::LDRSH => (2, true),
                        Opcode::LDR if matches!(load.instruction.operands, [Operand::Register(SizeCode::W, _), ..]) => {
                            (4, false)
                        }
                        Opcode::LDRSW => (4, true),
                        _ => return None,
                    };
                    // GCC loads an entry without its sign and extends it in the addition.
                    let signed = signed
                        || matches!(
                            (extension, width),
                            (Some(ShiftStyle::SXTB), 1) | (Some(ShiftStyle::SXTH), 2) | (Some(ShiftStyle::SXTW), 4)
                        );
                    let relative = self.address_at(self.slot_of(writer.address)?, base)?;
                    self.loaded(load, width, signed, Some((relative, shift)))
                })
            }
            _ => None,
        }
    }

    /// The table that `load` reads an entry of, at `[table, index]` scaled by the width of an entry.
    fn loaded(&self, load: &Earlier, width: u8, signed: bool, relative: Option<(u64, u8)>) -> Option<Table> {
        let [_, Operand::RegRegOffset(base, index, _, _, amount), ..] = load.instruction.operands else { return None };
        if 1u8.checked_shl(u32::from(amount)) != Some(width) {
            return None;
        }
        let slot = self.slot_of(load.address)?;
        let address = self.address_at(slot, numbered_or_sp(base))?;
        let bound = numbered(index).and_then(|index| bound_of(&self.before(slot), index));
        Some(Table { address, width, signed, relative, bound })
    }

    /// Makes control that would go on past the decoded instructions stop.
    fn finish(mut self) -> Vec<Insn> {
        for index in 0..self.insns.len() {
            let Some(insn) = self.insns.get(index) else { break };
            let goes_on = matches!(insn.flow, Flow::Next | Flow::Branch(_) | Flow::TailBranch(_));
            let next = insn.address.wrapping_add(u64::from(insn.len));
            if goes_on
                && self.slot_of(next).is_none()
                && let Some(insn) = self.insns.get_mut(index)
            {
                insn.flow = Flow::Stop;
            }
        }
        self.insns.sort_by_key(|insn| insn.address);
        self.insns
    }
}

fn is_indirect_jump(opcode: Opcode) -> bool {
    matches!(opcode, Opcode::BR | Opcode::BRAA | Opcode::BRAAZ | Opcode::BRAB | Opcode::BRABZ)
}

fn target_of(operand: Operand, address: u64) -> Option<u64> {
    match operand {
        Operand::PCOffset(offset) => Some(address.wrapping_add_signed(offset)),
        _ => None,
    }
}

/// The number of the model for x0 to x30. See the module above.
fn numbered(number: u16) -> Option<Reg> {
    match number {
        4 => Some(Reg(31)),
        5 => Some(Reg(29)),
        29 => Some(Reg::BP),
        0..=30 => u8::try_from(number).ok().map(Reg),
        _ => None,
    }
}

/// For operands in which 31 is the stack pointer.
fn numbered_or_sp(number: u16) -> Reg {
    numbered(number).unwrap_or(Reg::SP)
}

fn gpr(operand: Operand) -> Option<Reg> {
    match operand {
        Operand::Register(_, number) => numbered(number),
        Operand::RegisterOrSP(_, number) => Some(numbered_or_sp(number)),
        _ => None,
    }
}

/// A register operand of an addition or a move, and how far it is shifted to the left.
fn shifted(operand: Operand) -> Option<(Reg, u8)> {
    match operand {
        Operand::RegShift(ShiftStyle::LSR | ShiftStyle::ASR | ShiftStyle::ROR, ..) => None,
        Operand::RegShift(_, amount, _, number) => Some((numbered(number)?, amount)),
        _ => gpr(operand).map(|register| (register, 0)),
    }
}

fn immediate(operand: Operand) -> Option<u64> {
    match operand {
        Operand::Immediate(value) => Some(u64::from(value)),
        Operand::ImmShift(value, shift) => u64::from(value).checked_shl(u32::from(shift)),
        _ => None,
    }
}

/// The nearest instruction that writes `register`, and what runs into it.
fn writer_of(before: &[Earlier], register: Reg) -> Option<(&Earlier, &[Earlier])> {
    let at = before.iter().position(|earlier| earlier.writes.has(register))?;
    before.get(at..)?.split_first()
}

/// What `instruction` puts into the register that it writes, when that is part of making an address.
fn source(instruction: &Instruction, address: u64) -> Option<Source> {
    let [_, second, third, _] = instruction.operands;
    match instruction.opcode {
        Opcode::ADR => target_of(second, address).map(Source::Made),
        Opcode::ADRP => target_of(second, address & !0xFFF).map(Source::Made),
        Opcode::ADD => Some(Source::Sum(gpr(second)?, immediate(third)?)),
        Opcode::ORR if matches!(second, Operand::Register(_, 31)) => {
            shifted(third).filter(|&(_, amount)| amount == 0).map(|(from, _)| Source::Sum(from, 0))
        }
        _ => None,
    }
}

/// The address in `register`, when `adr` or `adrp`, with additions and moves after it, made it.
fn value_of(mut before: &[Earlier], mut register: Reg) -> Option<u64> {
    let mut added = 0u64;
    loop {
        let (writer, rest) = writer_of(before, register)?;
        match source(&writer.instruction, writer.address)? {
            Source::Made(address) => return Some(address.wrapping_add(added)),
            Source::Sum(from, more) => {
                added = added.wrapping_add(more);
                register = from;
            }
        }
        before = rest;
    }
}

/// The number of entries, from a compare of the index with a constant and the branch after it that leads here only when
/// the index is in range, or else from a mask of the index.
fn bound_of(before: &[Earlier], index: Reg) -> Option<u64> {
    let mut register = index;
    // What to add to the constant of the compare, when the branch after it has been seen.
    let mut guard = None;
    let mut mask = None;
    for earlier in before {
        // Where two ways meet, a compare or a mask above holds for one of them only.
        if !earlier.alone {
            break;
        }
        let [first, second, third, _] = earlier.instruction.operands;
        let writes = earlier.writes.has(register);
        match earlier.instruction.opcode {
            // `hi` and `hs` are passed by, `ls` and `lo` are taken.
            Opcode::Bcc(condition) => {
                guard = match (condition, earlier.jumped) {
                    (8, false) | (9, true) => Some(1),
                    (2, false) | (3, true) => Some(0),
                    _ => None,
                };
            }
            Opcode::CBZ | Opcode::CBNZ | Opcode::TBZ | Opcode::TBNZ => guard = None,
            Opcode::SUBS if matches!(first, Operand::Register(_, 31)) => {
                if gpr(second) == Some(register)
                    && let Some(extra) = guard
                    && let Some(limit) = immediate(third)
                    && limit < MAX_TABLE_ENTRIES
                {
                    return Some(limit + extra);
                }
                guard = None;
            }
            // A move or an extension of the index.
            Opcode::ORR if writes && matches!(second, Operand::Register(_, 31)) => match shifted(third) {
                Some((from, _)) => register = from,
                None => break,
            },
            Opcode::AND if writes => {
                let bits = match third {
                    Operand::Immediate(value) => u64::from(value),
                    Operand::Imm64(value) => value,
                    _ => break,
                };
                if bits < MAX_TABLE_ENTRIES && bits & (bits + 1) == 0 {
                    mask = mask.or(Some(bits + 1));
                }
                match gpr(second) {
                    Some(from) => register = from,
                    None => break,
                }
            }
            Opcode::UBFM | Opcode::SBFM if writes && matches!(third, Operand::Immediate(0)) => match gpr(second) {
                Some(from) => register = from,
                None => break,
            },
            _ if writes => break,
            Opcode::SUBS | Opcode::ADDS | Opcode::ANDS | Opcode::CCMP | Opcode::CCMN | Opcode::FCMP => guard = None,
            _ => {}
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Arch, Segment};

    const RET: u32 = 0xD65F_03C0;
    const NOP: u32 = 0xD503_201F;
    const BRK: u32 = 0xD420_0020;
    const BLR_X8: u32 = 0xD63F_0100;
    const BR_X8: u32 = 0xD61F_0100;

    /// The distance in words, in a field of `bits` bits.
    fn words(bytes: i32, bits: u32) -> u32 {
        ((bytes / 4) as u32) & ((1 << bits) - 1)
    }

    fn b(bytes: i32) -> u32 {
        0x1400_0000 | words(bytes, 26)
    }

    fn bl(bytes: i32) -> u32 {
        0x9400_0000 | words(bytes, 26)
    }

    fn b_cond(condition: u32, bytes: i32) -> u32 {
        0x5400_0000 | (words(bytes, 19) << 5) | condition
    }

    fn cbz(bytes: i32) -> u32 {
        0x3400_0000 | (words(bytes, 19) << 5)
    }

    fn tbnz(bytes: i32) -> u32 {
        0x3700_0000 | (words(bytes, 14) << 5)
    }

    fn segment(address: u64, bytes: Vec<u8>) -> Segment {
        Segment { address, bytes, executable: true, writable: false }
    }

    fn bytes(code: &[u32]) -> Vec<u8> {
        code.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn flows_in(segments: Vec<Segment>, size: u64, names: &[(u64, &str)]) -> Vec<(u64, Flow)> {
        let names = names.iter().map(|&(address, name)| (address, name.to_owned())).collect();
        let image = Image { arch: Arch::Aarch64, segments, names, ..Image::default() };
        let function = Function { address: 0x1000, size, name: None };
        decode(&image, &function).into_iter().map(|insn| (insn.address, insn.flow)).collect()
    }

    fn of(code: &[u32]) -> Vec<(u64, Flow)> {
        flows_in(vec![segment(0x1000, bytes(code))], 4 * code.len() as u64, &[])
    }

    #[test]
    fn branches_inside_and_out_of_the_function() {
        assert_eq!(
            of(&[cbz(8), tbnz(0x100), b_cond(0, -8), b(0x100)]),
            [
                (0x1000, Flow::Branch(0x1008)),
                (0x1004, Flow::TailBranch(0x1104)),
                (0x1008, Flow::Branch(0x1000)),
                (0x100C, Flow::TailCall(Some(0x110C))),
            ]
        );
        // What nothing reaches is left out.
        assert_eq!(of(&[b(8), NOP, RET]), [(0x1000, Flow::Jump(0x1008)), (0x1008, Flow::Return)]);
        // b.al is always taken.
        assert_eq!(of(&[b_cond(14, 8), NOP, RET]), [(0x1000, Flow::Jump(0x1008)), (0x1008, Flow::Return)]);
    }

    #[test]
    fn calls_and_traps() {
        assert_eq!(
            of(&[bl(0x100), BLR_X8, bl(0x100), BRK]),
            [(0x1000, Flow::Call(Some(0x1100))), (0x1004, Flow::Call(None)), (0x1008, Flow::LastCall(Some(0x1108)))]
        );
        // The last instruction of the range.
        assert_eq!(of(&[BLR_X8]), [(0x1000, Flow::LastCall(None))]);
        // A function that is known never to return.
        let code = bytes(&[bl(0x100), RET]);
        let found = flows_in(vec![segment(0x1000, code)], 8, &[(0x1100, "abort")]);
        assert_eq!(found, [(0x1000, Flow::LastCall(Some(0x1100)))]);
    }

    #[test]
    fn a_call_through_a_named_slot() {
        // adrp x8, 0x2000; ldr x8, [x8, #8]; blr x8; br x8 after the call has lost the slot
        let code = bytes(&[0xB000_0008, 0xF940_0508, BLR_X8, BR_X8]);
        let found = flows_in(vec![segment(0x1000, code)], 16, &[(0x2008, "puts")]);
        assert_eq!(found.get(2), Some(&(0x1008, Flow::Call(Some(0x2008)))));
        assert_eq!(found.get(3), Some(&(0x100C, Flow::TailCall(None))));
    }

    #[test]
    fn damaged_and_missing_code() {
        // udf, and runs off the end.
        assert_eq!(of(&[0]), [(0x1000, Flow::Stop)]);
        assert_eq!(of(&[NOP]), [(0x1000, Flow::Stop)]);
        assert_eq!(of(&[cbz(0)]), [(0x1000, Flow::Stop)]);
        assert!(of(&[]).is_empty());
        // Cut off.
        assert_eq!(flows_in(vec![segment(0x1000, vec![0x1F, 0x20])], 2, &[]), [(0x1000, Flow::Stop)]);
        assert!(flows_in(vec![segment(0x2000, bytes(&[RET]))], 4, &[]).is_empty());
        assert_eq!(flows_in(vec![segment(0x1000, bytes(&[RET]))], u64::MAX, &[]), [(0x1000, Flow::Return)]);
    }

    /// cmp w8, #2; b.hi 0x1028; adrp x9, 0x2000; add x9, x9, #0x10; adr x10, 0x1020; ldrb w11, [x9, x8];
    /// add x10, x10, x11, lsl #2; br x10; three returns
    const SWITCH: [u32; 11] = [
        0x7100_091F,
        0x5400_0128,
        0xB000_0009,
        0x9100_4129,
        0x1000_008A,
        0x3868_692B,
        0x8B0B_094A,
        0xD61F_0140,
        RET,
        RET,
        RET,
    ];

    #[test]
    fn a_table_of_bytes_is_bounded_by_the_compare() {
        // The fourth entry is past the bound.
        let table = vec![1, 0, 0, 2];
        let found = flows_in(vec![segment(0x1000, bytes(&SWITCH)), segment(0x2010, table)], 44, &[]);
        assert_eq!(found.len(), 11);
        assert_eq!(found.get(1), Some(&(0x1004, Flow::Branch(0x1028))));
        assert_eq!(found.get(7), Some(&(0x101C, Flow::Switch(vec![0x1020, 0x1024]))));
    }

    #[test]
    fn a_table_that_cannot_be_read() {
        // No table in memory.
        let found = flows_in(vec![segment(0x1000, bytes(&SWITCH))], 44, &[]);
        assert_eq!(found.get(7), Some(&(0x101C, Flow::TailCall(None))));
        // A narrow table without its compare.
        let mut code = SWITCH;
        code[0] = NOP;
        let found = flows_in(vec![segment(0x1000, bytes(&code)), segment(0x2010, vec![0; 4])], 44, &[]);
        assert_eq!(found.get(7), Some(&(0x101C, Flow::TailCall(None))));
        assert_eq!(of(&[BR_X8]), [(0x1000, Flow::TailCall(None))]);
    }
    #[test]
    fn a_table_as_gcc_writes_it() {
        // ldrb w11, [x9, w8, uxtw]; adr x10, 0x1024; add x10, x10, w11, sxtb #2
        let mut code = SWITCH;
        code[4] = 0x3868_492B;
        code[5] = 0x1000_008A;
        code[6] = 0x8B2B_894A;
        let table = vec![0xFF, 0, 1];
        let found = flows_in(vec![segment(0x1000, bytes(&code)), segment(0x2010, table)], 44, &[]);
        assert_eq!(found.get(7), Some(&(0x101C, Flow::Switch(vec![0x1020, 0x1024, 0x1028]))));
        // ldr w11, [x9, w8, uxtw #2]; add x10, x10, w11, sxtw #2
        code[4] = 0xB868_592B;
        code[6] = 0x8B2B_C94A;
        let table = bytes(&[u32::MAX, 0, 1]);
        let found = flows_in(vec![segment(0x1000, bytes(&code)), segment(0x2010, table)], 44, &[]);
        assert_eq!(found.get(7), Some(&(0x101C, Flow::Switch(vec![0x1020, 0x1024, 0x1028]))));
    }

    #[test]
    fn a_table_behind_a_taken_branch() {
        // cmp w8, #2; b.ls 0x100c; ret; the table block; three returns
        let mut code = vec![0x7100_091F, 0x5400_0049, RET, 0xB000_0009, 0x9100_4129, 0x1000_008A];
        code.extend([0x3868_692B, 0x8B0B_094A, BR_X8 | 0x40, RET, RET, RET]);
        let found = flows_in(vec![segment(0x1000, bytes(&code)), segment(0x2010, vec![0, 1, 2, 0])], 48, &[]);
        assert_eq!(
            found.iter().find(|(at, _)| *at == 0x1020),
            Some(&(0x1020, Flow::Switch(vec![0x1024, 0x1028, 0x102C])))
        );
    }

    #[test]
    fn a_table_address_made_before_the_loop() {
        // adrp x9; add x9; b 0x1010; ret; cmp w8, #2; b.hi 0x102c; ldrb; adr x10, 0x1028; add; br x10;
        // b 0x1010; ret
        let code = [
            0xB000_0009,
            0x9100_4129,
            b(8),
            RET,
            0x7100_091F,
            0x5400_00C8,
            0x3868_692B,
            0x1000_006A,
            0x8B0B_094A,
            BR_X8 | 0x40,
            b(-0x18),
            RET,
        ];
        let found = flows_in(vec![segment(0x1000, bytes(&code)), segment(0x2010, vec![0, 1, 1])], 48, &[]);
        assert_eq!(found.iter().find(|(at, _)| *at == 0x1024), Some(&(0x1024, Flow::Switch(vec![0x1028, 0x102C]))));
    }

    #[test]
    fn a_table_whose_case_changes_the_base_is_given_up() {
        // As above, but the first case is: mov x9, #0; b 0x1010
        let code = [
            0xB000_0009,
            0x9100_4129,
            b(8),
            RET,
            0x7100_091F,
            0x5400_00E8,
            0x3868_692B,
            0x1000_006A,
            0x8B0B_094A,
            BR_X8 | 0x40,
            0xD280_0009,
            b(-0x1C),
            RET,
        ];
        let found = flows_in(vec![segment(0x1000, bytes(&code)), segment(0x2010, vec![0, 2, 2])], 52, &[]);
        assert_eq!(found.iter().find(|(at, _)| *at == 0x1024), Some(&(0x1024, Flow::TailCall(None))));
        assert!(found.iter().all(|(at, _)| *at < 0x1028 || *at == 0x1030));
    }

    #[test]
    fn a_table_without_a_bound_ends_where_an_entry_leads_out() {
        // ldr w11, [x9, w8, uxtw #2]; add x10, x10, w11, sxtw #2, and no compare
        let mut code = SWITCH;
        code[0] = NOP;
        code[1] = NOP;
        code[5] = 0xB868_592B;
        code[6] = 0x8B2B_C94A;
        let table = bytes(&[0, 1, 3, 2]);
        let found = flows_in(vec![segment(0x1000, bytes(&code)), segment(0x2010, table)], 44, &[]);
        assert_eq!(found.get(7), Some(&(0x101C, Flow::Switch(vec![0x1020, 0x1024]))));
    }

    #[test]
    fn a_mask_bounds_a_table_without_a_compare() {
        // and w8, w0, #3
        let mut code = SWITCH;
        code[0] = 0x1200_0408;
        code[1] = NOP;
        let found = flows_in(vec![segment(0x1000, bytes(&code)), segment(0x2010, vec![0, 1, 2, 0])], 44, &[]);
        assert_eq!(found.get(7), Some(&(0x101C, Flow::Switch(vec![0x1020, 0x1024, 0x1028]))));
    }
}
