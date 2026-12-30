//! What the stages hand to each other. A stage uses these types and no other stage's internals.

use std::collections::{BTreeMap, BTreeSet};

/// A built file, laid out as it is in memory.
///
/// An object file has no addresses, so its loader gives each section one, applies the relocations, and gives every
/// symbol from outside an address of its own past the last section. No later stage knows relocations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Image {
    pub arch: Arch,
    /// Sorted by address, without overlap.
    pub segments: Vec<Segment>,
    /// Sorted by address, one for each address.
    pub functions: Vec<Function>,
    /// Where the file wants to be loaded. 0 for an object file.
    pub base: u64,
    /// Raw symbol names of addresses that code can refer to: functions, imports, symbols from outside.
    pub names: BTreeMap<u64, String>,
    /// Instructions of an AArch64 object file that hold a part of a thread local's offset from the thread pointer, which
    /// only the linker of the program knows: the raw name of the variable and the addend, by the address of the
    /// instruction. These are no addresses.
    pub thread_offsets: BTreeMap<u64, (String, i64)>,
    /// Sorted by address, one for each address. Those of the program itself, none from outside.
    pub variables: Vec<Variable>,
    /// Where the loader or the linker puts an address: in data a whole one of 8 bytes, in code a part of an instruction.
    /// Sorted.
    pub pointers: Vec<u64>,
    /// What other files can use: the exports of a program or a library, the global symbols of an object file. Sorted.
    pub exported: Vec<u64>,
    /// What the user calls places of it.
    pub given: crate::given::Given,
    /// Made for Windows, where a call keeps other registers.
    pub windows: bool,
    /// What only a WebAssembly module has.
    pub wasm: Option<Wasm>,
    /// The operations of JVM bytecode and CIL.
    pub bytecode: Option<Bytecode>,
}

/// The methods by the address that they start at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bytecode {
    pub methods: BTreeMap<u64, crate::bytecode::Method>,
    /// The methods of a .NET assembly, by their number in its table of methods.
    pub tokens: BTreeMap<u32, u64>,
    /// The fields of the build, by their address.
    pub fields: BTreeMap<u64, Member>,
    /// The methods that give a value back and whose every caller names them: static or private ones.
    pub results: BTreeMap<u64, Member>,
    /// What a .NET assembly has of code that was compiled ahead of time.
    pub precompiled: Precompiled,
}

/// The code that was compiled into a .NET assembly ahead of time (ReadyToRun), by addresses from the start of the file
/// as it is loaded. Its runtime does not say which of its instructions came from which.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Precompiled {
    /// Where the code of a method starts, by its number. Only of methods that have no type arguments.
    pub entries: BTreeMap<u32, u32>,
    /// Offsets in the code with the offsets in the IL that they came from, by the former, by where the code starts.
    pub maps: BTreeMap<u32, Vec<(u32, u32)>>,
}

/// Who can use a field or a method beside the code of the build.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Member {
    pub private: bool,
    /// Its value is written into the code that uses it.
    pub constant: bool,
}

/// Data with a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub address: u64,
    /// `None`: the file does not say.
    pub size: Option<u64>,
    /// As in the file.
    pub name: String,
}

/// The instruction set of the code.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Arch {
    #[default]
    X86_64,
    Aarch64,
    Wasm,
    Jvm,
    Cil,
    /// The LLVM instructions of a shader, which the driver of a GPU compiles further.
    Dxil,
    /// The instructions of a shader module of Vulkan, which the driver compiles further.
    SpirV,
}

/// The instruction sets that are read in the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    X86,
    A64,
    Wasm,
    /// Operations that a loader has already split up: those of a JVM, of .NET and of shaders.
    Bytecode,
}

impl Arch {
    #[must_use]
    pub fn family(self) -> Family {
        match self {
            Self::X86_64 => Family::X86,
            Self::Aarch64 => Family::A64,
            Self::Wasm => Family::Wasm,
            Self::Jvm | Self::Cil | Self::Dxil | Self::SpirV => Family::Bytecode,
        }
    }

    /// Whether it is the code of a processor, with its registers. Other code is run or compiled further by a runtime or
    /// a driver.
    #[must_use]
    pub fn is_native(self) -> bool {
        matches!(self.family(), Family::X86 | Family::A64)
    }

    /// Whether the file names what its code reaches, such as the field that is read, in place of an address.
    #[must_use]
    pub fn is_bytecode(self) -> bool {
        self.family() == Family::Bytecode
    }

    /// Whether it is the code of a shader.
    #[must_use]
    pub fn is_shader(self) -> bool {
        matches!(self, Self::Dxil | Self::SpirV)
    }
}

/// The declarations that the code of a module refers to by index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wasm {
    /// The functions that code beside the direct calls can get to: exported ones, and those of tables.
    pub reached: BTreeSet<u64>,
    /// How many values each type takes and gives.
    pub types: Vec<Signature>,
    /// The type and the address of each function, imported ones first, as the index space has them. The code of a
    /// function is at its offset in the file; an imported one has an address past the end of the file.
    pub functions: Vec<(usize, u64)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Signature {
    pub takes: u32,
    pub gives: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub address: u64,
    pub bytes: Vec<u8>,
    pub executable: bool,
    pub writable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    pub address: u64,
    /// Where the file does not say, up to the next function or the end of the segment, so it can hold padding.
    pub size: u64,
    /// As in the file, not demangled, or what `renames` puts in its place.
    pub name: Option<String>,
}

impl Image {
    /// `None` when a part of the range is in no segment.
    #[must_use]
    pub fn read(&self, address: u64, len: usize) -> Option<&[u8]> {
        let at = self.segments.partition_point(|s| s.address <= address).checked_sub(1)?;
        let segment = self.segments.get(at)?;
        let start = usize::try_from(address - segment.address).ok()?;
        segment.bytes.get(start..start.checked_add(len)?)
    }

    #[must_use]
    pub fn name_at(&self, address: u64) -> Option<&str> {
        self.names.get(&address).map(String::as_str)
    }
}

/// A general register by a number below 64. The stack pointer is 4 and the frame pointer 5 in every instruction set.
/// x86-64: rax 0, rcx 1, rdx 2, rbx 3, rsp 4, rbp 5, rsi 6, rdi 7, r8 to r15. A part of a register (`eax`, `al`) is the
/// whole one. How the others are numbered is said in their modules, and `isa::register` gives the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Reg(pub u8);

impl Reg {
    pub const BP: Self = Self(5);
    pub const SP: Self = Self(4);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RegSet(pub u64);

impl RegSet {
    #[must_use]
    pub fn has(self, reg: Reg) -> bool {
        self.0 & (1 << (reg.0 & 63)) != 0
    }

    pub fn add(&mut self, reg: Reg) {
        self.0 |= 1 << (reg.0 & 63);
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Vector registers by number: xmm0, ymm0 and zmm0 are all 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct VecSet(pub u32);

impl VecSet {
    #[must_use]
    pub fn has(self, number: u8) -> bool {
        self.0 & (1 << (number & 31)) != 0
    }

    pub fn add(&mut self, number: u8) {
        self.0 |= 1 << (number & 31);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Insn {
    pub address: u64,
    pub len: u8,
    pub flow: Flow,
    pub facts: Facts,
}

/// Where control goes after an instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Flow {
    Next,
    /// To an instruction of the same function.
    Jump(u64),
    /// To the address or to the next instruction, both in the same function.
    Branch(u64),
    /// Through a jump table that could be read.
    Switch(Vec<u64>),
    /// A jump to another function, which is a call in tail position. `None`: through a register or memory.
    TailCall(Option<u64>),
    /// A conditional jump to another function, or on to the next instruction.
    TailBranch(u64),
    /// Goes on to the next instruction. `None`: through a register or memory that names no known address.
    Call(Option<u64>),
    /// A call to a function that never returns.
    LastCall(Option<u64>),
    Return,
    /// `ud2`, `int3`, `hlt`, or bytes that are no instruction.
    Stop,
}

impl Flow {
    /// The function that it calls or goes on to, where that is known.
    pub(crate) fn callee(&self) -> Option<u64> {
        match *self {
            Self::Call(target) | Self::LastCall(target) | Self::TailCall(target) => target,
            Self::TailBranch(target) => Some(target),
            _ => None,
        }
    }
}

/// What kind of work an instruction does, the same for its scalar and its vector form, so that a loop and its
/// vectorized form can be recognized as one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// Moves, loads, stores, extensions, broadcasts, conditional moves, and clearing a register.
    Move,
    /// `lea`, and add, sub, inc, dec, neg on integers.
    IntAdd,
    IntMul,
    IntDiv,
    /// and, or, xor, not, andn.
    Logic,
    /// Shifts and rotates.
    Shift,
    FloatAdd,
    FloatMul,
    FloatDiv,
    /// Multiply and add in one.
    FloatFused,
    /// Square root and rounding.
    FloatOther,
    /// Between integer and float, or between widths of float.
    Convert,
    /// cmp, test, min, max, set on a flag, vector compares.
    Compare,
    /// Vector shuffles, inserts, extracts, blends, packs.
    Shuffle,
    /// Jumps, calls, returns.
    Control,
    /// `rep movs`, `rep stos`.
    Block,
    /// nop, `vzeroupper`, `endbr64`.
    Nothing,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Facts {
    pub class: Class,
    /// Bytes that a packed vector instruction works on at a time: 16, 32 or 64. 0 for a scalar one, also in a
    /// vector register (`addss`).
    pub packed: u8,
    pub mem: Option<Mem>,
    /// General registers, those of the address of `mem` included.
    pub reads: RegSet,
    pub writes: RegSet,
    pub vectors_read: VecSet,
    pub vectors_written: VecSet,
    /// The general register that the instruction sets to a sum. `None` also where the sum has more parts than fit.
    pub sets: Option<Sum>,
    /// The address that a `lea` or a `mov` makes from rsp or rbp. Whether rbp holds a stack address is not known here.
    pub frame_address: Option<FrameAddress>,
    /// Adds this to the stack pointer: -8 for a push, 8 for a pop. 0 for a call, whose return undoes it.
    pub sp_change: i64,
    /// Equal for two instructions of one instruction set that do the same operation.
    pub kind: u16,
}

impl Facts {
    /// An instruction of the class that touches nothing.
    #[must_use]
    pub fn nothing(class: Class) -> Self {
        Self {
            class,
            packed: 0,
            mem: None,
            reads: RegSet::default(),
            writes: RegSet::default(),
            vectors_read: VecSet::default(),
            vectors_written: VecSet::default(),
            sets: None,
            frame_address: None,
            sp_change: 0,
            kind: 0,
        }
    }

    /// The constant that the instruction adds to a general register.
    #[must_use]
    pub fn step(&self) -> Option<Step> {
        let sum = self.sets.filter(|sum| sum.base == Some(sum.to) && sum.index.is_none() && sum.disp != 0)?;
        Some(Step { reg: sum.to, by: sum.disp })
    }
}

/// The one memory operand of an instruction. A push, a pop, `lea` and a prefetch have none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Mem {
    pub base: Option<Reg>,
    pub index: Option<Reg>,
    pub scale: u8,
    /// Without base and index, or relative to the instruction pointer, the address itself.
    pub disp: i64,
    /// In bytes.
    pub size: u16,
    pub read: bool,
    pub write: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameAddress {
    /// rsp or rbp.
    pub base: Reg,
    /// `None`: another register is added too.
    pub offset: Option<i64>,
}

/// `to = base + index * scale + disp`, of the values before the instruction. A part that is `None` is 0, so a copy has only
/// a base, a constant only `disp`, and a shift by a constant only an index. That 32-bit arithmetic wraps is not said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sum {
    /// Never the stack pointer.
    pub to: Reg,
    pub base: Option<Reg>,
    pub index: Option<Reg>,
    /// Negative where the index is subtracted.
    pub scale: i64,
    pub disp: i64,
}

impl Sum {
    /// The same sum with a register that is added once, and alone, as its base.
    #[must_use]
    pub fn based(self) -> Self {
        match self {
            Self { base: None, index, scale: 1, .. } => Self { base: index, index: None, ..self },
            _ => self,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub reg: Reg,
    pub by: i64,
}

/// A decoded function as blocks. Block 0 is the entry; blocks are sorted by address after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cfg {
    /// Sorted by address.
    pub insns: Vec<Insn>,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Into `Cfg::insns`.
    pub first: usize,
    /// One past the last.
    pub end: usize,
    /// Blocks, each once. Empty when the function ends here.
    pub next: Vec<usize>,
    pub before: Vec<usize>,
    /// Every path from here ends in `Flow::Stop` or `Flow::LastCall`: a panic or an abort.
    pub never_returns: bool,
}

impl Cfg {
    #[must_use]
    pub fn insns_of(&self, block: usize) -> &[Insn] {
        self.blocks.get(block).and_then(|b| self.insns.get(b.first..b.end)).unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loop {
    pub header: usize,
    /// Sorted, those of inner loops included.
    pub blocks: Vec<usize>,
    /// The innermost loop around this one, into the list that holds this loop.
    pub parent: Option<usize>,
    /// Blocks other than the header that are entered from outside. Not empty: the loop has several entries.
    pub other_entries: Vec<usize>,
}

/// Instructions, by their index in `Cfg::insns`, that keep a value on the stack because registers ran out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Spills {
    pub stores: BTreeSet<usize>,
    pub loads: BTreeSet<usize>,
    /// Accesses to stack memory whose address other code was given: a variable of the program, and no spill.
    pub shared: BTreeSet<usize>,
}

/// What a set of instructions does: a loop without its inner loops, or a function without its loops.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shape {
    pub insns: u32,
    /// Without `Control` and `Nothing`.
    pub classes: BTreeMap<Class, u32>,
    /// The widest packed instruction, in bytes. 0: all scalar.
    pub packed: u8,
    /// How far, in bytes, the data advances in one turn of the loop. `None`: not known, or not a loop.
    pub stride: Option<u64>,
    /// The greatest number that divides every constant step of a register in one turn; 0 without such steps. The turns
    /// of the source loop in one turn of the machine loop divide it too: what each adds comes to a multiple of them.
    pub common_step: u64,
    /// A load gets on by the same in every turn, by a number that only the running program knows.
    pub any_step: bool,
    /// How many times the body of the loop is there one after the other. 1 when it is not unrolled.
    pub copies: u32,
    pub checks: Vec<Check>,
    /// Calls that return.
    pub calls: Vec<Callee>,
    /// Of integers.
    pub divisions: Vec<u64>,
    /// A packed division is one.
    pub float_divisions: Vec<u64>,
    pub spill_stores: Vec<u64>,
    pub spill_loads: Vec<u64>,
    /// Loads and stores that are no spills.
    pub loads: u32,
    pub stores: u32,
    /// Stores in a loop whose address is the same in every turn, and which are neither spills nor to a slot of the
    /// function's stack frame that is its own alone: one whose address was given away counts.
    pub fixed_stores: Vec<u64>,
    /// Branches out of the loop that are no checks, those in inner loops included. A loop that ends in one place has 1.
    pub exits: Vec<u64>,
    /// The most of `exits` beyond the end of the loop that one turn can go through. A compiler can write a test
    /// once for each way that leads to it, also the test of the end.
    pub early_passed: u32,
    /// The most of `divisions` that one turn can go through: a division can be there twice, to be done in fewer bits
    /// when its numbers are small.
    pub divisions_passed: u32,
    /// The most of `float_divisions` that one turn can go through.
    pub float_divisions_passed: u32,
    /// Conditional branches in a loop that are no check and no exit, and do not lead into an inner loop.
    pub branches: Vec<u64>,
    /// The most of `branches` that one turn can go through. Compilers write one question twice, once for each way that
    /// leads to it.
    pub branches_passed: u32,
    /// Vector shuffles, inserts and extracts in a loop.
    pub shuffles: Vec<u64>,
    /// The most of `shuffles` that one turn can go through.
    pub shuffles_passed: u32,
    /// Loads in a loop whose address is the same in every turn, from the same places as `fixed_stores`, and not of a
    /// constant that the compiler placed.
    pub fixed_loads: Vec<u64>,
    /// Scalar conversions in a loop, between float and integer or between widths of float.
    pub conversions: Vec<u64>,
    /// The most of `conversions` that one turn can go through.
    pub conversions_passed: u32,
    /// Outside the loops only: compares that together ask whether two ranges of memory, as long as each other, overlap.
    pub overlap_tests: Vec<u64>,
    /// Outside the loops only: a compare that may be such a test in another form.
    pub overlap_unsure: bool,
}

impl Shape {
    /// The ways out of the loop beyond the one that ends it, as far as one turn meets them.
    #[must_use]
    pub fn early_exits(&self) -> usize {
        usize::try_from(self.early_passed).unwrap_or(usize::MAX)
    }

    /// How many times the loop does its work in one turn. Unlike `copies`, elements that a vector loop handles one by one do
    /// not count.
    #[must_use]
    pub fn unrolled(&self) -> u32 {
        let copies = self.copies.max(1);
        match self.stride.and_then(|stride| stride.checked_div(u64::from(self.packed))) {
            Some(vectors) => copies.min(u32::try_from(vectors.max(1)).unwrap_or(u32::MAX)),
            None => copies,
        }
    }
}

/// A branch to code that never returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Of the branch.
    pub address: u64,
    pub kind: CheckKind,
    /// Raw name of the function that the code ends in.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CheckKind {
    /// An index against a length.
    Bounds,
    /// A range against a length.
    Slice,
    /// `unwrap` or `expect` on `Option` or `Result`.
    Unwrap,
    /// Overflow of an operation, division by zero included.
    Arithmetic,
    /// Memory ran out, or a capacity overflowed.
    Allocation,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Callee {
    /// Of the call.
    pub address: u64,
    pub target: Option<u64>,
    /// Raw.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Body {
    pub cfg: Cfg,
    pub loops: Vec<Loop>,
    /// One for each of `loops`.
    pub shapes: Vec<Shape>,
    /// Instructions in no loop.
    pub outside: Shape,
}

/// Indexes into `Image::functions`. At least one side is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionPair {
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub by: PairedBy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairedBy {
    Name,
    /// The same instructions under different names.
    Code,
    /// One side only.
    Nothing,
}

/// Loops of both sides that come from the same source loops: the main loop, the loops before and after it that do
/// what is left over, and the parts of a loop that was split. Indexes into `Body::loops`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoopGroup {
    /// Each side is a list of source loops as far as the machine code shows them.
    pub old: Vec<LoopFamily>,
    pub new: Vec<LoopFamily>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopFamily {
    /// Does the most work in a turn.
    pub main: usize,
    /// Does what `main` leaves over, or runs up to where `main` can start.
    pub rest: Vec<usize>,
    /// Does all of the work in place of `main`, for a special case.
    pub versions: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub change: Change,
    pub place: Place,
    /// How much of it there was and is: a count, or bytes for `Vector`, or copies for `Unrolled`. They differ.
    pub old: u32,
    pub new: u32,
    /// Where it is in the machine code.
    pub old_at: Vec<u64>,
    pub new_at: Vec<u64>,
    pub basis: Basis,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    Check(CheckKind),
    /// The raw name of what is called.
    Call(Option<String>),
    /// Of integers.
    Division,
    FloatDivision,
    /// Stack loads and stores together.
    Spill,
    FixedStore,
    /// An exit from the middle of a loop.
    EarlyExit,
    /// A branch inside a loop that depends on the data and is neither a check nor an exit.
    Branch,
    /// Vector shuffles, inserts and extracts.
    Shuffle,
    /// A load in a loop whose address is the same in every turn.
    FixedLoad,
    /// Scalar conversions, as in `Shape::conversions`.
    Convert,
    /// Whether the code outside the loops tests that ranges of memory do not overlap: 1 or 0.
    OverlapTest,
    Vector,
    Unrolled,
    /// The number of source loops.
    Loops,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// The loop that does the most work in a turn.
    Main,
    /// A loop that does what the main one leaves over.
    Rest,
    Outside,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    Read,
    Inferred,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionDiff {
    pub pair: FunctionPair,
    /// Raw names.
    pub old_name: Option<String>,
    pub new_name: Option<String>,
    /// What the user calls it.
    pub given: Option<String>,
    /// Empty when nothing worth saying changed. A function of one side only has none.
    pub findings: Vec<Finding>,
    /// One for each finding, or none at all when no evidence was given.
    pub reasons: Vec<Reason>,
}

/// Which source the code comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lines {
    /// Sorted by address, without overlap.
    pub ranges: Ranges,
    /// Each once. As the debug information writes it.
    pub files: Vec<String>,
    /// Names of functions, inlined ones too. Each once.
    pub functions: Vec<String>,
}

/// WHY: columns with one list of frames for all. A large build has hundreds of thousands of ranges, and a list for each
/// was most of the allocations of reading it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ranges {
    starts: Vec<u64>,
    ends: Vec<u64>,
    /// One past the last frame of each range.
    stops: Vec<usize>,
    frames: Vec<Frame>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange<'a> {
    pub address: u64,
    /// One past the last byte.
    pub end: u64,
    /// The innermost inlined function first, the function that has the code last. Never empty.
    pub frames: &'a [Frame],
}

/// Indexes into `Lines`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub file: Option<usize>,
    /// From 1. 0: not known.
    pub line: u32,
    pub function: Option<usize>,
}

impl Ranges {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.starts.is_empty()
    }

    #[must_use]
    pub fn get(&self, at: usize) -> Option<LineRange<'_>> {
        let first = at.checked_sub(1).and_then(|before| self.stops.get(before)).copied().unwrap_or(0);
        let frames = self.frames.get(first..*self.stops.get(at)?)?;
        Some(LineRange { address: *self.starts.get(at)?, end: *self.ends.get(at)?, frames })
    }

    pub fn iter(&self) -> impl Iterator<Item = LineRange<'_>> {
        (0..self.starts.len()).filter_map(|at| self.get(at))
    }

    /// Those that end after the address.
    pub fn after(&self, address: u64) -> impl Iterator<Item = LineRange<'_>> {
        (self.ends.partition_point(|&end| end <= address)..self.ends.len()).filter_map(|at| self.get(at))
    }

    /// One that goes on where the last one ends, with the same frames, becomes a part of that.
    pub(crate) fn push(&mut self, range: LineRange<'_>) {
        let last = self.starts.len().checked_sub(1).and_then(|last| self.get(last));
        if last.is_some_and(|last| last.end == range.address && last.frames == range.frames) {
            if let Some(end) = self.ends.last_mut() {
                *end = range.end;
            }
            return;
        }
        self.starts.push(range.address);
        self.ends.push(range.end);
        self.frames.extend_from_slice(range.frames);
        self.stops.push(self.frames.len());
    }

    /// Sorted and without overlap: where two claim an address, the one that starts first keeps it.
    pub(crate) fn flat(self) -> Self {
        let is_flat =
            self.starts.is_sorted() && self.ends.iter().zip(self.starts.iter().skip(1)).all(|(end, next)| end <= next);
        if is_flat {
            return self;
        }
        let mut order: Vec<usize> = (0..self.starts.len()).collect();
        order.sort_by_key(|&at| self.starts.get(at));
        let mut flat = Self::default();
        flat.frames.reserve(self.frames.len());
        for range in order.into_iter().filter_map(|at| self.get(at)) {
            let address = range.address.max(flat.ends.last().copied().unwrap_or(0));
            if address < range.end {
                flat.push(LineRange { address, ..range });
            }
        }
        flat
    }

    #[cfg(test)]
    pub(crate) fn of(ranges: impl IntoIterator<Item = (u64, u64, Vec<Frame>)>) -> Self {
        let mut all = Self::default();
        for (address, end, frames) in ranges {
            all.push(LineRange { address, end, frames: &frames });
        }
        all
    }

    pub(crate) fn frames_mut(&mut self) -> &mut [Frame] {
        &mut self.frames
    }
}

impl Lines {
    /// Empty when nothing is known of the address.
    #[must_use]
    pub fn at(&self, address: u64) -> &[Frame] {
        let at = self.ranges.starts.partition_point(|&start| start <= address).checked_sub(1);
        at.and_then(|at| self.ranges.get(at)).filter(|range| address < range.end).map_or(&[], |range| range.frames)
    }
}

/// What the compiler said about one place of the source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Remark {
    /// `loop-vectorize`, `inline`.
    pub pass: String,
    pub kind: RemarkKind,
    /// As the compiler writes it. Empty: not known.
    pub file: String,
    /// From 1. 0: not known.
    pub line: u32,
    pub column: u32,
    /// Raw name of the function that was compiled, where the remark says it.
    pub function: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RemarkKind {
    /// The pass did it.
    Passed,
    /// The pass did not.
    Missed,
    /// Why, or a number.
    Analysis,
}

/// What is known of one build besides its machine code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evidence {
    pub lines: Lines,
    pub remarks: Vec<Remark>,
}

/// Where a finding comes from and what the compiler said about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reason {
    /// The most telling source line first.
    pub old_source: Vec<Source>,
    pub new_source: Vec<Source>,
    /// Only those about this finding, the most telling first.
    pub old_remarks: Vec<Remark>,
    pub new_remarks: Vec<Remark>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Source {
    pub file: String,
    pub line: u32,
    pub function: Option<String>,
}
