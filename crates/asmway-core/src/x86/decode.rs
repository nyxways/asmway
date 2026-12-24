//! The instructions of a function, found by following its control flow.

use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, OpKind, Register};

use super::facts::facts;
use crate::model::{Class, Flow, Function, Image, Insn, Reg, RegSet};
use crate::names::check_kind;

const MAX_TABLE_ENTRIES: u64 = 4096;
/// How many instructions before an indirect jump are searched for the parts of its jump table.
const LOOKBACK: usize = 32;

/// Sorted by address. Padding and data between instructions are left out.
#[must_use]
pub fn decode(image: &Image, function: &Function) -> Vec<Insn> {
    let code = code_of(image, function);
    let mut walk = Walk {
        image,
        code,
        start: function.address,
        decoder: Decoder::with_ip(64, code, function.address, DecoderOptions::NONE),
        marks: vec![Mark::Free; code.len()],
        insns: Vec::new(),
        work: vec![0],
        indirect: Vec::new(),
    };
    loop {
        while let Some(offset) = walk.work.pop() {
            walk.run(offset);
        }
        // Only now, so that the instructions before the jump are decoded, whatever order they were reached in.
        let Some(index) = walk.indirect.pop() else { break };
        walk.resolve(index);
    }
    walk.finish()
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
    image: &'a Image,
    code: &'a [u8],
    start: u64,
    decoder: Decoder<'a>,
    marks: Vec<Mark>,
    /// In the order they were decoded.
    insns: Vec<Insn>,
    /// Offsets to decode from.
    work: Vec<usize>,
    /// Indexes into `insns` of jumps that may go through a table.
    indirect: Vec<usize>,
}

/// The instructions that run straight into another one, the nearest first, with the registers each writes.
type Before = [(Instruction, RegSet)];

struct Table {
    address: u64,
    entries: Entries,
    bound: Option<u64>,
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

    fn decode_at(&mut self, offset: usize) -> Option<Instruction> {
        self.decoder.set_position(offset).ok()?;
        self.decoder.set_ip(self.start.wrapping_add(offset as u64));
        Some(self.decoder.decode())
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
            let mut facts = facts(&instruction);
            if instruction.is_invalid() {
                facts.class = Class::Other;
            }
            if instruction.flow_control() == FlowControl::IndirectBranch && flow == Flow::TailCall(None) {
                self.indirect.push(index);
            }
            let then = match flow {
                Flow::Jump(target) => self.offset_of(target),
                Flow::Branch(target) => {
                    self.work.extend(self.offset_of(target));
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
        let Some(jump) = self.decode_at(offset) else { return };
        let before = self.before(offset);
        let Some(table) = table_of(&jump, &before) else { return };
        let count = table.bound.unwrap_or(MAX_TABLE_ENTRIES).min(MAX_TABLE_ENTRIES);
        let mut targets: Vec<u64> = (0..count)
            .map_while(|i| self.entry(&table, i).filter(|&target| self.offset_of(target).is_some()))
            .collect();
        targets.sort_unstable();
        targets.dedup();
        if targets.is_empty() {
            return;
        }
        let offsets: Vec<usize> = targets.iter().rev().filter_map(|&target| self.offset_of(target)).collect();
        self.work.extend(offsets);
        if let Some(insn) = self.insns.get_mut(index) {
            insn.flow = Flow::Switch(targets);
        }
    }

    fn entry(&self, table: &Table, index: u64) -> Option<u64> {
        let width: u8 = match table.entries {
            Entries::Absolute => 8,
            Entries::Signed(_) | Entries::Unsigned(_) => 4,
        };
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

    fn before(&mut self, offset: usize) -> Vec<(Instruction, RegSet)> {
        let mut found = Vec::new();
        let mut at = offset;
        while found.len() < LOOKBACK {
            // No x86 instruction is longer than 15 bytes.
            let previous =
                (1..=15).map_while(|back| at.checked_sub(back)).find(|&p| self.marks.get(p) != Some(&Mark::Inside));
            let Some(previous) = previous else { break };
            let Some(&Mark::Start(index)) = self.marks.get(previous) else { break };
            let Some(insn) = self.insns.get(index) else { break };
            let goes_on = matches!(insn.flow, Flow::Next | Flow::Branch(_) | Flow::TailBranch(_) | Flow::Call(_));
            if !goes_on || previous + usize::from(insn.len) != at {
                break;
            }
            let writes = insn.facts.writes;
            let Some(instruction) = self.decode_at(previous) else { break };
            found.push((instruction, writes));
            at = previous;
        }
        found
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

/// The nearest instruction that writes `register`, and what runs into it.
fn writer_of(before: &Before, register: Reg) -> Option<(&Instruction, &Before)> {
    let at = before.iter().position(|(_, writes)| writes.has(register))?;
    let ((instruction, _), rest) = before.get(at..)?.split_first()?;
    Some((instruction, rest))
}

/// The table that an indirect jump goes through: `jmp [table+i*8]`, or `jmp reg` with the register loaded from a table.
fn table_of(jump: &Instruction, before: &Before) -> Option<Table> {
    if jump.op0_kind() == OpKind::Memory {
        return absolute(jump, before);
    }
    if jump.op0_kind() != OpKind::Register {
        return None;
    }
    let (writer, rest) = writer_of(before, gpr(jump.op0_register())?)?;
    match writer.mnemonic() {
        Mnemonic::Mov if writer.op0_register().is_gpr64() && writer.op1_kind() == OpKind::Memory => {
            absolute(writer, rest)
        }
        Mnemonic::Add => relative(writer, rest),
        _ => None,
    }
}

/// `load` reads 8 bytes at `table+i*8`.
fn absolute(load: &Instruction, before: &Before) -> Option<Table> {
    if load.memory_base() != Register::None || load.memory_index_scale() != 8 || load.segment_prefix() != Register::None
    {
        return None;
    }
    Some(Table {
        address: load.memory_displacement64(),
        entries: Entries::Absolute,
        bound: bound_of(before, gpr(load.memory_index())?),
    })
}

/// `add` sums an entry of the table and the address that the entries are relative to. LLVM makes that address the
/// table itself, or on Windows the image base, with the table at a displacement from it.
fn relative(add: &Instruction, before: &Before) -> Option<Table> {
    if add.op0_kind() != OpKind::Register || add.op1_kind() != OpKind::Register {
        return None;
    }
    let (first, second) = (gpr(add.op0_register())?, gpr(add.op1_register())?);
    [(first, second), (second, first)].into_iter().find_map(|(entry, base)| {
        let (load, rest) = writer_of(before, entry)?;
        let signed = match load.mnemonic() {
            Mnemonic::Movsxd => true,
            Mnemonic::Mov if load.op0_register().is_gpr32() => false,
            _ => return None,
        };
        if load.op1_kind() != OpKind::Memory || gpr(load.memory_base()) != Some(base) || load.memory_index_scale() != 4
        {
            return None;
        }
        let index = gpr(load.memory_index())?;
        let (lea, _) = writer_of(rest, base)?;
        if lea.mnemonic() != Mnemonic::Lea || !lea.is_ip_rel_memory_operand() {
            return None;
        }
        let value = lea.ip_rel_memory_address();
        Some(Table {
            address: value.wrapping_add(load.memory_displacement64()),
            entries: if signed { Entries::Signed(value) } else { Entries::Unsigned(value) },
            bound: bound_of(rest, index),
        })
    })
}

/// The number of entries, from `cmp index, n` and the `ja` or `jae` to the default case after it.
fn bound_of(before: &Before, index: Reg) -> Option<u64> {
    let mut register = index;
    // What to add to the constant of the compare, when the branch after it has been seen.
    let mut guard = None;
    for (instruction, writes) in before {
        match instruction.mnemonic() {
            Mnemonic::Ja => guard = Some(1),
            Mnemonic::Jae => guard = Some(0),
            _ if instruction.flow_control() == FlowControl::ConditionalBranch => guard = None,
            Mnemonic::Cmp => {
                if instruction.op0_kind() == OpKind::Register
                    && gpr(instruction.op0_register()) == Some(register)
                    && let Some(extra) = guard
                    && let Ok(limit) = instruction.try_immediate(1)
                {
                    return Some(limit.saturating_add(extra));
                }
                guard = None;
            }
            Mnemonic::Test => guard = None,
            Mnemonic::Mov | Mnemonic::Movzx if writes.has(register) => register = gpr(instruction.op1_register())?,
            _ if writes.has(register) => return None,
            _ => {}
        }
    }
    None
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

    #[test]
    fn a_jump_through_an_unknown_register() {
        assert_eq!(of(&[0xFF, 0xE0]), [(0x1000, Flow::TailCall(None))]);
    }
}
