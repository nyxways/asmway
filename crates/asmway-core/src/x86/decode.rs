//! The instructions of a function, found by following its control flow.

use std::collections::{BTreeMap, BTreeSet};

use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpKind, Register};

use super::facts::facts;
use crate::model::{Class, Flow, Function, Image, Insn, Reg, RegSet};
use crate::names::check_kind;

const MAX_TABLE_ENTRIES: u64 = 4096;
/// How many instructions before an indirect jump are searched for the parts of its jump table.
const LOOKBACK: usize = 32;
/// How many edges are followed, over all paths, to find the address that a register holds.
const MAX_STEPS: u32 = 1 << 16;
/// How often a function is decoded again, with less of the tables that did not hold, before all tables are given up.
const MAX_ROUNDS: u32 = 8;

/// Sorted by address. Padding and data between instructions are left out.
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
            marks: vec![Mark::Free; code.len()],
            insns: Vec::new(),
            work: vec![0],
            indirect: Vec::new(),
            jumps: BTreeMap::new(),
            tables: BTreeSet::new(),
            limits: &limits,
            factory: InstructionInfoFactory::new(),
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

/// What is known of one byte of the function.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Free,
    /// The first byte of the instruction at this index of `Walk::insns`.
    Start(usize),
    Inside,
}

struct Walk<'a> {
    factory: InstructionInfoFactory,
    image: &'a Image,
    code: &'a [u8],
    start: u64,
    marks: Vec<Mark>,
    /// In the order they were decoded.
    insns: Vec<Insn>,
    /// Offsets to decode from.
    work: Vec<usize>,
    /// Indexes into `insns` of jumps that may go through a table.
    indirect: Vec<usize>,
    /// For each offset that is jumped to, the offsets of the instructions that jump to it.
    jumps: BTreeMap<usize, Vec<usize>>,
    /// Where the tables start that were found so far.
    tables: BTreeSet<u64>,
    limits: &'a BTreeMap<u64, usize>,
}

/// The only instruction that control can come from, to the one after it.
struct Earlier {
    instruction: Instruction,
    offset: usize,
    writes: RegSet,
    /// Control leaves it by its jump, not by going on.
    jumped: bool,
}

struct Table {
    address: u64,
    entries: Entries,
    bound: Option<u64>,
}

impl Table {
    /// Bytes of one entry.
    fn width(&self) -> u8 {
        match self.entries {
            Entries::Absolute => 8,
            Entries::Signed(_) | Entries::Unsigned(_) => 4,
        }
    }
}

#[derive(Clone, Copy)]
enum Entries {
    /// 8 bytes: the target.
    Absolute,
    /// 4 bytes: the target minus this address.
    Signed(u64),
    Unsigned(u64),
}

impl Walk<'_> {
    fn offset_of(&self, address: u64) -> Option<usize> {
        let offset = usize::try_from(address.checked_sub(self.start)?).ok()?;
        (offset < self.code.len()).then_some(offset)
    }

    fn decode_at(&self, offset: usize) -> Option<Instruction> {
        let bytes = self.code.get(offset..)?;
        let ip = self.start.wrapping_add(offset as u64);
        Some(Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE).decode())
    }

    fn follow(&mut self, tables: bool) {
        loop {
            while let Some(offset) = self.work.pop() {
                self.run(offset);
            }
            // Only now, so that the instructions before the jump are decoded, whatever order they were reached in.
            let Some(index) = self.indirect.pop() else { break };
            if tables {
                self.resolve(index);
            }
        }
    }

    /// Decodes from `offset` for as long as control goes straight on.
    fn run(&mut self, mut offset: usize) {
        while self.marks.get(offset) == Some(&Mark::Free) {
            let Some(instruction) = self.decode_at(offset) else { return };
            let len = if instruction.is_invalid() { 1 } else { instruction.len() };
            let next = offset.saturating_add(len);
            let Some((first, rest)) = self.marks.get_mut(offset..next).and_then(<[Mark]>::split_first_mut) else {
                return;
            };
            // Of two overlapping instructions the one decoded first stays.
            if rest.iter().any(|mark| matches!(mark, Mark::Start(_))) {
                return;
            }
            let index = self.insns.len();
            *first = Mark::Start(index);
            rest.fill(Mark::Inside);

            let flow = self.flow(&instruction, next);
            let mut facts = facts(&instruction, &mut self.factory);
            if instruction.is_invalid() {
                facts.class = Class::Other;
            }
            if instruction.flow_control() == FlowControl::IndirectBranch && flow == Flow::TailCall(None) {
                self.indirect.push(index);
            }
            let then = match flow {
                Flow::Jump(target) => {
                    let to = self.offset_of(target);
                    self.jumps_to(to, offset);
                    to
                }
                Flow::Branch(target) => {
                    let to = self.offset_of(target);
                    self.jumps_to(to, offset);
                    self.work.extend(to);
                    Some(next)
                }
                Flow::Next | Flow::Call(_) | Flow::TailBranch(_) => Some(next),
                Flow::Switch(_) | Flow::TailCall(_) | Flow::LastCall(_) | Flow::Return | Flow::Stop => None,
            };
            self.insns.push(Insn { address: instruction.ip(), len: u8::try_from(len).unwrap_or(1), flow, facts });
            let Some(then) = then else { return };
            offset = then;
        }
    }

    fn jumps_to(&mut self, to: Option<usize>, from: usize) {
        if let Some(to) = to {
            self.jumps.entry(to).or_default().push(from);
        }
    }

    /// `next` is the offset of the instruction after this one.
    fn flow(&self, instruction: &Instruction, next: usize) -> Flow {
        let mnemonic = instruction.mnemonic();
        match instruction.flow_control() {
            FlowControl::Next if mnemonic == Mnemonic::Hlt => Flow::Stop,
            FlowControl::UnconditionalBranch => match near(instruction) {
                Some(target) if self.offset_of(target).is_some() => Flow::Jump(target),
                target => Flow::TailCall(target),
            },
            // A jump through a slot with a name, such as an import, says where it goes.
            FlowControl::IndirectBranch => {
                Flow::TailCall(slot(instruction).filter(|&address| self.image.name_at(address).is_some()))
            }
            FlowControl::ConditionalBranch => match near(instruction) {
                Some(target) if self.offset_of(target).is_some() => Flow::Branch(target),
                Some(target) => Flow::TailBranch(target),
                None => Flow::Next,
            },
            FlowControl::Return => Flow::Return,
            // `syscall` and the like count as calls to the decoder, but not here.
            FlowControl::Call | FlowControl::IndirectCall if mnemonic == Mnemonic::Call => {
                self.call(near(instruction).or_else(|| slot(instruction)), next)
            }
            FlowControl::Interrupt if mnemonic == Mnemonic::Int3 => Flow::Stop,
            // `__fastfail` of Windows ends the process.
            FlowControl::Interrupt if mnemonic == Mnemonic::Int && instruction.immediate8() == 0x29 => Flow::Stop,
            FlowControl::Exception => Flow::Stop,
            _ => Flow::Next,
        }
    }

    fn call(&self, target: Option<u64>, next: usize) -> Flow {
        let named = target.and_then(|address| self.image.name_at(address)).is_some_and(|n| check_kind(n).is_some());
        let after = self.code.get(next..).unwrap_or_default();
        // A compiler puts a trap, or nothing, after a call that it knows does not return.
        if named || after.is_empty() || after.starts_with(&[0xCC]) || after.starts_with(&[0x0F, 0x0B]) {
            Flow::LastCall(target)
        } else {
            Flow::Call(target)
        }
    }

    fn resolve(&mut self, index: usize) {
        let Some(offset) = self.insns.get(index).and_then(|insn| self.offset_of(insn.address)) else { return };
        let Some(table) = self.table_at(offset) else { return };
        self.tables.insert(table.address);
        let (targets, _) = self.targets(&table, offset);
        if targets.is_empty() {
            return;
        }
        let offsets: Vec<usize> = targets.iter().rev().filter_map(|&target| self.offset_of(target)).collect();
        for &to in &offsets {
            self.jumps_to(Some(to), offset);
        }
        self.work.extend(offsets);
        if let Some(insn) = self.insns.get_mut(index) {
            insn.flow = Flow::Switch(targets);
        }
    }

    fn table_at(&self, offset: usize) -> Option<Table> {
        self.table_of(&self.decode_at(offset)?, offset)
    }

    /// Where the jump at `offset` can go through its table, and how many entries of the table that is.
    fn targets(&self, table: &Table, offset: usize) -> (Vec<u64>, usize) {
        let landing = |index: u64| {
            let target = self.entry(table, index)?;
            (self.marks.get(self.offset_of(target)?) != Some(&Mark::Inside)).then_some(target)
        };
        let mut targets: Vec<u64> = match table.bound {
            Some(count) => (0..count).map(landing).collect::<Option<_>>().unwrap_or_default(),
            // Without a test of the index, as when a `match` names every value, the table ends where an entry leads out
            // of the function, or where the next table starts.
            None => {
                let end = self.tables.range(table.address.saturating_add(1)..).next();
                let room = end.map_or(u64::MAX, |end| end.wrapping_sub(table.address)) / u64::from(table.width());
                (0..room.min(MAX_TABLE_ENTRIES)).map_while(landing).collect()
            }
        };
        let jump = self.start.wrapping_add(offset as u64);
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
            let offset = self.offset_of(insn.address)?;
            let Some(table) = self.table_at(offset) else { return Some((insn.address, 0)) };
            let (now, count) = self.targets(&table, offset);
            (now != *was).then_some((insn.address, count))
        };
        self.insns.iter().filter_map(again).collect()
    }

    fn entry(&self, table: &Table, index: u64) -> Option<u64> {
        let width = table.width();
        let address = table.address.wrapping_add(index.wrapping_mul(u64::from(width)));
        let bytes = self.image.read(address, usize::from(width))?;
        match table.entries {
            Entries::Absolute => Some(u64::from_le_bytes(bytes.try_into().ok()?)),
            Entries::Signed(base) => {
                Some(base.wrapping_add_signed(i64::from(i32::from_le_bytes(bytes.try_into().ok()?))))
            }
            Entries::Unsigned(base) => Some(base.wrapping_add(u64::from(u32::from_le_bytes(bytes.try_into().ok()?)))),
        }
    }

    fn insn(&self, offset: usize) -> Option<&Insn> {
        let Some(&Mark::Start(index)) = self.marks.get(offset) else { return None };
        self.insns.get(index)
    }

    /// The instruction right before `offset`, when control goes on from it.
    fn above(&self, offset: usize) -> Option<usize> {
        // No x86 instruction is longer than 15 bytes.
        let previous =
            (1..=15).map_while(|back| offset.checked_sub(back)).find(|&p| self.marks.get(p) != Some(&Mark::Inside))?;
        let insn = self.insn(previous)?;
        let goes_on = matches!(insn.flow, Flow::Next | Flow::Branch(_) | Flow::TailBranch(_) | Flow::Call(_));
        (goes_on && previous + usize::from(insn.len) == offset).then_some(previous)
    }

    fn jumpers(&self, offset: usize) -> &[usize] {
        self.jumps.get(&offset).map(Vec::as_slice).unwrap_or_default()
    }

    /// The instructions that all control to `offset` runs through, the nearest first. It ends where two ways meet.
    fn before(&self, offset: usize) -> Vec<Earlier> {
        let mut found = Vec::new();
        let mut at = offset;
        // The function's entry is a way of its own.
        while found.len() < LOOKBACK && at != 0 {
            let (previous, jumped) = match (self.above(at), self.jumpers(at)) {
                (Some(previous), []) => (previous, false),
                (None, &[previous]) => (previous, true),
                _ => break,
            };
            let Some(insn) = self.insn(previous) else { break };
            let Some(instruction) = self.decode_at(previous) else { break };
            found.push(Earlier { instruction, offset: previous, writes: insn.facts.writes, jumped });
            at = previous;
        }
        found
    }

    /// The address that `register` holds before `offset`, when every known way there made the same one with a `lea`.
    /// A compiler can make the address of a table before the loop that the jump is in.
    fn address_at(&self, offset: usize, register: Reg) -> Option<u64> {
        let mut states = vec![(offset, register)];
        let mut seen = BTreeSet::new();
        let mut found = None;
        let mut steps = MAX_STEPS;
        while let Some((at, register)) = states.pop() {
            if !seen.insert((at, register.0)) {
                continue;
            }
            // The function can be entered with anything in the register.
            if at == 0 {
                return None;
            }
            for previous in self.above(at).into_iter().chain(self.jumpers(at).iter().copied()) {
                steps = steps.checked_sub(1)?;
                if !self.insn(previous)?.facts.writes.has(register) {
                    states.push((previous, register));
                    continue;
                }
                let writer = self.decode_at(previous)?;
                match writer.mnemonic() {
                    Mnemonic::Lea if writer.op0_register().is_gpr64() && writer.is_ip_rel_memory_operand() => {
                        let address = writer.ip_rel_memory_address();
                        if found.replace(address).is_some_and(|other| other != address) {
                            return None;
                        }
                    }
                    Mnemonic::Mov if writer.op0_register().is_gpr64() && writer.op1_register().is_gpr64() => {
                        states.push((previous, gpr(writer.op1_register())?));
                    }
                    _ => return None,
                }
            }
        }
        found
    }

    /// The table that an indirect jump goes through: `jmp [table+i*8]`, or `jmp reg` with the register loaded from a
    /// table.
    fn table_of(&self, jump: &Instruction, offset: usize) -> Option<Table> {
        if jump.op0_kind() == OpKind::Memory {
            return self.absolute(jump, offset);
        }
        if jump.op0_kind() != OpKind::Register {
            return None;
        }
        let before = self.before(offset);
        let writer = writer_of(&before, gpr(jump.op0_register())?)?;
        let instruction = &writer.instruction;
        match instruction.mnemonic() {
            Mnemonic::Mov if instruction.op0_register().is_gpr64() && instruction.op1_kind() == OpKind::Memory => {
                self.absolute(instruction, writer.offset)
            }
            Mnemonic::Add => self.relative(writer),
            _ => None,
        }
    }

    /// `load`, at `offset`, reads 8 bytes at `table+i*8`.
    fn absolute(&self, load: &Instruction, offset: usize) -> Option<Table> {
        if load.memory_index_scale() != 8 || load.segment_prefix() != Register::None {
            return None;
        }
        let base = match load.memory_base() {
            Register::None => 0,
            base => self.address_at(offset, gpr(base)?)?,
        };
        Some(Table {
            address: base.wrapping_add(load.memory_displacement64()),
            entries: Entries::Absolute,
            bound: bound_of(&self.before(offset), gpr(load.memory_index())?),
        })
    }

    /// `add` sums an entry of the table and the address that the entries are relative to. LLVM makes that address the
    /// table itself, or on Windows the image base, with the table at a displacement from it.
    fn relative(&self, add: &Earlier) -> Option<Table> {
        let instruction = &add.instruction;
        if instruction.op0_kind() != OpKind::Register || instruction.op1_kind() != OpKind::Register {
            return None;
        }
        let (first, second) = (gpr(instruction.op0_register())?, gpr(instruction.op1_register())?);
        let before = self.before(add.offset);
        [(first, second), (second, first)].into_iter().find_map(|(entry, base)| {
            let load = writer_of(&before, entry)?;
            let signed = match load.instruction.mnemonic() {
                Mnemonic::Movsxd => true,
                Mnemonic::Mov if load.instruction.op0_register().is_gpr32() => false,
                _ => return None,
            };
            if load.instruction.op1_kind() != OpKind::Memory || load.instruction.memory_index_scale() != 4 {
                return None;
            }
            let value = self.address_at(add.offset, base)?;
            let table = self.address_at(load.offset, gpr(load.instruction.memory_base())?)?;
            Some(Table {
                address: table.wrapping_add(load.instruction.memory_displacement64()),
                entries: if signed { Entries::Signed(value) } else { Entries::Unsigned(value) },
                bound: bound_of(&self.before(load.offset), gpr(load.instruction.memory_index())?),
            })
        })
    }

    /// Makes every target, and every next instruction that control goes on to, one that is in the result.
    fn finish(mut self) -> Vec<Insn> {
        let (start, marks) = (self.start, &self.marks);
        let is_start = |address: u64| {
            let offset = address.checked_sub(start).and_then(|offset| usize::try_from(offset).ok());
            matches!(offset.and_then(|offset| marks.get(offset)), Some(Mark::Start(_)))
        };
        for insn in &mut self.insns {
            let goes_on = matches!(insn.flow, Flow::Next | Flow::Branch(_) | Flow::TailBranch(_));
            if goes_on && !is_start(insn.address.wrapping_add(u64::from(insn.len))) {
                insn.flow = Flow::Stop;
            }
            match &mut insn.flow {
                Flow::Jump(target) if !is_start(*target) => insn.flow = Flow::TailCall(Some(*target)),
                Flow::Branch(target) if !is_start(*target) => insn.flow = Flow::TailBranch(*target),
                Flow::Switch(targets) => {
                    targets.retain(|&target| is_start(target));
                    if targets.is_empty() {
                        insn.flow = Flow::TailCall(None);
                    }
                }
                _ => {}
            }
        }
        self.insns.sort_by_key(|insn| insn.address);
        self.insns
    }
}

fn near(instruction: &Instruction) -> Option<u64> {
    matches!(instruction.op0_kind(), OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64)
        .then(|| instruction.near_branch_target())
}

/// The address of the memory operand of `call [rip+x]` or `jmp [rip+x]`.
fn slot(instruction: &Instruction) -> Option<u64> {
    (instruction.op0_kind() == OpKind::Memory
        && instruction.is_ip_rel_memory_operand()
        && instruction.segment_prefix() == Register::None)
        .then(|| instruction.ip_rel_memory_address())
}

/// The whole general register that `register` is a part of.
fn gpr(register: Register) -> Option<Reg> {
    let full = register.full_register();
    if !full.is_gpr64() {
        return None;
    }
    u8::try_from(full.number()).ok().map(Reg)
}

/// The nearest instruction that writes `register`.
fn writer_of(before: &[Earlier], register: Reg) -> Option<&Earlier> {
    before.iter().find(|earlier| earlier.writes.has(register))
}

/// The number of entries, from a compare of the index with a constant and the branch after it that leads here only when
/// the index is in range, or else from a mask of the index.
fn bound_of(before: &[Earlier], index: Reg) -> Option<u64> {
    let mut register = index;
    // What to add to the constant of the compare, when the branch after it has been seen.
    let mut guard = None;
    let mut mask = None;
    for earlier in before {
        let instruction = &earlier.instruction;
        let first = instruction.op0_register();
        let writes = earlier.writes.has(register);
        let whole = first.is_gpr32() || first.is_gpr64();
        match instruction.mnemonic() {
            // `ja` and `jae` are passed by, `jbe` and `jb` are taken.
            Mnemonic::Ja | Mnemonic::Jae | Mnemonic::Jbe | Mnemonic::Jb => {
                guard = match (instruction.mnemonic(), earlier.jumped) {
                    (Mnemonic::Ja, false) | (Mnemonic::Jbe, true) => Some(1),
                    (Mnemonic::Jae, false) | (Mnemonic::Jb, true) => Some(0),
                    _ => None,
                };
            }
            _ if instruction.flow_control() == FlowControl::ConditionalBranch => guard = None,
            Mnemonic::Cmp => {
                if instruction.op0_kind() == OpKind::Register
                    && gpr(first) == Some(register)
                    && let Some(extra) = guard
                    && let Ok(limit) = instruction.try_immediate(1)
                    && limit < MAX_TABLE_ENTRIES
                {
                    return Some(limit + extra);
                }
                guard = None;
            }
            Mnemonic::And if writes => {
                match instruction.try_immediate(1) {
                    Ok(bits) if whole && bits < MAX_TABLE_ENTRIES && bits & (bits + 1) == 0 => {
                        mask = mask.or(Some(bits + 1));
                    }
                    _ => break,
                }
                guard = None;
            }
            // A write of a part of the register leaves the rest.
            Mnemonic::Mov | Mnemonic::Movzx if writes && whole => match gpr(instruction.op1_register()) {
                Some(from) => register = from,
                None => break,
            },
            _ if writes => break,
            _ if instruction.rflags_modified() != 0 => guard = None,
            _ => {}
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Segment;

    fn segment(address: u64, bytes: &[u8]) -> Segment {
        Segment { address, bytes: bytes.to_vec(), executable: true, writable: false }
    }

    fn flows(segments: Vec<Segment>, size: u64) -> Vec<(u64, Flow)> {
        let image = Image { segments, ..Image::default() };
        let function = Function { address: 0x1000, size, name: None };
        decode(&image, &function).into_iter().map(|insn| (insn.address, insn.flow)).collect()
    }

    fn of(code: &[u8]) -> Vec<(u64, Flow)> {
        flows(vec![segment(0x1000, code)], code.len() as u64)
    }

    #[test]
    fn jumps_out_of_the_function_are_tail_calls() {
        // je +0x10; jmp to the entry
        assert_eq!(of(&[0x74, 0x10, 0xEB, 0xFC]), [(0x1000, Flow::TailBranch(0x1012)), (0x1002, Flow::Jump(0x1000))]);
        // jmp +0x10
        assert_eq!(of(&[0xEB, 0x10]), [(0x1000, Flow::TailCall(Some(0x1012)))]);
    }

    #[test]
    fn a_jump_into_an_instruction_is_no_jump_inside() {
        // mov eax, 0xC3; jmp 0x1001
        let code = [0xB8, 0xC3, 0, 0, 0, 0xEB, 0xFA];
        assert_eq!(of(&code), [(0x1000, Flow::Next), (0x1005, Flow::TailCall(Some(0x1001)))]);
    }

    #[test]
    fn calls_and_traps() {
        // call +0x100; call [0x3000]; call rax; ud2
        let code = [0xE8, 0, 1, 0, 0, 0xFF, 0x15, 0xF5, 0x1F, 0, 0, 0xFF, 0xD0, 0x0F, 0x0B];
        assert_eq!(
            of(&code),
            [
                (0x1000, Flow::Call(Some(0x1105))),
                (0x1005, Flow::Call(Some(0x3000))),
                // Nothing goes on to the ud2.
                (0x100B, Flow::LastCall(None)),
            ]
        );
        // The last instruction of the range.
        assert_eq!(of(&[0xFF, 0xD0]), [(0x1000, Flow::LastCall(None))]);
    }

    #[test]
    fn damaged_and_missing_code() {
        // Invalid in 64-bit mode, and cut off.
        assert_eq!(of(&[0x06]), [(0x1000, Flow::Stop)]);
        assert_eq!(of(&[0x48]), [(0x1000, Flow::Stop)]);
        // Runs off the end.
        assert_eq!(of(&[0x90]), [(0x1000, Flow::Stop)]);
        assert!(of(&[]).is_empty());
        assert!(flows(vec![segment(0x2000, &[0xC3])], 1).is_empty());
        assert_eq!(flows(vec![segment(0x1000, &[0xC3])], u64::MAX), [(0x1000, Flow::Return)]);
    }

    #[test]
    fn a_relative_table_is_bounded_by_the_compare() {
        let code = [
            0x83, 0xFF, 0x02, // cmp edi, 2
            0x77, 0x12, // ja 0x1017
            0x48, 0x8D, 0x05, 0xF4, 0x0F, 0, 0, // lea rax, [0x2000]
            0x48, 0x63, 0x0C, 0xB8, // movsxd rcx, [rax+rdi*4]
            0x48, 0x01, 0xC1, // add rcx, rax
            0xFF, 0xE1, // jmp rcx
            0xC3, 0xC3, 0xC3,
        ];
        // The fourth entry is past the bound.
        let table: Vec<u8> = [0x1016, 0x1015, 0x1015, 0x1017]
            .into_iter()
            .flat_map(|target: i32| (target - 0x2000).to_le_bytes())
            .collect();
        let found = flows(vec![segment(0x1000, &code), segment(0x2000, &table)], code.len() as u64);
        assert_eq!(
            found,
            [
                (0x1000, Flow::Next),
                (0x1003, Flow::Branch(0x1017)),
                (0x1005, Flow::Next),
                (0x100C, Flow::Next),
                (0x1010, Flow::Next),
                (0x1013, Flow::Switch(vec![0x1015, 0x1016])),
                (0x1015, Flow::Return),
                (0x1016, Flow::Return),
                (0x1017, Flow::Return),
            ]
        );
    }

    #[test]
    fn an_absolute_table() {
        let code = [
            0x83, 0xFF, 0x01, // cmp edi, 1
            0x77, 0x09, // ja 0x100e
            0xFF, 0x24, 0xFD, 0x00, 0x20, 0, 0, // jmp [rdi*8+0x2000]
            0xC3, 0xC3, 0xC3,
        ];
        let table: Vec<u8> = [0x100Cu64, 0x100D, 0x100E].into_iter().flat_map(u64::to_le_bytes).collect();
        let found = flows(vec![segment(0x1000, &code), segment(0x2000, &table)], code.len() as u64);
        assert_eq!(found.get(2), Some(&(0x1005, Flow::Switch(vec![0x100C, 0x100D]))));
        assert_eq!(found.len(), 6);
    }

    /// lea r9, [0x2000]; jmp 0x100a; ret; cmp edi, 1; ja 0x1009; movsxd rax, [r9+rdi*4]; add rax, r9; jmp rax
    const LOOP: [u8; 24] = [
        0x4C, 0x8D, 0x0D, 0xF9, 0x0F, 0, 0, 0xEB, 0x01, 0xC3, 0x83, 0xFF, 0x01, 0x77, 0xFA, 0x49, 0x63, 0x04, 0xB9,
        0x4C, 0x01, 0xC8, 0xFF, 0xE0,
    ];

    fn relative(targets: &[i32]) -> Vec<u8> {
        targets.iter().flat_map(|target| (target - 0x2000).to_le_bytes()).collect()
    }

    #[test]
    fn a_table_address_made_before_the_loop() {
        // jmp 0x100a; ret
        let code = [&LOOP[..], &[0xEB, 0xF0, 0xC3]].concat();
        let table = relative(&[0x1018, 0x101A]);
        let found = flows(vec![segment(0x1000, &code), segment(0x2000, &table)], code.len() as u64);
        assert_eq!(found.len(), 10);
        assert_eq!(found.get(7), Some(&(0x1016, Flow::Switch(vec![0x1018, 0x101A]))));
        assert_eq!(found.get(8), Some(&(0x1018, Flow::Jump(0x100A))));
    }

    #[test]
    fn a_table_whose_case_changes_the_base_is_given_up() {
        // xor r9, r9; jmp 0x100a; ret
        let code = [&LOOP[..], &[0x4D, 0x31, 0xC9, 0xEB, 0xED, 0xC3]].concat();
        let table = relative(&[0x1018, 0x101D]);
        let found = flows(vec![segment(0x1000, &code), segment(0x2000, &table)], code.len() as u64);
        assert_eq!(found.len(), 8);
        assert_eq!(found.last(), Some(&(0x1016, Flow::TailCall(None))));
    }

    #[test]
    fn a_table_without_a_bound_ends_where_the_next_starts() {
        // jmp [rdi*8+0x2008], whose table leads nowhere; ret; ret
        let mut code = [&LOOP[..], &[0xFF, 0x24, 0xFD, 0x08, 0x20, 0, 0, 0xC3, 0xC3]].concat();
        // Two nops for the ja.
        code[13] = 0x90;
        code[14] = 0x90;
        let table = relative(&[0x1018, 0x1020, 0x101F, 0]);
        let found = flows(vec![segment(0x1000, &code), segment(0x2000, &table)], code.len() as u64);
        assert_eq!(found.get(7), Some(&(0x1016, Flow::Switch(vec![0x1018, 0x1020]))));
        assert_eq!(found.get(8..), Some(&[(0x1018, Flow::TailCall(None)), (0x1020, Flow::Return)][..]));
    }

    #[test]
    fn a_table_with_an_entry_outside_the_function_is_wrong() {
        let code = [&LOOP[..], &[0xEB, 0xF0, 0xC3]].concat();
        let table = relative(&[0x1018, 0x3000]);
        let found = flows(vec![segment(0x1000, &code), segment(0x2000, &table)], code.len() as u64);
        assert_eq!(found.last(), Some(&(0x1016, Flow::TailCall(None))));
    }

    #[test]
    fn bounds_from_a_taken_branch_and_from_a_mask() {
        let table: Vec<u8> = [0x100Du64, 0x100E, 0x100D].into_iter().flat_map(u64::to_le_bytes).collect();
        // cmp edi, 1; jbe 0x1006; ret; jmp [rdi*8+0x2000]; ret; ret
        let code = [0x83, 0xFF, 0x01, 0x76, 0x01, 0xC3, 0xFF, 0x24, 0xFD, 0x00, 0x20, 0, 0, 0xC3, 0xC3];
        let found = flows(vec![segment(0x1000, &code), segment(0x2000, &table)], code.len() as u64);
        assert_eq!(found.get(3), Some(&(0x1006, Flow::Switch(vec![0x100D, 0x100E]))));
        // and edi, 1; nop; nop; nop; and the same jump
        let code = [0x83, 0xE7, 0x01, 0x90, 0x90, 0x90, 0xFF, 0x24, 0xFD, 0x00, 0x20, 0, 0, 0xC3, 0xC3];
        let found = flows(vec![segment(0x1000, &code), segment(0x2000, &table)], code.len() as u64);
        assert_eq!(found.get(4), Some(&(0x1006, Flow::Switch(vec![0x100D, 0x100E]))));
    }

    #[test]
    fn a_jump_through_an_unknown_register() {
        assert_eq!(of(&[0xFF, 0xE0]), [(0x1000, Flow::TailCall(None))]);
    }
}
