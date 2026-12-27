//! The memory that an instruction uses in a run, from the registers before it.

use iced_x86::{
    Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register,
    UsedMemory,
};

/// The most bytes of an instruction.
pub(crate) const LONGEST: usize = 15;

/// The bytes of all registers in a row: 16 of 8 bytes, and 32 of 64 for vectors.
pub(crate) const REGISTER_BYTES: usize = VECTORS + 32 * VECTOR;
/// Where those of the vectors start.
pub(crate) const VECTORS: usize = 16 * 8;
pub(crate) const VECTOR: usize = 64;

/// A register in that row.
pub(crate) type Span = std::ops::Range<usize>;

/// A value that goes from one place to another and does not change. A place that is no register is in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Moved {
    pub from: Option<Span>,
    pub to: Option<Span>,
}

/// A move between memory and a vector of only the elements whose bits a mask register has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Masked {
    /// The number of the mask register.
    pub by: usize,
    /// The bytes of an element.
    element: u64,
    pub vector: Span,
    pub to_memory: bool,
    /// Registers of the address.
    pub uses: Vec<Span>,
}

/// Where the new value of a mask register comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bits {
    Unknown,
    /// The low bits, so many.
    Ones(u32),
    /// Of a general register, by its number.
    General(usize, u32),
    Mask(usize, u32),
}

/// What is known of an instruction without the registers.
pub(crate) struct Running {
    instruction: Instruction,
    used: Vec<UsedMemory>,
    pub moved: Option<Moved>,
    pub masked: Option<Masked>,
    /// Mask registers that have a new value after it.
    masks: Vec<(usize, Bits)>,
    /// Registers whose values it works with. One that it only moves is none of them.
    pub uses: Vec<Span>,
    /// Registers that have a new value after it.
    pub changes: Vec<Span>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Range {
    pub start: u64,
    pub size: u64,
    pub read: bool,
    pub write: bool,
    /// The start is only the base of several places that are read.
    pub around: bool,
}

impl Running {
    /// `None` where the bytes are no instruction.
    pub(crate) fn new(bytes: &[u8], address: u64, factory: &mut InstructionInfoFactory) -> Option<Self> {
        let instruction = Decoder::with_ip(64, bytes, address, DecoderOptions::NONE).decode();
        let info = factory.info(&instruction);
        let moved = moved(&instruction);
        let mut one = Self {
            instruction,
            used: info.used_memory().to_vec(),
            moved,
            masked: masked(&instruction),
            masks: Vec::new(),
            uses: Vec::new(),
            changes: Vec::new(),
        };
        for used in info.used_registers() {
            if used.register().is_k() && !matches!(used.access(), OpAccess::Read | OpAccess::CondRead) {
                one.masks.push((used.register().number(), bits(&instruction)));
            }
            let Some(span) = span(used.register()) else { continue };
            let (reads, writes) = match used.access() {
                OpAccess::Read | OpAccess::CondRead | OpAccess::ReadCondWrite => (true, false),
                OpAccess::Write => (false, true),
                OpAccess::ReadWrite => (true, true),
                OpAccess::None | OpAccess::CondWrite | OpAccess::NoMemAccess => (false, false),
            };
            let full = used.register().full_register();
            let of_address = [instruction.memory_base(), instruction.memory_index()].map(Register::full_register);
            let only_moved = one.moved.as_ref().is_some_and(|moved| moved.from.is_some() || !one.is_string());
            if reads && (!only_moved || of_address.contains(&full)) {
                one.uses.push(span.clone());
            }
            if writes {
                one.changes.push(span);
            }
        }
        (!instruction.is_invalid()).then_some(one)
    }

    pub(crate) fn next(&self) -> u64 {
        self.instruction.next_ip()
    }

    pub(crate) fn is_call(&self) -> bool {
        matches!(self.instruction.flow_control(), FlowControl::Call | FlowControl::IndirectCall)
            && self.instruction.mnemonic() == Mnemonic::Call
    }

    /// Whether it goes to the system, which can read what it is given.
    pub(crate) fn enters_system(&self) -> bool {
        matches!(self.instruction.mnemonic(), Mnemonic::Syscall | Mnemonic::Sysenter | Mnemonic::Int)
    }

    /// The mask registers that it changes, with their values where these are known.
    pub(crate) fn new_masks(
        &self,
        registers: &[u64; 16],
        masks: &[Option<u64>; 8],
    ) -> impl Iterator<Item = (usize, Option<u64>)> {
        self.masks.iter().map(|&(number, bits)| {
            let (value, count) = match bits {
                Bits::Unknown => (None, 0),
                Bits::Ones(count) => (Some(u64::MAX), count),
                Bits::General(from, count) => (registers.get(from).copied(), count),
                Bits::Mask(from, count) => (masks.get(from).copied().flatten(), count),
            };
            (number, value.map(|value| value & u64::MAX.checked_shr(64 - count).unwrap_or(0)))
        })
    }

    /// The parts of the vector that move with this mask, each with its first byte, its size and its address.
    pub(crate) fn masked_parts(&self, masked: &Masked, registers: &[u64; 16], mask: u64) -> Vec<(usize, u64, u64)> {
        let Some(start) =
            self.used.first().and_then(|used| used.virtual_address(0, |register, _, _| value(registers, register)))
        else {
            return Vec::new();
        };
        let count = masked.vector.len() as u64 / masked.element;
        let mut parts: Vec<(usize, u64, u64)> = Vec::new();
        for number in (0..count).filter(|number| mask >> number & 1 == 1) {
            let at = number * masked.element;
            match parts.last_mut() {
                Some((first, size, _)) if *first as u64 + *size == at => *size += masked.element,
                _ => parts.push((usize::try_from(at).unwrap_or(0), masked.element, start.wrapping_add(at))),
            }
        }
        parts
    }

    fn is_string(&self) -> bool {
        self.element().is_some()
    }

    /// Whether it does its work as often as rcx says.
    pub(crate) fn repeats(&self) -> bool {
        self.instruction.has_rep_prefix() && self.element().is_some()
    }

    /// The bytes that one turn of a move, a store or a load of a string handles.
    fn element(&self) -> Option<(u64, bool, bool)> {
        Some(match self.instruction.mnemonic() {
            Mnemonic::Movsb => (1, true, true),
            Mnemonic::Movsw => (2, true, true),
            Mnemonic::Movsq => (8, true, true),
            Mnemonic::Movsd if self.instruction.is_string_instruction() => (4, true, true),
            Mnemonic::Stosb => (1, false, true),
            Mnemonic::Stosw => (2, false, true),
            Mnemonic::Stosd => (4, false, true),
            Mnemonic::Stosq => (8, false, true),
            _ => return None,
        })
    }

    pub(crate) fn ranges(&self, registers: &[u64; 16]) -> Vec<Range> {
        let [_, rcx, _, _, _, _, rsi, rdi, ..] = *registers;
        if let Some((size, read, write)) = self.element() {
            let size = if self.repeats() { size.saturating_mul(rcx) } else { size };
            let from = read.then_some(Range { start: rsi, size, read: true, write: false, around: false });
            let to = write.then_some(Range { start: rdi, size, read: false, write: true, around: false });
            return from.into_iter().chain(to).collect();
        }
        let value = |register: Register| value(registers, register);
        let mut ranges = Vec::new();
        for used in &self.used {
            let (read, write) = match used.access() {
                OpAccess::Read | OpAccess::CondRead | OpAccess::ReadCondWrite => (true, false),
                OpAccess::Write => (false, true),
                OpAccess::ReadWrite => (true, true),
                OpAccess::None | OpAccess::CondWrite | OpAccess::NoMemAccess => continue,
            };
            let size = used.memory_size().size() as u64;
            if let Some(start) = used.virtual_address(0, |register, _, _| value(register)) {
                ranges.push(Range { start, size, read, write, around: false });
            } else if let Some(start) = value(used.base()).filter(|_| read && used.index().is_vector_register()) {
                ranges.push(Range { start, size, read, write: false, around: true });
            }
        }
        ranges
    }
}

/// Of a register in an address.
fn value(registers: &[u64; 16], register: Register) -> Option<u64> {
    match register {
        Register::CS | Register::DS | Register::ES | Register::SS => Some(0),
        _ if register.is_gpr() => {
            let value = *registers.get(register.full_register().number())?;
            Some(if register.is_gpr32() { value & u64::from(u32::MAX) } else { value })
        }
        _ => None,
    }
}

fn masked(insn: &Instruction) -> Option<Masked> {
    use Mnemonic as M;
    if insn.op_mask() == Register::None {
        return None;
    }
    let element = match insn.mnemonic() {
        M::Vmovdqu8 => 1,
        M::Vmovdqu16 => 2,
        M::Vmovdqa32 | M::Vmovdqu32 | M::Vmovaps | M::Vmovups => 4,
        M::Vmovdqa64 | M::Vmovdqu64 | M::Vmovapd | M::Vmovupd => 8,
        _ => return None,
    };
    let (vector, to_memory) = match (insn.op_kind(0), insn.op_kind(1)) {
        (OpKind::Memory, OpKind::Register) => (insn.op1_register(), true),
        // Without this it leaves a part of the old value.
        (OpKind::Register, OpKind::Memory) if insn.zeroing_masking() => (insn.op0_register(), false),
        _ => return None,
    };
    let uses = [insn.memory_base(), insn.memory_index()].into_iter().filter_map(span).collect();
    Some(Masked { by: insn.op_mask().number(), element, vector: span(vector)?, to_memory, uses })
}

fn bits(insn: &Instruction) -> Bits {
    use Mnemonic as M;
    let count = match insn.mnemonic() {
        M::Kmovb | M::Kxnorb => 8,
        M::Kmovw | M::Kxnorw => 16,
        M::Kmovd | M::Kxnord => 32,
        M::Kmovq | M::Kxnorq => 64,
        _ => return Bits::Unknown,
    };
    let from = insn.op1_register();
    if insn.op_count() == 3 {
        return if from == insn.op2_register() { Bits::Ones(count) } else { Bits::Unknown };
    }
    match insn.op1_kind() {
        OpKind::Register if from.is_k() => Bits::Mask(from.number(), count),
        OpKind::Register if from.is_gpr() => Bits::General(from.full_register().number(), count),
        _ => Bits::Unknown,
    }
}

fn span(register: Register) -> Option<Span> {
    if matches!(register, Register::AH | Register::CH | Register::DH | Register::BH) {
        let start = register.full_register().number() * 8 + 1;
        return Some(start..start + 1);
    }
    let start = if register.is_gpr() {
        register.full_register().number() * 8
    } else if register.is_vector_register() {
        VECTORS + register.number() * VECTOR
    } else {
        return None;
    };
    Some(start..start + register.size())
}

fn moved(insn: &Instruction) -> Option<Moved> {
    use Mnemonic as M;
    if insn.op_mask() != Register::None {
        return None;
    }
    let part = |number: u32| match insn.op_kind(number) {
        OpKind::Register => span(insn.op_register(number)).map(Some),
        OpKind::Memory => Some(None),
        _ => None,
    };
    let of_two = || if insn.op_count() == 2 { Some(Moved { from: part(1)?, to: part(0)? }) } else { None };
    let first = |span: &Option<Span>, size: usize| span.clone().map(|span| span.start..span.end.min(span.start + size));
    let cut = |moved: Moved, size: usize| Moved { from: first(&moved.from, size), to: first(&moved.to, size) };
    match insn.mnemonic() {
        M::Movsb | M::Movsw | M::Movsq => Some(Moved { from: None, to: None }),
        M::Movsd if insn.is_string_instruction() => Some(Moved { from: None, to: None }),
        M::Push => part(0).flatten().map(|from| Moved { from: Some(from), to: None }),
        M::Pop => part(0).flatten().map(|to| Moved { from: None, to: Some(to) }),
        M::Mov | M::Movzx | M::Movnti | M::Movaps | M::Movups | M::Movapd | M::Movupd | M::Movdqa | M::Movdqu => {
            of_two()
        }
        M::Lddqu | M::Movntdq | M::Movntps | M::Movntpd | M::Movntdqa => of_two(),
        M::Vmovaps | M::Vmovups | M::Vmovapd | M::Vmovupd | M::Vmovdqa | M::Vmovdqu | M::Vlddqu => of_two(),
        M::Vmovdqa32 | M::Vmovdqa64 | M::Vmovdqu8 | M::Vmovdqu16 | M::Vmovdqu32 | M::Vmovdqu64 => of_two(),
        M::Vmovntdq | M::Vmovntps | M::Vmovntpd | M::Vmovntdqa => of_two(),
        M::Movd | M::Vmovd => of_two().map(|moved| cut(moved, 4)),
        M::Movq | M::Vmovq => of_two().map(|moved| cut(moved, 8)),
        // Between two registers they leave a part of the old value.
        M::Movss | M::Vmovss => of_two().filter(|two| two.from.is_none() || two.to.is_none()).map(|two| cut(two, 4)),
        M::Movsd | M::Vmovsd => of_two().filter(|two| two.from.is_none() || two.to.is_none()).map(|two| cut(two, 8)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use iced_x86::IcedError;
    use iced_x86::code_asm::{
        CodeAssembler, byte_ptr, dword_ptr, eax, edx, k1, k2, k3, k4, qword_ptr, rax, rcx, rdx, xmm0, xmm1,
        xmmword_ptr, zmm0, zmmword_ptr,
    };

    use super::*;

    fn ranges(code: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Vec<(u64, u64, bool, bool)> {
        let mut a = CodeAssembler::new(64).unwrap();
        code(&mut a).unwrap();
        let bytes = a.assemble(0x1000).unwrap();
        let one = Running::new(&bytes, 0x1000, &mut InstructionInfoFactory::new()).unwrap();
        // rax 0, rcx 0x100, rdx 0x200 and so on.
        let registers = std::array::from_fn(|number| number as u64 * 0x100);
        one.ranges(&registers).into_iter().map(|one| (one.start, one.size, one.read, one.write)).collect()
    }

    #[test]
    fn what_an_instruction_uses() {
        assert_eq!(ranges(|a| a.mov(eax, dword_ptr(rcx + rdx * 2 + 8))), [(0x508, 4, true, false)]);
        assert_eq!(ranges(|a| a.add(qword_ptr(rdx), rax)), [(0x200, 8, true, true)]);
        assert_eq!(ranges(|a| a.movups(xmmword_ptr(rcx), xmm0)), [(0x100, 16, false, true)]);
        assert_eq!(ranges(|a| a.lea(rax, qword_ptr(rcx))), []);
        assert_eq!(ranges(|a| a.push(rax)), [(0x3f8, 8, false, true)]);
        // The start of the thread's own data is not known.
        assert_eq!(ranges(|a| a.mov(edx, dword_ptr(rcx).fs())), []);
        assert_eq!(ranges(|a| a.movsb()), [(0x600, 1, true, false), (0x700, 1, false, true)]);
        // rcx turns at once.
        assert_eq!(ranges(|a| a.rep().movsd()), [(0x600, 0x400, true, false), (0x700, 0x400, false, true)]);
    }

    fn flow(code: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> (Option<Moved>, Vec<Span>, Vec<Span>) {
        let mut a = CodeAssembler::new(64).unwrap();
        code(&mut a).unwrap();
        let bytes = a.assemble(0x1000).unwrap();
        let one = Running::new(&bytes, 0x1000, &mut InstructionInfoFactory::new()).unwrap();
        (one.moved, one.uses, one.changes)
    }

    #[test]
    fn what_a_mask_leaves_out() {
        let one = |code: &dyn Fn(&mut CodeAssembler) -> Result<(), IcedError>| {
            let mut a = CodeAssembler::new(64).unwrap();
            code(&mut a).unwrap();
            Running::new(&a.assemble(0x1000).unwrap(), 0x1000, &mut InstructionInfoFactory::new()).unwrap()
        };
        let registers = std::array::from_fn(|number| number as u64 * 0x100);
        let parts = |code: &dyn Fn(&mut CodeAssembler) -> Result<(), IcedError>, mask| {
            let one = one(code);
            let masked = one.masked.as_ref().unwrap();
            (masked.by, masked.to_memory, one.masked_parts(masked, &registers, mask))
        };
        let bytes = parts(&|a| a.vmovdqu8(zmmword_ptr(rcx + 8).k1(), zmm0), 0xf0f);
        assert_eq!(bytes, (1, true, vec![(0, 4, 0x108), (8, 4, 0x110)]));
        // Bits past the last element say nothing.
        let words = parts(&|a| a.vmovdqu32(xmm1.k2().z(), xmmword_ptr(rdx)), 0xfe);
        assert_eq!(words, (2, false, vec![(4, 12, 0x204)]));
        assert_eq!(one(&|a| a.vmovdqu8(zmm0.k1(), zmmword_ptr(rcx))).masked, None);

        let mut masks = [None; 8];
        let mut set = |code: &dyn Fn(&mut CodeAssembler) -> Result<(), IcedError>| {
            let new: Vec<_> = one(code).new_masks(&registers, &masks).collect();
            new.iter().for_each(|&(number, value)| masks[number] = value);
            new
        };
        assert_eq!(set(&|a| a.kmovq(k1, rcx)), [(1, Some(0x100))]);
        assert_eq!(set(&|a| a.kmovb(k2, edx)), [(2, Some(0))]);
        assert_eq!(set(&|a| a.kmovq(k3, k1)), [(3, Some(0x100))]);
        assert_eq!(set(&|a| a.kxnorw(k4, k4, k4)), [(4, Some(0xffff))]);
        assert_eq!(set(&|a| a.kshiftrq(k3, k1, 1)), [(3, None)]);
        assert_eq!(set(&|a| a.vpcmpeqb(k1, zmm0, zmm0)), [(1, None)]);
        assert_eq!(set(&|a| a.vmovdqu8(zmmword_ptr(rcx).k1(), zmm0)), []);
    }

    #[test]
    fn a_value_that_only_moves() {
        const RAX: Span = 0..8;
        const RCX: Span = 8..16;
        let to = |span: Span| Some(Moved { from: None, to: Some(span) });
        assert_eq!(flow(|a| a.mov(eax, dword_ptr(rcx))), (to(0..4), vec![RCX], vec![RAX]));
        assert_eq!(flow(|a| a.movzx(eax, byte_ptr(rcx))), (to(0..4), vec![RCX], vec![RAX]));
        let (moved, uses, _) = flow(|a| a.mov(qword_ptr(rcx), rdx));
        assert_eq!((moved, uses), (Some(Moved { from: Some(16..24), to: None }), vec![RCX]));
        let (moved, uses, _) = flow(|a| a.movups(xmm1, xmm0));
        assert_eq!((moved, uses), (Some(Moved { from: Some(128..144), to: Some(192..208) }), vec![]));
        // A constant, a sum and an address are new values.
        for one in [flow(|a| a.mov(eax, 1)), flow(|a| a.add(eax, edx)), flow(|a| a.lea(rax, qword_ptr(rdx)))] {
            assert_eq!(one.0, None);
        }
        assert_eq!(flow(|a| a.add(eax, edx)).1, [0..4, 16..20]);
        // It uses the count and the two addresses.
        assert_eq!(flow(|a| a.rep().movsb()).1.len(), 3);
    }
}
