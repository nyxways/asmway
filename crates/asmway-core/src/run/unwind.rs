//! The calls that a stopped thread is in, from a copy of its stack and the unwind data of x86-64 PE and ELF files.
//!
//! The format of PE: https://learn.microsoft.com/cpp/build/exception-handling-x64.

use std::collections::BTreeMap;

use iced_x86::{Decoder, DecoderOptions, FlowControl, Instruction, Mnemonic, OpKind, Register};

use super::frames::Frames;
use crate::load::pe::unwind_data;
use crate::model::{Image, Segment};

pub(super) const RSP: usize = 4;
const RBP: usize = 5;
/// Parts of one function that lead to each other. More are damage.
const MAX_CHAIN: usize = 32;
const CHAINED: u8 = 4;
/// The operation of unwind data that takes the stack pointer back from the frame pointer.
const SET_FRAME: u8 = 3;

/// A thread at the moment it was stopped.
#[derive(Debug, Clone, Copy)]
pub struct Thread<'a> {
    pub address: u64,
    /// By number, as `model::Reg`.
    pub registers: [u64; 16],
    /// The memory from the stack pointer on.
    pub stack: &'a [u8],
}

/// A place in a module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct At {
    /// As `Unwinder::add` gave it.
    pub module: usize,
    /// From the start of the module. Of a caller, it is in the call instruction.
    pub offset: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Path {
    /// The place where the thread was first, then its callers.
    pub places: Vec<At>,
    /// It goes back to the start of the thread.
    pub whole: bool,
    /// Where the last of them goes back to when that is in no module, as in code that was made while it ran.
    pub beyond: Option<u64>,
}

/// The unwind data of one file.
#[derive(Debug, Clone)]
pub struct Table(Kind);

#[derive(Debug, Clone)]
enum Kind {
    Pe(Box<Exceptions>),
    Elf(Frames),
    Interpreter(u64),
}

/// That of a PE file.
#[derive(Debug, Clone, Default)]
struct Exceptions {
    /// Loaded at 0.
    image: Image,
    entries: Vec<Entry>,
}

/// A part of a function.
#[derive(Debug, Clone, Copy)]
struct Entry {
    start: u32,
    end: u32,
    data: u32,
}

/// The code of an instruction that takes `bytes` of the stack.
fn alloc(after: u8, bytes: u32) -> Option<Vec<u8>> {
    if bytes == 0 || !bytes.is_multiple_of(8) {
        return None;
    }
    if let Ok(small) = u8::try_from((bytes - 8) / 8)
        && small < 16
    {
        return Some(vec![after, small << 4 | 2]);
    }
    let [low, high] = u16::try_from(bytes / 8).ok()?.to_le_bytes();
    Some(vec![after, 1, low, high])
}

#[derive(Debug, Clone, Copy)]
pub(super) struct State<'a> {
    pub(super) address: u64,
    pub(super) registers: [u64; 16],
    pub(super) stack: &'a [u8],
    /// The address of the first byte of `stack`.
    pub(super) stack_start: u64,
    /// The thread was stopped at the address, by us or by a signal. Otherwise a call returns to it.
    pub(super) exact: bool,
}

impl State<'_> {
    pub(super) fn read(&self, address: u64) -> Option<u64> {
        let at = usize::try_from(address.checked_sub(self.stack_start)?).ok()?;
        self.stack.get(at..)?.first_chunk().map(|bytes| u64::from_le_bytes(*bytes))
    }

    pub(super) fn register(&self, number: usize) -> u64 {
        self.registers.get(number).copied().unwrap_or_default()
    }

    pub(super) fn set(&mut self, number: usize, value: u64) {
        if let Some(register) = self.registers.get_mut(number) {
            *register = value;
        }
    }

    fn pop(&mut self) -> Option<u64> {
        let top = self.register(RSP);
        let value = self.read(top)?;
        self.set(RSP, top.wrapping_add(8));
        Some(value)
    }

    fn drop_bytes(&mut self, count: u64) {
        self.set(RSP, self.register(RSP).wrapping_add(count));
    }

    fn return_from(&mut self) -> Option<()> {
        self.address = self.pop()?;
        Some(())
    }
}

impl Table {
    /// The table of one function of code that was made while the program ran and has no unwind data in a file, from
    /// its bytes: what its first instructions do to the stack. The function is taken to start at offset 0.
    #[must_use]
    pub fn of_prologue(code: &[u8]) -> Self {
        Self(Kind::Pe(Box::new(Exceptions::with(code, Prologue::of(code, false)))))
    }

    /// As `of_prologue`, where a check of what it was called with stands before the frame is set up.
    #[must_use]
    pub fn after_entry(code: &[u8]) -> Self {
        Self(Kind::Pe(Box::new(Exceptions::with(code, Prologue::of(code, true)))))
    }

    /// A method that was compiled again while it ran and goes on in the middle of a loop (on-stack replacement), from
    /// its bytes and those of the code that it took over. Its frame lies on the one of that code, with a slot of 8 bytes
    /// between them where a return address would be, and is left with both.
    #[must_use]
    pub fn replacing(code: &[u8], replaced: &[u8]) -> Self {
        let mut own = Prologue::of(code, false);
        let mut below = Prologue::of(replaced, false);
        // Its frame pointer is gone: the new code uses the register for something else, so only sizes count.
        below.steps.retain(|(_, step)| step.get(1).is_none_or(|code| code & 15 != SET_FRAME));
        for (after, step) in &mut below.steps {
            // All of it was done before the first instruction of the new code.
            *after = 0;
            if let Some(first) = step.first_mut() {
                *first = 0;
            }
        }
        below.steps.extend(alloc(0, 8).map(|step| (0, step)));
        below.steps.append(&mut own.steps);
        own.steps = below.steps;
        Self(Kind::Pe(Box::new(Exceptions::with(code, own))))
    }

    /// The interpreter of HotSpot, whose frames hang on `rbp`: the caller's `rbp` and the return address above it, and
    /// below it the stack pointer of the caller and, `below` bytes down, where in the bytecode it was: 64 since Java 9
    /// and 56 before. A place in it has that address as its offset.
    #[must_use]
    pub fn interpreter(below: u64) -> Self {
        Self(Kind::Interpreter(below))
    }

    /// `None` when it is no PE or ELF file for x86-64 with unwind data.
    #[must_use]
    pub fn read(file: &[u8]) -> Option<Self> {
        Exceptions::read(file).map(Box::new).map(Kind::Pe).or_else(|| Frames::read(file).map(Kind::Elf)).map(Self)
    }

    /// Goes from a function to its caller. `innermost`: the thread was stopped in it, so it can be anywhere in it.
    fn step(&self, state: &mut State, offset: u64, innermost: bool) -> Option<()> {
        match &self.0 {
            Kind::Pe(table) => table.step(state, u32::try_from(offset).ok()?, innermost),
            Kind::Elf(table) => table.step(state, offset),
            Kind::Interpreter(_) => {
                let rbp = state.register(RBP);
                let (saved, back) = (state.read(rbp)?, state.read(rbp.wrapping_add(8))?);
                let caller = state.read(rbp.wrapping_sub(8))?;
                state.set(RSP, caller);
                state.set(RBP, saved);
                state.address = back;
                Some(())
            }
        }
    }
}

/// Instructions at the start of a function that are looked at.
const PROLOGUE: usize = 32;

/// What the first instructions of a function do to the stack.
struct Prologue {
    /// The codes of each instruction, with the offset after it.
    steps: Vec<(u8, Vec<u8>)>,
    /// The register of the frame pointer and its distance from the stack pointer, as unwind data has them.
    frame: u8,
    /// Bytes of the instructions that have codes.
    size: u8,
}

impl Prologue {
    fn of(code: &[u8], entry: bool) -> Self {
        let mut steps: Vec<(u8, Vec<u8>)> = Vec::new();
        let mut frame = 0;
        let mut size = 0;
        let mut decoder = Decoder::new(64, code, DecoderOptions::NONE);
        let mut insn = Instruction::default();
        for _ in 0..PROLOGUE {
            if !decoder.can_decode() {
                break;
            }
            decoder.decode_out(&mut insn);
            let Ok(after) = u8::try_from(decoder.position()) else { break };
            let to = insn.op0_register();
            let of_rsp = insn.memory_base() == Register::RSP && insn.memory_index() == Register::None;
            match insn.mnemonic() {
                Mnemonic::Push if to.is_gpr64() => {
                    steps.push((after, vec![after, (to.number() as u8) << 4]));
                    size = after;
                }
                Mnemonic::Sub if to == Register::RSP && insn.op1_kind() != OpKind::Register => {
                    let Ok(bytes) = u32::try_from(insn.immediate(1)) else { break };
                    let Some(code) = alloc(after, bytes) else { break };
                    steps.push((after, code));
                    size = after;
                }
                // HotSpot takes the frame first and saves `rbp` into it.
                Mnemonic::Mov
                    if insn.op0_kind() == OpKind::Memory && of_rsp && insn.op1_register() == Register::RBP =>
                {
                    let at = insn.memory_displacement64();
                    let slot = u16::try_from(at / 8).ok().filter(|_| at % 8 == 0);
                    if let Some(slot) = slot {
                        let [low, high] = slot.to_le_bytes();
                        steps.push((after, vec![after, (Register::RBP.number() as u8) << 4 | 4, low, high]));
                        size = after;
                    }
                }
                Mnemonic::Lea | Mnemonic::Mov
                    if to == Register::RBP
                        && (insn.mnemonic() == Mnemonic::Lea && of_rsp || insn.op1_register() == Register::RSP) =>
                {
                    let offset = if insn.mnemonic() == Mnemonic::Lea { insn.memory_displacement64() } else { 0 };
                    // The data can say multiples of 16 up to 240. Without it the stack pointer is followed.
                    if offset % 16 == 0 && offset <= 240 {
                        frame = Register::RBP.number() as u8 | (offset as u8 / 16) << 4;
                        steps.push((after, vec![after, 3]));
                        size = after;
                    }
                }
                // Those that fill the frame and leave the stack pointer as it is.
                Mnemonic::Mov
                | Mnemonic::Xor
                | Mnemonic::Lea
                | Mnemonic::Test
                | Mnemonic::Vzeroupper
                | Mnemonic::Vxorps
                | Mnemonic::Xorps
                | Mnemonic::Vmovaps
                | Mnemonic::Vmovapd
                | Mnemonic::Vmovdqa
                | Mnemonic::Vmovdqu
                | Mnemonic::Vmovups
                | Mnemonic::Movaps
                | Mnemonic::Movups
                | Mnemonic::Nop
                    if to != Register::RSP && to != Register::RBP => {}
                _ if entry && steps.is_empty() => {}
                _ => break,
            }
        }
        Self { steps, frame, size }
    }
}

impl Exceptions {
    /// Unwind data as a PE file has it, for one function at 0 whose frame is set up as `prologue` says.
    fn with(code: &[u8], prologue: Prologue) -> Self {
        let Prologue { steps, frame, size } = prologue;
        let codes: Vec<u8> = steps.into_iter().rev().flat_map(|(_, code)| code).collect();
        let data = code.len().next_multiple_of(4);
        let mut bytes = code.to_vec();
        bytes.resize(data, 0);
        bytes.extend([1, size, (codes.len() / 2) as u8, frame]);
        bytes.extend(codes);
        let image = Image {
            segments: vec![Segment { address: 0, bytes, executable: true, writable: false }],
            ..Image::default()
        };
        let entry = Entry { start: 0, end: code.len() as u32, data: data as u32 };
        Self { image, entries: vec![entry] }
    }

    fn read(file: &[u8]) -> Option<Self> {
        let (segments, entries) = unwind_data(file)?;
        let entries = entries.into_iter().map(|[start, end, data]| Entry { start, end, data }).collect();
        Some(Self { image: Image { segments, ..Image::default() }, entries })
    }

    fn entry(&self, offset: u32) -> Option<Entry> {
        let at = self.entries.partition_point(|e| e.start <= offset).checked_sub(1)?;
        self.entries.get(at).copied().filter(|e| offset < e.end)
    }

    fn bytes<const N: usize>(&self, offset: u32) -> Option<[u8; N]> {
        self.image.read(offset.into(), N)?.first_chunk().copied()
    }

    /// An odd value is the place of another entry whose data counts.
    fn data(&self, entry: Entry) -> Option<u32> {
        let mut data = entry.data;
        for _ in 0..MAX_CHAIN {
            if data & 1 == 0 {
                return Some(data);
            }
            data = u32::from_le_bytes(self.bytes(data.checked_add(7)?)?);
        }
        None
    }

    /// The entry that this unwind data goes on with.
    fn chained(&self, data: u32) -> Option<Entry> {
        let [flags, _, count, _] = self.bytes(data)?;
        if (flags >> 3) & CHAINED == 0 {
            return None;
        }
        let at = data.checked_add(4 + u32::from(count).next_multiple_of(2) * 2)?;
        let number = |at: u32| Some(u32::from_le_bytes(self.bytes(at)?));
        Some(Entry { start: number(at)?, end: number(at.checked_add(4)?)?, data: number(at.checked_add(8)?)? })
    }

    /// Where the function begins that the entry is a part of.
    fn function(&self, mut entry: Entry) -> u32 {
        for _ in 0..MAX_CHAIN {
            let Some(next) = self.data(entry).and_then(|data| self.chained(data)) else { break };
            entry = next;
        }
        entry.start
    }

    fn step(&self, state: &mut State, offset: u32, innermost: bool) -> Option<()> {
        // A function without an entry calls nothing and leaves the stack as it is.
        let Some(entry) = self.entry(offset) else { return state.return_from() };
        if innermost && let Some(after) = self.epilog(entry, offset, state) {
            *state = after;
            return Some(());
        }
        let mut data = self.data(entry)?;
        let mut done = offset - entry.start;
        for _ in 0..MAX_CHAIN {
            if self.undo(data, done, state)? {
                return Some(());
            }
            let Some(next) = self.chained(data) else { return state.return_from() };
            data = self.data(next)?;
            // The function had been entered in full before it got to this part.
            done = u32::MAX;
        }
        None
    }

    /// Takes back what the prolog did up to `done` bytes from its start. True when that gave the address too.
    fn undo(&self, data: u32, done: u32, state: &mut State) -> Option<bool> {
        let [_, _, count, frame] = self.bytes(data)?;
        let codes = self.image.read(u64::from(data) + 4, usize::from(count) * 2)?;
        let slot = |at: usize| Some(u16::from_le_bytes(*codes.get(at * 2..)?.first_chunk()?));
        let wide = |at: usize| Some(u64::from(slot(at)?) | u64::from(slot(at + 1)?) << 16);
        let parts = |at: usize| {
            let [offset, code] = slot(at)?.to_le_bytes();
            // The offset, the operation, its number, and how many slots it takes.
            let (operation, number) = (code & 15, code >> 4);
            let slots = match operation {
                0 | 2 | 3 | 10 => 1,
                1 if number == 0 => 2,
                1 | 5 | 9 => 3,
                4 | 6 | 8 => 2,
                _ => return None,
            };
            Some((u32::from(offset), operation, usize::from(number), slots))
        };
        let of_frame = |state: &State| state.register(usize::from(frame & 15)).wrapping_sub(u64::from(frame >> 4) * 16);

        // Registers are saved relative to where the stack pointer was after the prolog.
        let mut base = state.register(RSP);
        let mut at = 0;
        while at < count.into() {
            let (offset, operation, _, slots) = parts(at)?;
            if operation == 3 && offset <= done {
                base = of_frame(state);
            }
            at += slots;
        }

        let mut at = 0;
        while at < count.into() {
            let (offset, operation, number, slots) = parts(at)?;
            let first = at + 1;
            at += slots;
            // Those of an epilog say where one is, which its instructions say too.
            if offset > done || operation == 6 {
                continue;
            }
            match operation {
                0 => {
                    let value = state.pop()?;
                    state.set(number, value);
                }
                1 if number == 0 => state.drop_bytes(u64::from(slot(first)?) * 8),
                1 => state.drop_bytes(wide(first)?),
                2 => state.drop_bytes(number as u64 * 8 + 8),
                3 => state.set(RSP, of_frame(state)),
                4 => {
                    let value = state.read(base.wrapping_add(u64::from(slot(first)?) * 8))?;
                    state.set(number, value);
                }
                5 => {
                    let value = state.read(base.wrapping_add(wide(first)?))?;
                    state.set(number, value);
                }
                // The processor or the system put the address and the stack pointer there.
                10 => {
                    let top = state.register(RSP).wrapping_add(number as u64 * 8);
                    state.address = state.read(top)?;
                    let pointer = state.read(top.wrapping_add(24))?;
                    state.set(RSP, pointer);
                    return Some(true);
                }
                // Vector registers.
                _ => {}
            }
        }
        Some(false)
    }

    /// What is left of the function when the thread is in its last instructions, which the unwind data does not
    /// describe: an optional release of the stack, pops, and a return or a jump to another function.
    fn epilog<'a>(&self, entry: Entry, offset: u32, state: &State<'a>) -> Option<State<'a>> {
        let mut state = *state;
        let left = usize::try_from(entry.end - offset).ok()?.min(64);
        let bytes = self.image.read(offset.into(), left)?;
        let mut decoder = Decoder::with_ip(64, bytes, offset.into(), DecoderOptions::NONE);
        let mut insn = Instruction::default();
        let mut first = true;
        while decoder.can_decode() {
            decoder.decode_out(&mut insn);
            match insn.mnemonic() {
                Mnemonic::Add
                    if first && insn.op0_register() == Register::RSP && insn.op1_kind() != OpKind::Register =>
                {
                    if insn.op1_kind() == OpKind::Memory {
                        return None;
                    }
                    state.drop_bytes(insn.immediate(1));
                }
                Mnemonic::Lea if first && insn.op0_register() == Register::RSP => {
                    let base = insn.memory_base();
                    if !base.is_gpr64() || insn.memory_index() != Register::None {
                        return None;
                    }
                    let value = state.register(base.number()).wrapping_add(insn.memory_displacement64());
                    state.set(RSP, value);
                }
                Mnemonic::Pop if insn.op0_register().is_gpr64() => {
                    let value = state.pop()?;
                    state.set(insn.op0_register().number(), value);
                }
                Mnemonic::Ret => {
                    state.return_from()?;
                    if insn.op_count() == 1 {
                        state.drop_bytes(insn.immediate(0));
                    }
                    return Some(state);
                }
                Mnemonic::Jmp if self.leaves(entry, &insn) => {
                    state.return_from()?;
                    return Some(state);
                }
                _ => return None,
            }
            first = false;
        }
        None
    }

    /// Whether the jump goes to another function, or to the start of this one, and not to a part of it.
    fn leaves(&self, entry: Entry, jump: &Instruction) -> bool {
        if jump.flow_control() == FlowControl::UnconditionalBranch {
            let Ok(target) = u32::try_from(jump.near_branch_target()) else { return false };
            let function = self.function(entry);
            return target == function || self.entry(target).is_none_or(|e| self.function(e) != function);
        }
        // Compilers mark a jump through a register that leaves the function with a prefix it would not need.
        let start = u32::try_from(jump.ip()).ok().and_then(|at| self.bytes::<1>(at));
        jump.is_ip_rel_memory_operand() || start.is_some_and(|[prefix]| prefix & 0xf8 == 0x48)
    }
}

struct Module {
    number: usize,
    size: u64,
    table: Option<Table>,
}

/// The modules of a running program.
#[derive(Default)]
pub struct Unwinder {
    modules: BTreeMap<u64, Module>,
    /// Methods of a runtime, some of which are inside a module of a file.
    methods: BTreeMap<u64, Module>,
}

/// The one of `modules` that has the address, with where it starts.
fn holding(modules: &BTreeMap<u64, Module>, address: u64) -> Option<(u64, &Module)> {
    let (&base, module) = modules.range(..=address).next_back()?;
    (address - base < module.size).then_some((base, module))
}

impl Unwinder {
    /// A module that was loaded at `base`, under a number of the caller's. One without a table ends the paths that go
    /// through it.
    pub fn add(&mut self, number: usize, base: u64, size: u64, table: Option<Table>) {
        self.modules.insert(base, Module { number, size, table });
    }

    /// A method that a runtime says the place of, which places in it are counted in. Where it is inside a module that
    /// has a table, as code compiled ahead of time is, that table says how to leave it rather than its own.
    pub fn add_method(&mut self, number: usize, start: u64, size: u64, table: Option<Table>) {
        self.methods.insert(start, Module { number, size, table });
    }

    #[must_use]
    pub fn path(&self, thread: &Thread) -> Path {
        let mut state = State {
            address: thread.address,
            registers: thread.registers,
            stack: thread.stack,
            stack_start: thread.registers.get(RSP).copied().unwrap_or_default(),
            exact: true,
        };
        let mut path = Path::default();
        loop {
            let innermost = path.places.is_empty();
            let file = holding(&self.modules, state.address);
            let Some((base, module)) = holding(&self.methods, state.address).or(file) else {
                path.beyond = (!innermost).then_some(state.address);
                break;
            };
            let offset = state.address - base;
            let from_file = file.and_then(|(base, file)| Some((file.table.as_ref()?, state.address - base)));
            let leaving = from_file.or_else(|| Some((module.table.as_ref()?, offset)));
            let mut place = if innermost { offset } else { offset.saturating_sub(1) };
            if let Some(Table(Kind::Interpreter(below))) = module.table {
                place = state.read(state.register(RBP).wrapping_sub(below)).unwrap_or_default();
            }
            path.places.push(At { module: module.number, offset: place });
            let before = state.register(RSP);
            let stepped = leaving.and_then(|(table, offset)| table.step(&mut state, offset, innermost));
            // Every call puts something on the stack.
            if stepped.is_none() || state.register(RSP) <= before {
                break;
            }
            if state.address == 0 {
                path.whole = true;
                break;
            }
        }
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `inner` at 0x1000 pushes rbx and takes 0x20 bytes; `outer` at 0x1020 has rbp as its frame pointer; `leaf` at
    /// 0x1040 has no unwind data; a cold part of `inner` at 0x1050.
    fn table() -> Exceptions {
        let mut bytes = vec![0xcc; 0x200];
        let mut put = |at: usize, code: &[u8]| bytes[at..at + code.len()].copy_from_slice(code);
        // push rbx; sub rsp, 0x20; nop; add rsp, 0x20; pop rbx; ret
        put(0, &[0x53, 0x48, 0x83, 0xec, 0x20, 0x90, 0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3]);
        // push rbp; sub rsp, 0x30; lea rbp, [rsp + 0x20]; nop
        put(0x20, &[0x55, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8d, 0x6c, 0x24, 0x20, 0x90]);
        put(0x40, &[0x90, 0xc3]);
        // nop; jmp back into `inner`
        put(0x50, &[0x90, 0xe9, 0xaf, 0xff, 0xff, 0xff]);
        put(0x100, &[1, 5, 2, 0, 5, 0x32, 1, 0x30]);
        put(0x110, &[1, 10, 3, 0x25, 10, 0x03, 5, 0x52, 1, 0x50, 0, 0]);
        put(0x120, &[0x21, 0, 0, 0, 0, 0x10, 0, 0, 0x0c, 0x10, 0, 0, 0, 0x11, 0, 0]);
        let entry = |start, end, data| Entry { start, end, data };
        Exceptions {
            image: Image {
                segments: vec![Segment { address: 0x1000, bytes, executable: true, writable: false }],
                ..Image::default()
            },
            entries: vec![entry(0x1000, 0x100c, 0x1100), entry(0x1020, 0x102b, 0x1110), entry(0x1050, 0x1056, 0x1120)],
        }
    }

    const BASE: u64 = 0x7000_0000;
    const STACK: u64 = 0x10_0000;

    #[test]
    fn a_frame_that_saves_rbp_after_taking_it() {
        // sub rsp, 0x18; mov [rsp+0x10], rbp; nop
        let code = [0x48, 0x83, 0xec, 0x18, 0x48, 0x89, 0x6c, 0x24, 0x10, 0x90];
        let mut unwinder = Unwinder::default();
        unwinder.add(0, BASE, 0x1000, Some(Table::of_prologue(&code)));
        unwinder.add(1, BASE + 0x1000, 0x1000, Some(Table::interpreter(64)));
        // The frame, with the saved `rbp` in it, the return address, and what the interpreter keeps around its `rbp`.
        let words = [0, 0, STACK + 0x68, BASE + 0x1004, 0, 7, 0, 0, 0, 0, 0, 0, STACK + 0x78, 0, 1];
        let stack: Vec<u8> = words.iter().flat_map(|word: &u64| word.to_le_bytes()).collect();
        let mut registers = [0; 16];
        registers[RSP] = STACK;
        let path = unwinder.path(&Thread { address: BASE + 9, registers, stack: &stack });
        let places: Vec<_> = path.places.iter().map(|at| (at.module, at.offset)).collect();
        assert_eq!(places, [(0, 9), (1, 7)]);
    }

    #[test]
    fn a_frame_on_that_of_the_code_it_took_over() {
        // sub rsp, 0x48; mov [rsp+0x60], rbx; mov rbp, [rsp+0x50]; nop. The last is a load, not a frame pointer.
        let code = [0x48, 0x83, 0xec, 0x48, 0x48, 0x89, 0x5c, 0x24, 0x60, 0x48, 0x8b, 0x6c, 0x24, 0x50, 0x90];
        // push rbp; sub rsp, 0x20; lea rbp, [rsp+0x20]; nop
        let replaced = [0x55, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8d, 0x6c, 0x24, 0x20, 0x90];
        let mut unwinder = Unwinder::default();
        unwinder.add(0, BASE, 0x1000, Some(Table::replacing(&code, &replaced)));
        // The new frame of 9 words, the slot, the old frame of 4, the saved rbp, and the address to return to.
        let mut words = [0; 16];
        words[15] = BASE + 0x100_0000_u64;
        let stack: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut registers = [0; 16];
        registers[RSP] = STACK;
        // The new code uses rbp for something else.
        registers[RBP] = 7;
        let path = unwinder.path(&Thread { address: BASE + 14, registers, stack: &stack });
        assert_eq!(path.beyond, Some(BASE + 0x100_0000));
    }

    #[test]
    fn a_frame_from_the_first_instructions() {
        // push rsi; push rbx; sub rsp, 0x28; nop; ret
        let code = [0x56, 0x53, 0x48, 0x83, 0xec, 0x28, 0x90, 0x90, 0xc3];
        let mut unwinder = Unwinder::default();
        unwinder.add(0, BASE, code.len() as u64, Some(Table::of_prologue(&code)));
        // Five words of the frame, the two that were pushed, and the address to return to.
        let words = [0, 0, 0, 0, 0, 0xb, 0x5, BASE + 0x100_0000_u64];
        let stack: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut registers = [0; 16];
        registers[RSP] = STACK;
        let path = unwinder.path(&Thread { address: BASE + 7, registers, stack: &stack });
        assert_eq!(path.beyond, Some(BASE + 0x100_0000));
    }

    fn path(offset: u64, rbp: u64, stack: &[u64]) -> (Vec<u64>, bool) {
        let mut unwinder = Unwinder::default();
        unwinder.add(3, BASE, 0x2000, Some(Table(Kind::Pe(Box::new(table())))));
        let bytes: Vec<u8> = stack.iter().flat_map(|word| word.to_le_bytes()).collect();
        let mut registers = [0; 16];
        (registers[RSP], registers[5]) = (STACK, rbp);
        let path = unwinder.path(&Thread { address: BASE + offset, registers, stack: &bytes });
        assert!(path.places.iter().all(|at| at.module == 3));
        (path.places.iter().map(|at| at.offset).collect(), path.whole)
    }

    /// The return address of a call in `outer` whose frame ends the thread.
    const CALL: u64 = BASE + 0x102a;

    /// The stack of `outer` in its body: 0x30 bytes, rbp, and the return address 0.
    fn outer() -> Vec<u64> {
        vec![0; 8]
    }

    #[test]
    fn every_place_of_a_function_leads_to_its_caller() {
        // What `inner` has on the stack at each instruction, before the return address.
        for (offset, words) in [(0, 0), (1, 1), (5, 5), (6, 5), (0xa, 1), (0xb, 0), (0x50, 5), (0x51, 5)] {
            let mut stack = vec![7; words];
            stack.push(CALL);
            let rbp = STACK + stack.len() as u64 * 8 + 0x20;
            stack.extend(outer());
            assert_eq!(path(0x1000 + offset, rbp, &stack), (vec![0x1000 + offset, 0x1029], true), "at {offset:#x}");
        }
    }

    #[test]
    fn a_function_without_unwind_data_has_nothing_on_the_stack() {
        let mut stack = vec![CALL];
        stack.extend(outer());
        assert_eq!(path(0x1040, STACK + 0x28, &stack), (vec![0x1040, 0x1029], true));
    }

    #[test]
    fn a_path_ends_where_the_stack_or_the_modules_do() {
        assert_eq!(path(0x1005, 0, &[7; 5]), (vec![0x1005], false));
        assert_eq!(path(0x1005, 0, &[]), (vec![0x1005], false));
        assert_eq!(path(0x1040, 0, &[0x1234]), (vec![0x1040], false));
        assert_eq!(path(0x9000, 0, &[0]), (vec![], false));
        // The frame pointer points below the stack.
        assert_eq!(path(0x102a, 0, &[0; 8]), (vec![0x102a], false));
    }

    #[test]
    fn damaged_unwind_data_ends_the_path() {
        for data in [[1, 5, 200, 0], [1, 5, 1, 0]] {
            let mut table = table();
            table.image.segments[0].bytes[0x100..0x104].copy_from_slice(&data);
            // An operation that does not exist.
            table.image.segments[0].bytes[0x104..0x106].copy_from_slice(&[5, 0x3f]);
            let mut unwinder = Unwinder::default();
            unwinder.add(0, BASE, 0x2000, Some(Table(Kind::Pe(Box::new(table)))));
            let thread = Thread { address: BASE + 0x1005, registers: [STACK; 16], stack: &[0; 64] };
            assert!(!unwinder.path(&thread).whole);
        }
        assert!(Table::read(b"MZ").is_none());
    }
}
