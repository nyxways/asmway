//! The memory that an instruction uses in a run, from the registers before it.

use iced_x86::{
    Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, Register, UsedMemory,
};

/// The most bytes of an instruction.
pub(crate) const LONGEST: usize = 15;

/// What is known of an instruction without the registers.
pub(crate) struct Running {
    instruction: Instruction,
    used: Vec<UsedMemory>,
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
        let used = factory.info(&instruction).used_memory().to_vec();
        (!instruction.is_invalid()).then_some(Self { instruction, used })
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
        if let Some((size, read, write)) = self.element().filter(|_| self.repeats()) {
            let size = size.saturating_mul(rcx);
            let from = read.then_some(Range { start: rsi, size, read: true, write: false, around: false });
            let to = write.then_some(Range { start: rdi, size, read: false, write: true, around: false });
            return from.into_iter().chain(to).collect();
        }
        let value = |register: Register| match register {
            Register::CS | Register::DS | Register::ES | Register::SS => Some(0),
            _ if register.is_gpr() => {
                let value = *registers.get(register.full_register().number())?;
                Some(if register.is_gpr32() { value & u64::from(u32::MAX) } else { value })
            }
            _ => None,
        };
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

#[cfg(test)]
mod tests {
    use iced_x86::IcedError;
    use iced_x86::code_asm::{CodeAssembler, dword_ptr, eax, edx, qword_ptr, rax, rcx, rdx, xmm0, xmmword_ptr};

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
        // rcx turns at once.
        assert_eq!(ranges(|a| a.rep().movsd()), [(0x600, 0x400, true, false), (0x700, 0x400, false, true)]);
    }
}
