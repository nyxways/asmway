//! The unwind data of x86-64 ELF files, `.eh_frame`.
//!
//! The format: the "DWARF Extensions" of the Linux Standard Base, and the register numbers of the System V ABI for AMD64.

use addr2line::gimli::{
    BaseAddresses, CfaRule, CieOrFde, EhFrame, EhFrameOffset, Encoding, EndianSlice, EvaluationResult, Format,
    LittleEndian, Register, RegisterRule, UnwindContext, UnwindExpression, UnwindSection, Value,
};
use object::{Architecture, BinaryFormat, Object, ObjectSection};

use super::unwind::{RSP, State};

/// `model::Reg` by the number that DWARF gives a register.
const REGISTERS: [usize; 16] = [0, 2, 1, 3, 6, 7, 5, 4, 8, 9, 10, 11, 12, 13, 14, 15];
const RETURN_ADDRESS: u16 = 16;
/// Operations of one expression. More are damage.
const MAX_OPERATIONS: u32 = 1000;

type Section<'a> = EhFrame<EndianSlice<'a, LittleEndian>>;

#[derive(Debug, Clone)]
pub(super) struct Frames {
    bytes: Vec<u8>,
    bases: BaseAddresses,
    /// Sorted.
    entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    start: u64,
    end: u64,
    /// Of its data in `bytes`.
    data: usize,
}

impl Frames {
    /// `None` when it is no ELF file for x86-64 with unwind data.
    pub(super) fn read(file: &[u8]) -> Option<Self> {
        let object = object::File::parse(file).ok()?;
        if object.format() != BinaryFormat::Elf || object.architecture() != Architecture::X86_64 {
            return None;
        }
        let section = object.section_by_name(".eh_frame")?;
        let mut bases = BaseAddresses::default().set_eh_frame(section.address());
        if let Some(text) = object.section_by_name(".text") {
            bases = bases.set_text(text.address());
        }
        Some(Self::new(section.data().ok()?.to_vec(), bases))
    }

    fn new(bytes: Vec<u8>, bases: BaseAddresses) -> Self {
        let section = EhFrame::new(&bytes, LittleEndian);
        let mut found = Vec::new();
        let mut entries = section.entries(&bases);
        while let Ok(Some(entry)) = entries.next() {
            let CieOrFde::Fde(partial) = entry else { continue };
            let Ok(entry) = partial.parse(Section::cie_from_offset) else { continue };
            let start = entry.initial_address();
            found.push(Entry { start, end: start.saturating_add(entry.len()), data: entry.offset() });
        }
        found.sort_unstable();
        Self { bytes, bases, entries: found }
    }

    /// Goes from a function to its caller. `offset` is the place in the file's own addresses. An address of 0 says that
    /// nothing called it.
    pub(super) fn step(&self, state: &mut State, offset: u64) -> Option<()> {
        // A call can be the last instruction of a function, and then the return address is in the next one.
        let at = if state.exact { offset } else { offset.checked_sub(1)? };
        let entry = self.entries.partition_point(|e| e.start <= at).checked_sub(1).and_then(|i| self.entries.get(i))?;
        if at >= entry.end {
            return None;
        }
        let section = EhFrame::new(&self.bytes, LittleEndian);
        let entry = section.fde_from_offset(&self.bases, EhFrameOffset(entry.data), Section::cie_from_offset).ok()?;
        let mut context = UnwindContext::new();
        let row = entry.unwind_info_for_address(&section, &self.bases, &mut context, at).ok()?;
        let encoding = Encoding { address_size: 8, format: Format::Dwarf32, version: entry.cie().version().into() };

        let frame = match row.cfa() {
            CfaRule::RegisterAndOffset { register, offset } => value(state, *register)?.wrapping_add_signed(*offset),
            CfaRule::Expression(expression) => evaluate(&section, encoding, expression, state, None)?,
        };
        let before = *state;
        state.set(RSP, frame);
        state.address = 0;
        for (register, rule) in row.registers() {
            let value = match rule {
                RegisterRule::Undefined => 0,
                RegisterRule::Offset(offset) => before.read(frame.wrapping_add_signed(*offset))?,
                RegisterRule::ValOffset(offset) => frame.wrapping_add_signed(*offset),
                RegisterRule::Register(other) => value(&before, *other)?,
                RegisterRule::Expression(expression) => {
                    before.read(evaluate(&section, encoding, expression, &before, Some(frame))?)?
                }
                RegisterRule::ValExpression(expression) => {
                    evaluate(&section, encoding, expression, &before, Some(frame))?
                }
                RegisterRule::Constant(value) => *value,
                _ => continue,
            };
            if register.0 == RETURN_ADDRESS {
                state.address = value;
            } else if let Some(&number) = REGISTERS.get(usize::from(register.0)) {
                state.set(number, value);
            }
        }
        state.exact = entry.is_signal_trampoline();
        Some(())
    }
}

fn value(state: &State, register: Register) -> Option<u64> {
    if register.0 == RETURN_ADDRESS {
        return Some(state.address);
    }
    REGISTERS.get(usize::from(register.0)).map(|&number| state.register(number))
}

fn evaluate(
    section: &Section,
    encoding: Encoding,
    expression: &UnwindExpression<usize>,
    state: &State,
    first: Option<u64>,
) -> Option<u64> {
    let mut evaluation = expression.get(section).ok()?.evaluation(encoding);
    evaluation.set_max_iterations(MAX_OPERATIONS);
    if let Some(first) = first {
        evaluation.set_initial_value(first);
    }
    let mut result = evaluation.evaluate().ok()?;
    loop {
        result = match result {
            EvaluationResult::Complete => break,
            EvaluationResult::RequiresRegister { register, .. } => {
                evaluation.resume_with_register(Value::Generic(value(state, register)?)).ok()?
            }
            EvaluationResult::RequiresMemory { address, size: 8, .. } => {
                evaluation.resume_with_memory(Value::Generic(state.read(address)?)).ok()?
            }
            _ => return None,
        };
    }
    evaluation.value_result()?.to_u64(u64::MAX).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: u64 = 0x1000;
    const STACK: u64 = 0x7000;

    /// One CIE, and an FDE for 16 bytes from `TEXT` on for each list of instructions. Addresses are absolute.
    fn frames(augmentation: &str, codes: &[&[u8]]) -> Frames {
        let mut bytes = Vec::new();
        let mut entry = |mut body: Vec<u8>| {
            body.resize(body.len().next_multiple_of(8) + 4, 0);
            bytes.extend((body.len() as u32).to_le_bytes());
            bytes.extend(body);
            bytes.len()
        };
        let mut cie = vec![0, 0, 0, 0, 1];
        cie.extend(augmentation.bytes());
        // Its end, steps of 1 and -8, and the return address in 16.
        cie.extend([0, 1, 0x78, 16]);
        // The frame is at rsp + 8, and the return address below it.
        cie.extend([0x0c, 7, 8, 0x90, 1]);
        let mut at = entry(cie);
        for (index, code) in codes.iter().enumerate() {
            let mut fde = (at as u32 + 4).to_le_bytes().to_vec();
            fde.extend((TEXT + index as u64 * 16).to_le_bytes());
            fde.extend(16u64.to_le_bytes());
            fde.extend(*code);
            at = entry(fde);
        }
        Frames::new(bytes, BaseAddresses::default())
    }

    fn state(stack: &[u8]) -> State<'_> {
        let mut registers = [0; 16];
        registers[RSP] = STACK;
        State { address: TEXT, registers, stack, stack_start: STACK, exact: true }
    }

    fn words(words: &[u64]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    #[test]
    fn a_push_moves_the_frame_and_saves_the_register() {
        // After 1 byte: the frame is at rsp + 16, and rbx (3) at 16 below it.
        let frames = frames("", &[&[0x41, 0x0e, 16, 0x83, 2]]);
        let stack = words(&[7, 0x1234, 9]);
        let mut entered = state(&stack);
        frames.step(&mut entered, TEXT).unwrap();
        assert_eq!((entered.address, entered.registers[RSP], entered.registers[3]), (7, STACK + 8, 0));
        let mut pushed = state(&stack);
        frames.step(&mut pushed, TEXT + 1).unwrap();
        assert_eq!((pushed.address, pushed.registers[RSP], pushed.registers[3]), (0x1234, STACK + 16, 7));
        assert!(!pushed.exact);
    }

    #[test]
    fn the_registers_of_dwarf_are_mapped() {
        // rdx is 1 there and 2 here; rsi is 4 and 6.
        let frames = frames("", &[&[0x0e, 32, 0x81, 2, 0x84, 3]]);
        let stack = words(&[1, 2, 3, 4]);
        let mut state = state(&stack);
        frames.step(&mut state, TEXT).unwrap();
        assert_eq!((state.address, state.registers[2], state.registers[6]), (4, 3, 2));
    }

    #[test]
    fn a_return_address_after_the_last_call_is_of_its_function() {
        // The second function keeps 8 bytes more.
        let frames = frames("", &[&[], &[0x0e, 16]]);
        let stack = words(&[0x11, 0x22]);
        let mut returned = state(&stack);
        returned.exact = false;
        frames.step(&mut returned, TEXT + 16).unwrap();
        assert_eq!(returned.address, 0x11);
        let mut stopped = state(&stack);
        frames.step(&mut stopped, TEXT + 16).unwrap();
        assert_eq!(stopped.address, 0x22);
    }

    #[test]
    fn a_stub_gives_its_frame_as_an_expression() {
        // As in `.plt`: rsp + 8 + ((rip & 15) >= 11) * 8.
        let code = [0x0f, 11, 0x77, 8, 0x80, 0, 0x3f, 0x1a, 0x3b, 0x2a, 0x33, 0x24, 0x22];
        let frames = frames("", &[&code]);
        let stack = words(&[0x11, 0x22]);
        for (offset, caller) in [(0, 0x11), (10, 0x11), (11, 0x22)] {
            let mut state = state(&stack);
            state.address = 0x5500_0000 + offset;
            frames.step(&mut state, TEXT + offset).unwrap();
            assert_eq!(state.address, caller, "at {offset}");
        }
    }

    #[test]
    fn the_start_of_a_thread_has_no_caller() {
        let frames = frames("", &[&[0x07, 16]]);
        let stack = words(&[0x11]);
        let mut state = state(&stack);
        frames.step(&mut state, TEXT).unwrap();
        assert_eq!(state.address, 0);
    }

    #[test]
    fn what_has_no_data_or_no_stack_ends_the_path() {
        let frames = frames("", &[&[]]);
        let stack = words(&[0x11]);
        assert!(frames.step(&mut state(&stack), TEXT - 1).is_none());
        assert!(frames.step(&mut state(&stack), TEXT + 16).is_none());
        assert!(frames.step(&mut state(&[]), TEXT).is_none());
        assert!(Frames::read(b"\x7fELF").is_none());
        // An expression that never ends: skip -3.
        let endless = self::frames("", &[&[0x0f, 3, 0x2f, 0xfd, 0xff]]);
        assert!(endless.step(&mut state(&stack), TEXT).is_none());
    }

    #[test]
    fn damage_is_borne() {
        let whole = frames("", &[&[0x41, 0x0e, 16, 0x83, 2], &[0x0f, 2, 0x77, 8]]);
        let stack = words(&[1, 2, 3]);
        for at in 0..whole.bytes.len() {
            for bit in 0..8 {
                let mut bytes = whole.bytes.clone();
                bytes[at] ^= 1 << bit;
                let damaged = Frames::new(bytes, BaseAddresses::default());
                for offset in [0, 1, 16, 31] {
                    damaged.step(&mut state(&stack), TEXT + offset);
                }
            }
        }
    }
}
