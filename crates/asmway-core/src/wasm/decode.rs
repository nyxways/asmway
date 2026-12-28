//! The operators of a function.
//!
//! One forward pass: the code is structured, so where a branch goes and whether an operator can be reached are known
//! from the blocks that are open. The places of the operand stack are followed with what they hold, so that the address
//! of a load or store is told by locals, which live across a loop, and not by stack places, which do not.

use std::collections::{BTreeMap, BTreeSet};

use wasmparser::{
    BinaryReader, BlockType, ContType, FrameKind, FuncType, MemArg, ModuleArity, Operator, OperatorsReader, RefType,
    SubType,
};

use crate::model::{Class, Facts, Flow, FrameAddress, Function, Image, Insn, Mem, Reg, RegSet, Signature, Sum};
use crate::names::check_kind;

/// A higher operand stack is taken for damage: only calls with huge signatures, which no module has, grow one this
/// high, and following it would cost memory without bound.
const MAX_HEIGHT: usize = 100_000;
/// Stack places below this depth have a register.
const PLACES: usize = 16;
/// Stands in a `Term` for global 0, which is the stack pointer of what LLVM links. No module has a local this high.
const STACK: u32 = u32::MAX;
/// A target that is not known yet.
const UNSET: u64 = u64::MAX;

/// The instructions that can be reached, sorted by address. See `isa::decode`.
#[must_use]
pub fn decode(image: &Image, function: &Function) -> Vec<Insn> {
    let code = code_of(image, function);
    if code.len() > BinaryReader::max_data_len(function.address) {
        return Vec::new();
    }
    let mut ops = OperatorsReader::new(BinaryReader::new(code, function.address));
    let own = image
        .wasm
        .as_ref()
        .and_then(|wasm| wasm.functions.iter().find(|&&(_, address)| address == function.address))
        .and_then(|&(of, _)| signature(image, of))
        .unwrap_or_default();
    let mut walk = Walk {
        image,
        insns: Vec::new(),
        frames: vec![Frame::new(Kind::Block, 0, Signature { takes: 0, gives: own.gives })],
        stack: Vec::new(),
        versions: BTreeMap::new(),
        frame_locals: BTreeSet::new(),
        live: true,
    };
    while !walk.frames.is_empty() && !ops.eof() {
        let at = ops.original_position();
        let done = ops.read().ok().and_then(|op| {
            let after = ops.original_position();
            // 0 is `unreachable`.
            let trap_follows = ops.get_binary_reader().read_u8().is_ok_and(|byte| byte == 0);
            walk.operator(&op, at, after, trap_follows)
        });
        if done.is_none() {
            if walk.live {
                walk.emit(at, at.saturating_add(1), Flow::Stop, Facts::nothing(Class::Other));
            }
            break;
        }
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

fn signature(image: &Image, of: usize) -> Option<Signature> {
    image.wasm.as_ref()?.types.get(of).copied()
}

/// For the operators whose arity does not depend on the module. The others are handled here.
struct NoTypes;

impl ModuleArity for NoTypes {
    fn sub_type_at(&self, _: u32) -> Option<&SubType> {
        None
    }
    fn tag_type_arity(&self, _: u32) -> Option<(u32, u32)> {
        None
    }
    fn type_index_of_function(&self, _: u32) -> Option<u32> {
        None
    }
    fn func_type_of_cont_type(&self, _: &ContType) -> Option<&FuncType> {
        None
    }
    fn sub_type_of_ref_type(&self, _: &RefType) -> Option<&SubType> {
        None
    }
    fn control_stack_height(&self) -> u32 {
        0
    }
    fn label_block(&self, _: u32) -> Option<(BlockType, FrameKind)> {
        None
    }
}

macro_rules! memarg_of {
    (memarg, $value:expr) => {
        Some(*$value)
    };
    ($other:ident, $value:expr) => {{
        let _ = $value;
        None
    }};
}

macro_rules! define_describe {
    ($(@$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
        /// The name of the operator, such as `visit_i32_add`, and its memory immediate.
        fn describe(op: &Operator<'_>) -> (&'static str, Option<MemArg>) {
            match op {
                $(Operator::$op { $($($arg,)*)? .. } => {
                    let found: Option<MemArg> = None;
                    $($(let found = found.or(memarg_of!($arg, $arg));)*)?
                    (stringify!($visit), found)
                })*
                _ => ("", None),
            }
        }
    };
}
wasmparser::for_each_operator!(define_describe);

/// The class of an operator that is no control flow, and the bytes it works on at a time.
fn kind(name: &str) -> (Class, u8) {
    let name = name.strip_prefix("visit_").unwrap_or(name);
    let (ty, rest) = name.split_once('_').unwrap_or((name, ""));
    let packed = if matches!(ty, "i8x16" | "i16x8" | "i32x4" | "i64x2" | "f32x4" | "f64x2" | "v128") { 16 } else { 0 };
    let float = ty.starts_with('f');
    let has = |part: &str| rest.contains(part);
    let class = if has("load") || has("store") {
        if has("lane") { Class::Shuffle } else { Class::Move }
    } else if matches!(ty, "local" | "global" | "select" | "typed") || rest == "const" {
        Class::Move
    } else if matches!(name, "memory_copy" | "memory_fill" | "memory_init") {
        Class::Block
    } else if matches!(name, "nop" | "drop" | "data_drop" | "atomic_fence") {
        Class::Nothing
    } else if ["shuffle", "swizzle", "extract_lane", "replace_lane", "laneselect", "narrow"].into_iter().any(has) {
        Class::Shuffle
    } else if has("madd") {
        Class::FloatFused
    } else if ["dot_", "extmul", "q15mulr"].into_iter().any(has) {
        Class::IntMul
    } else if has("extadd") {
        Class::IntAdd
    } else if ["convert", "trunc_", "demote", "promote"].into_iter().any(has) {
        Class::Convert
    } else if ["splat", "reinterpret", "wrap", "extend", "bitmask"].into_iter().any(has) {
        Class::Move
    } else if has("copysign") || has("bitselect") {
        Class::Logic
    } else {
        let rest = rest.strip_prefix("relaxed_").unwrap_or(rest);
        match rest.split('_').next().unwrap_or_default() {
            "add" | "sub" | "add128" | "sub128" if float => Class::FloatAdd,
            "add" | "sub" | "add128" | "sub128" | "avgr" => Class::IntAdd,
            "neg" | "abs" if float => Class::Logic,
            "neg" | "abs" => Class::IntAdd,
            "mul" if float => Class::FloatMul,
            "mul" => Class::IntMul,
            "div" if float => Class::FloatDiv,
            "div" | "rem" => Class::IntDiv,
            "and" | "or" | "xor" | "not" | "andnot" | "popcnt" | "clz" | "ctz" => Class::Logic,
            "shl" | "shr" | "rotl" | "rotr" => Class::Shift,
            "eq" | "ne" | "eqz" | "lt" | "gt" | "le" | "ge" | "min" | "max" | "pmin" | "pmax" | "any" | "all" => {
                Class::Compare
            }
            "sqrt" | "ceil" | "floor" | "trunc" | "nearest" => Class::FloatOther,
            _ => Class::Other,
        }
    };
    // A load into the low part of a vector register is scalar, as `movd` is.
    (class, if has("load") && rest.ends_with("_zero") { 0 } else { packed })
}

/// A local times a scale, as long as the local is not written again.
#[derive(Debug, Clone, Copy)]
struct Term {
    local: u32,
    version: u32,
    scale: u8,
}

/// The sum of up to two terms of locals and a constant.
#[derive(Debug, Clone, Copy)]
struct Linear {
    terms: [Option<Term>; 2],
    constant: i64,
}

impl Linear {
    fn constant(constant: i64) -> Self {
        Self { terms: [None, None], constant }
    }

    fn only_constant(self) -> Option<i64> {
        self.terms.iter().all(Option::is_none).then_some(self.constant)
    }

    fn add(self, other: Self) -> Option<Self> {
        let mut terms = self.terms.into_iter().chain(other.terms).flatten();
        let found = [terms.next(), terms.next()];
        let constant = self.constant.wrapping_add(other.constant);
        terms.next().is_none().then_some(Self { terms: found, constant })
    }

    /// Only factors that an address can have.
    fn times(self, factor: i64) -> Option<Self> {
        let factor = u8::try_from(factor).ok().filter(|factor| matches!(factor, 1 | 2 | 4 | 8))?;
        let mut terms = self.terms;
        for term in terms.iter_mut().flatten() {
            term.scale = term.scale.checked_mul(factor).filter(|&scale| scale <= 8)?;
        }
        Some(Self { terms, constant: self.constant.wrapping_mul(i64::from(factor)) })
    }
}

/// What a stack place holds. `None`: not known.
type Value = Option<Linear>;

fn combine(op: &Operator<'_>, first: Value, second: Value) -> Value {
    let (first, second) = (first?, second?);
    match op {
        Operator::I32Add | Operator::I64Add => first.add(second),
        Operator::I32Sub | Operator::I64Sub => {
            let by = second.only_constant()?;
            Some(Linear { constant: first.constant.wrapping_sub(by), ..first })
        }
        Operator::I32Shl | Operator::I64Shl => {
            let by = second.only_constant().filter(|by| (0..=3).contains(by))?;
            first.times(1 << by)
        }
        Operator::I32Mul | Operator::I64Mul => match second.only_constant() {
            Some(factor) => first.times(factor),
            None => second.times(first.only_constant()?),
        },
        _ => None,
    }
}

/// `to = base + disp`: a copy without `disp`, a constant without `base`.
fn plus(to: Reg, base: Option<Reg>, disp: i64) -> Sum {
    Sum { to, base, index: None, scale: 1, disp }
}

/// `to = index * scale`.
fn scaled(to: Reg, index: Reg, scale: i64) -> Sum {
    Sum { to, base: None, index: Some(index), scale, disp: 0 }
}

fn local_register(local: u32) -> Option<Reg> {
    // 4 and 5 are the stack and frame pointer of the model.
    let number = if local < 4 { local } else { local.checked_add(2)? };
    u8::try_from(number).ok().filter(|&number| number < 48).map(Reg)
}

fn place(depth: usize) -> Option<Reg> {
    u8::try_from(depth).ok().filter(|&depth| usize::from(depth) < PLACES).map(|depth| Reg(63 - depth))
}

/// The registers of the places from `first` to before `end`.
fn places(first: usize, end: usize) -> RegSet {
    let mut set = RegSet::default();
    (first.min(PLACES)..end.min(PLACES)).filter_map(place).for_each(|reg| set.add(reg));
    set
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Block,
    /// Where its branches go: the operator after `loop`.
    Loop(u64),
    /// The `if` at this index of the instructions, until its `else`.
    If(Option<usize>),
}

/// A target to fill in: the place in the targets of the instruction at this index.
#[derive(Clone, Copy)]
struct Fix {
    insn: usize,
    slot: usize,
}

/// A block that is open.
struct Frame {
    kind: Kind,
    /// Of the stack below what the block takes.
    height: usize,
    signature: Signature,
    /// Branches to the end of the block.
    forward: Vec<Fix>,
}

impl Frame {
    fn new(kind: Kind, height: usize, signature: Signature) -> Self {
        Self { kind, height, signature, forward: Vec::new() }
    }
}

struct Walk<'a> {
    image: &'a Image,
    insns: Vec<Insn>,
    /// The function itself first.
    frames: Vec<Frame>,
    stack: Vec<Value>,
    /// How often each local has been written so far in the code.
    versions: BTreeMap<u32, u32>,
    /// The locals that hold the frame on the shadow stack.
    frame_locals: BTreeSet<u32>,
    /// Whether the next operator can be reached.
    live: bool,
}

impl Walk<'_> {
    fn emit(&mut self, at: u64, after: u64, flow: Flow, facts: Facts) {
        let len = u8::try_from(after.saturating_sub(at)).unwrap_or(u8::MAX);
        self.insns.push(Insn { address: at, len, flow, facts });
    }

    fn patch(&mut self, fix: Fix, address: u64) {
        match self.insns.get_mut(fix.insn).map(|insn| &mut insn.flow) {
            Some(Flow::Jump(target) | Flow::Branch(target)) => *target = address,
            Some(Flow::Switch(targets)) => {
                if let Some(target) = targets.get_mut(fix.slot) {
                    *target = address;
                }
            }
            _ => {}
        }
    }

    /// The height under which the innermost block cannot reach.
    fn floor(&self) -> usize {
        self.frames.last().map_or(0, |frame| frame.height)
    }

    /// The height without the top `count` values.
    fn below(&self, count: u32) -> Option<usize> {
        let low = self.stack.len().checked_sub(usize::try_from(count).ok()?)?;
        (low >= self.floor()).then_some(low)
    }

    /// Replaces the values from `low` up with `count` unknown ones.
    fn replace(&mut self, low: usize, count: u32) -> Option<()> {
        let high = low.checked_add(usize::try_from(count).ok()?).filter(|&high| high <= MAX_HEIGHT)?;
        self.stack.truncate(low);
        self.stack.resize(high, None);
        Some(())
    }

    fn block_signature(&self, ty: BlockType) -> Option<Signature> {
        match ty {
            BlockType::Empty => Some(Signature { takes: 0, gives: 0 }),
            BlockType::Type(_) => Some(Signature { takes: 0, gives: 1 }),
            BlockType::FuncType(of) => signature(self.image, usize::try_from(of).ok()?),
        }
    }

    /// The frame that a branch of this depth goes to, and how many values it takes there.
    fn label(&self, depth: u32) -> Option<(usize, u32)> {
        let index = self.frames.len().checked_sub(1)?.checked_sub(usize::try_from(depth).ok()?)?;
        let frame = self.frames.get(index)?;
        let arity = match frame.kind {
            Kind::Loop(_) => frame.signature.takes,
            Kind::Block | Kind::If(_) => frame.signature.gives,
        };
        Some((index, arity))
    }

    /// The target of a branch to the frame, filled in later when it is ahead.
    fn target(&mut self, frame: usize, slot: usize) -> u64 {
        let insn = self.insns.len();
        match self.frames.get_mut(frame) {
            Some(Frame { kind: Kind::Loop(header), .. }) => *header,
            Some(frame) => {
                frame.forward.push(Fix { insn, slot });
                UNSET
            }
            None => UNSET,
        }
    }

    /// `None`: the operator is damaged, and nothing was emitted for it.
    fn operator(&mut self, op: &Operator<'_>, at: u64, after: u64, trap_follows: bool) -> Option<()> {
        match *op {
            Operator::Block { blockty } => self.open(Kind::Block, blockty, at, after),
            Operator::Loop { blockty } => self.open(Kind::Loop(after), blockty, at, after),
            Operator::If { blockty } => self.open(Kind::If(None), blockty, at, after),
            Operator::TryTable { ref try_table } => self.open(Kind::Block, try_table.ty, at, after),
            Operator::Else => self.otherwise(at, after),
            Operator::End => self.end(at, after),
            // Old exception handling nests differently; no compiler of ours makes it.
            Operator::Try { .. } | Operator::Delegate { .. } => None,
            _ if !self.live => Some(()),
            _ => self.reached(op, at, after, trap_follows),
        }
    }

    fn open(&mut self, mut kind: Kind, ty: BlockType, at: u64, after: u64) -> Option<()> {
        if !self.live {
            self.frames.push(Frame::new(Kind::Block, 0, Signature::default()));
            return Some(());
        }
        let signature = self.block_signature(ty)?;
        let mut facts = Facts::nothing(Class::Nothing);
        let mut flow = Flow::Next;
        if kind == Kind::If(None) {
            let condition = self.below(1)?;
            facts = Facts::nothing(Class::Control);
            facts.reads = places(condition, condition.saturating_add(1));
            flow = Flow::Branch(UNSET);
            self.stack.truncate(condition);
            kind = Kind::If(Some(self.insns.len()));
        }
        let height = self.below(signature.takes)?;
        if matches!(kind, Kind::Loop(_)) {
            // A turn can bring other values than the entry.
            self.replace(height, signature.takes)?;
        }
        self.frames.push(Frame::new(kind, height, signature));
        self.emit(at, after, flow, facts);
        Some(())
    }

    fn otherwise(&mut self, at: u64, after: u64) -> Option<()> {
        let frame = self.frames.last()?;
        // In code that cannot be reached, an `if` was opened as a plain block.
        let Kind::If(Some(branch)) = frame.kind else { return (!self.live).then_some(()) };
        let (height, takes) = (frame.height, frame.signature.takes);
        if self.live {
            let fix = Fix { insn: self.insns.len(), slot: 0 };
            self.emit(at, after, Flow::Jump(UNSET), Facts::nothing(Class::Control));
            self.frames.last_mut()?.forward.push(fix);
        }
        self.frames.last_mut()?.kind = Kind::Block;
        self.patch(Fix { insn: branch, slot: 0 }, after);
        self.live = true;
        self.replace(height, takes)
    }

    fn end(&mut self, at: u64, after: u64) -> Option<()> {
        let frame = self.frames.pop()?;
        let last = self.frames.is_empty();
        let fall = self.live;
        let mut fixes = frame.forward;
        if let Kind::If(Some(branch)) = frame.kind {
            fixes.push(Fix { insn: branch, slot: 0 });
        }
        let reached = !fixes.is_empty();
        self.live = fall || reached;
        if !self.live {
            return Some(());
        }
        // Branches to the end of the function go to this operator, which returns.
        let to = if last { at } else { after };
        fixes.into_iter().for_each(|fix| self.patch(fix, to));
        // Values that can come from more than one place are not known.
        if !fall || reached {
            self.replace(frame.height, frame.signature.gives)?;
        }
        if last {
            let mut facts = Facts::nothing(Class::Control);
            facts.reads = places(frame.height, self.stack.len());
            self.emit(at, after, Flow::Return, facts);
        } else if fall {
            self.emit(at, after, Flow::Next, Facts::nothing(Class::Nothing));
        }
        Some(())
    }

    /// An operator that opens and closes no block, in code that can be reached.
    fn reached(&mut self, op: &Operator<'_>, at: u64, after: u64, trap_follows: bool) -> Option<()> {
        match *op {
            Operator::Br { relative_depth } => {
                let (frame, arity) = self.label(relative_depth)?;
                let low = self.below(arity)?;
                let mut facts = Facts::nothing(Class::Control);
                facts.reads = places(low, self.stack.len());
                let flow = if frame == 0 { Flow::Return } else { Flow::Jump(self.target(frame, 0)) };
                self.leave(at, after, flow, facts);
            }
            Operator::BrIf { relative_depth } => {
                let (frame, arity) = self.label(relative_depth)?;
                let condition = self.below(1)?;
                let low = self.below(arity.checked_add(1)?)?;
                let mut facts = Facts::nothing(Class::Control);
                facts.reads = places(low, self.stack.len());
                self.stack.truncate(condition);
                let flow = Flow::Branch(self.target(frame, 0));
                self.emit(at, after, flow, facts);
            }
            Operator::BrTable { ref targets } => {
                let mut depths: BTreeSet<u32> = targets.targets().collect::<Result<_, _>>().ok()?;
                depths.insert(targets.default());
                let labels: Vec<(usize, u32)> = depths.iter().map(|&depth| self.label(depth)).collect::<Option<_>>()?;
                let (_, arity) = self.label(targets.default())?;
                let low = self.below(arity.checked_add(1)?)?;
                let mut facts = Facts::nothing(Class::Control);
                facts.reads = places(low, self.stack.len());
                let to = labels.iter().enumerate().map(|(slot, &(frame, _))| self.target(frame, slot)).collect();
                self.leave(at, after, Flow::Switch(to), facts);
            }
            Operator::Return => {
                let gives = self.frames.first()?.signature.gives;
                let low = self.below(gives)?;
                let mut facts = Facts::nothing(Class::Control);
                facts.reads = places(low, self.stack.len());
                self.leave(at, after, Flow::Return, facts);
            }
            Operator::Unreachable | Operator::Throw { .. } | Operator::ThrowRef => {
                self.leave(at, after, Flow::Stop, Facts::nothing(Class::Control));
            }
            Operator::Call { function_index } => {
                let index = usize::try_from(function_index).ok()?;
                let &(of, address) = self.image.wasm.as_ref()?.functions.get(index)?;
                let named = self.image.name_at(address).is_some_and(|name| check_kind(name).is_some());
                let flow =
                    if named || trap_follows { Flow::LastCall(Some(address)) } else { Flow::Call(Some(address)) };
                self.call(at, after, signature(self.image, of)?, 0, flow)?;
            }
            Operator::CallIndirect { type_index, .. } | Operator::CallRef { type_index } => {
                let of = signature(self.image, usize::try_from(type_index).ok()?)?;
                let flow = if trap_follows { Flow::LastCall(None) } else { Flow::Call(None) };
                self.call(at, after, of, 1, flow)?;
            }
            Operator::ReturnCall { function_index } => {
                let index = usize::try_from(function_index).ok()?;
                let &(of, address) = self.image.wasm.as_ref()?.functions.get(index)?;
                self.call(at, after, signature(self.image, of)?, 0, Flow::TailCall(Some(address)))?;
            }
            Operator::ReturnCallIndirect { type_index, .. } | Operator::ReturnCallRef { type_index } => {
                let of = signature(self.image, usize::try_from(type_index).ok()?)?;
                self.call(at, after, of, 1, Flow::TailCall(None))?;
            }
            Operator::LocalGet { local_index } => {
                let depth = self.stack.len();
                let mut facts = Facts::nothing(Class::Move);
                if let Some(reg) = local_register(local_index) {
                    facts.reads.add(reg);
                }
                facts.writes = places(depth, depth.saturating_add(1));
                facts.sets = place(depth).zip(local_register(local_index)).map(|(to, from)| plus(to, Some(from), 0));
                let version = self.version(local_index);
                let term = Term { local: local_index, version, scale: 1 };
                self.replace(depth, 1)?;
                *self.stack.last_mut()? = Some(Linear { terms: [Some(term), None], constant: 0 });
                self.emit(at, after, Flow::Next, facts);
            }
            Operator::LocalSet { local_index } => self.set(local_index, false, at, after)?,
            Operator::LocalTee { local_index } => self.set(local_index, true, at, after)?,
            _ => self.plain(op, at, after)?,
        }
        Some(())
    }

    /// Emits an instruction that control does not go on from.
    fn leave(&mut self, at: u64, after: u64, flow: Flow, facts: Facts) {
        self.emit(at, after, flow, facts);
        self.live = false;
    }

    /// `extra` is the number of operands above the arguments: the index of an indirect call.
    fn call(&mut self, at: u64, after: u64, of: Signature, extra: u32, flow: Flow) -> Option<()> {
        let low = self.below(of.takes.checked_add(extra)?)?;
        let mut facts = Facts::nothing(Class::Control);
        facts.reads = places(low, self.stack.len());
        if matches!(flow, Flow::Call(_)) {
            self.replace(low, of.gives)?;
            facts.writes = places(low, self.stack.len());
            self.emit(at, after, flow, facts);
        } else {
            self.leave(at, after, flow, facts);
        }
        Some(())
    }

    fn version(&self, local: u32) -> u32 {
        self.versions.get(&local).copied().unwrap_or(0)
    }

    /// `local.set`, or with `keep` `local.tee`, which leaves the value in its place.
    fn set(&mut self, local: u32, keep: bool, at: u64, after: u64) -> Option<()> {
        let top = self.below(1)?;
        let value = self.stack.last().copied().flatten();
        let version = self.version(local);
        let mut facts = Facts::nothing(Class::Move);
        facts.reads = places(top, top.saturating_add(1));
        if let Some(reg) = local_register(local) {
            facts.writes.add(reg);
            // A step is said of the local itself, not of the place that the value comes through.
            if let Some(Linear { terms: [Some(term), None], constant }) = value
                && (term.local, term.version, term.scale) == (local, version, 1)
                && constant != 0
            {
                facts.class = Class::IntAdd;
                facts.reads.add(reg);
                facts.sets = Some(plus(reg, Some(reg), constant));
            } else if let Some(constant) = value.and_then(Linear::only_constant) {
                facts.sets = Some(plus(reg, None, constant));
            } else {
                facts.sets = place(top).map(|from| plus(reg, Some(from), 0));
            }
        }
        match value {
            Some(Linear { terms: [Some(Term { local: STACK, scale: 1, .. }), None], .. }) => {
                self.frame_locals.insert(local)
            }
            _ => self.frame_locals.remove(&local),
        };
        let version = version.wrapping_add(1);
        self.versions.insert(local, version);
        if keep {
            let term = Term { local, version, scale: 1 };
            *self.stack.last_mut()? = Some(Linear { terms: [Some(term), None], constant: 0 });
        } else {
            self.stack.truncate(top);
        }
        self.emit(at, after, Flow::Next, facts);
        Some(())
    }

    /// An operator that takes its operands and leaves its results.
    fn plain(&mut self, op: &Operator<'_>, at: u64, after: u64) -> Option<()> {
        let (pops, pushes) = op.operator_arity(&NoTypes)?;
        let (name, memarg) = describe(op);
        let low = self.below(pops)?;
        let (class, packed) = kind(name);
        let mut facts = Facts::nothing(class);
        facts.packed = packed;
        facts.kind = crate::isa::kind(name);
        facts.reads = places(low, self.stack.len());
        if let Some(memarg) = memarg {
            facts.mem = self.mem(name, memarg, low);
            if let Some(mem) = facts.mem {
                [mem.base, mem.index].into_iter().flatten().for_each(|reg| facts.reads.add(reg));
            }
        }
        let result = match *op {
            Operator::I32Const { value } => Some(Linear::constant(value.into())),
            Operator::I64Const { value } => Some(Linear::constant(value)),
            Operator::GlobalGet { global_index: 0 } => {
                Some(Linear { terms: [Some(Term { local: STACK, version: 0, scale: 1 }), None], constant: 0 })
            }
            _ => match self.stack.get(low..) {
                Some(&[first, second]) => combine(op, first, second),
                _ => None,
            },
        };
        // The frame plus a constant is mostly an address for a call: LLVM puts the offset of an access into the access.
        if let (Operator::I32Add, Some(Linear { terms: [Some(term), None], constant })) = (op, result)
            && self.frame_locals.contains(&term.local)
            && term.scale == 1
        {
            facts.frame_address = Some(FrameAddress { base: Reg::SP, offset: Some(constant) });
        }
        facts.sets = self.sets(op, low, result);
        self.replace(low, pushes)?;
        facts.writes = places(low, self.stack.len());
        if let (1, Some(top)) = (pushes, self.stack.last_mut()) {
            *top = result;
        }
        self.emit(at, after, Flow::Next, facts);
        Some(())
    }

    /// What the operator sets the place of its result to, from its operands in the places from `low` up.
    fn sets(&self, op: &Operator<'_>, low: usize, result: Value) -> Option<Sum> {
        let to = place(low)?;
        if let Some(constant) = result.and_then(Linear::only_constant) {
            return Some(plus(to, None, constant));
        }
        let known = |depth: usize| self.stack.get(depth).copied().flatten().and_then(Linear::only_constant);
        // The first operand is in `to`.
        let above = low.checked_add(1)?;
        let second = place(above);
        match op {
            Operator::GlobalGet { global_index: 0 } => Some(plus(to, Some(Reg::SP), 0)),
            Operator::I32WrapI64 | Operator::I64ExtendI32S => {
                Some(known(low).map_or_else(|| plus(to, Some(to), 0), |value| plus(to, None, value)))
            }
            Operator::I64ExtendI32U => Some(
                known(low).map_or_else(|| plus(to, Some(to), 0), |value| plus(to, None, value & i64::from(u32::MAX))),
            ),
            Operator::I32Add | Operator::I64Add => Some(match (known(low), known(above)) {
                (_, Some(by)) => plus(to, Some(to), by),
                (Some(by), None) => plus(to, Some(second?), by),
                (None, None) => Sum { to, base: Some(to), index: Some(second?), scale: 1, disp: 0 },
            }),
            Operator::I32Sub | Operator::I64Sub => Some(match (known(low), known(above)) {
                (_, Some(by)) => plus(to, Some(to), by.wrapping_neg()),
                (from, None) => Sum {
                    to,
                    base: from.is_none().then_some(to),
                    index: Some(second?),
                    scale: -1,
                    disp: from.unwrap_or(0),
                },
            }),
            Operator::I32Mul | Operator::I64Mul => match (known(low), known(above)) {
                (_, Some(factor)) => Some(scaled(to, to, factor)),
                (Some(factor), None) => Some(scaled(to, second?, factor)),
                (None, None) => None,
            },
            Operator::I32Shl => known(above).map(|by| scaled(to, to, 1 << (by & 31))),
            Operator::I64Shl => known(above).map(|by| scaled(to, to, 1_i64.wrapping_shl((by & 63) as u32))),
            _ => None,
        }
    }

    fn on_stack(&self, local: u32) -> bool {
        local == STACK || self.frame_locals.contains(&local)
    }

    /// `depth` is the place of the address. `None` when neither locals nor a register can say where the access goes:
    /// without a base it would pass for a fixed address.
    fn mem(&self, name: &str, memarg: MemArg, depth: usize) -> Option<Mem> {
        let size = 1_u16 << memarg.max_align.min(4);
        let write = name.contains("_store") || name.contains("_rmw");
        let read = !name.contains("_store");
        let offset = memarg.offset.cast_signed();
        let known = self.stack.get(depth).copied().flatten().and_then(|sum| {
            let mut base = None;
            let mut index = None;
            // The stack is the base also when it is added last.
            let [first, second] = sum.terms;
            let swapped = second.is_some_and(|term| self.on_stack(term.local));
            let terms = if swapped { [second, first] } else { [first, second] };
            for term in terms.into_iter().flatten() {
                if term.version != self.version(term.local) {
                    return None;
                }
                let reg = if self.on_stack(term.local) { Reg::SP } else { local_register(term.local)? };
                if term.scale == 1 && base.is_none() {
                    base = Some(reg);
                } else if index.is_none() {
                    index = Some((reg, term.scale));
                } else {
                    return None;
                }
            }
            Some((base, index, sum.constant.wrapping_add(offset)))
        });
        let (base, index, disp) = match known {
            Some(found) => found,
            None => (Some(place(depth)?), None, offset),
        };
        let scale = index.map_or(1, |(_, scale)| scale);
        Some(Mem { base, index: index.map(|(reg, _)| reg), scale, disp, size, read, write })
    }

    /// Makes every target, and every next instruction that control goes on to, one that is in the result.
    fn finish(mut self) -> Vec<Insn> {
        let starts: Vec<u64> = self.insns.iter().map(|insn| insn.address).collect();
        let is_start = |address: u64| starts.binary_search(&address).is_ok();
        for insn in &mut self.insns {
            let next = is_start(insn.address.wrapping_add(u64::from(insn.len)));
            let damaged = match &mut insn.flow {
                Flow::Next | Flow::Call(_) => !next,
                Flow::Jump(target) => !is_start(*target),
                Flow::Branch(target) => !next || !is_start(*target),
                Flow::Switch(targets) => {
                    targets.retain(|&target| is_start(target));
                    targets.sort_unstable();
                    targets.dedup();
                    targets.is_empty()
                }
                _ => false,
            };
            if damaged {
                insn.flow = Flow::Stop;
            }
        }
        self.insns
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Arch, Segment, Step, Wasm};

    fn image(code: &[u8], wasm: Wasm) -> Image {
        let segment = Segment { address: 0x100, bytes: code.to_vec(), executable: true, writable: false };
        Image { arch: Arch::Wasm, segments: vec![segment], wasm: Some(wasm), ..Image::default() }
    }

    fn run(image: &Image, len: usize) -> Vec<Insn> {
        decode(image, &Function { address: 0x100, size: len as u64, name: None })
    }

    fn of(code: &[u8]) -> Vec<Insn> {
        run(&image(code, Wasm::default()), code.len())
    }

    fn flows(insns: &[Insn]) -> Vec<(u64, Flow)> {
        insns.iter().map(|insn| (insn.address, insn.flow.clone())).collect()
    }

    fn at(insns: &[Insn], address: u64) -> &Facts {
        &insns.iter().find(|insn| insn.address == address).unwrap().facts
    }

    fn set(regs: &[u8]) -> RegSet {
        let mut set = RegSet::default();
        regs.iter().for_each(|&reg| set.add(Reg(reg)));
        set
    }

    #[test]
    fn a_loop_of_clang() {
        // The loop of c-store-to-local-before.
        let code = [
            0x03, 0x40, // 100 loop
            0x20, 0x00, // 102 local.get 0
            0x20, 0x03, // 104 local.get 3
            0x42, 0x03, // 106 i64.const 3
            0x89, // 108 i64.rotl
            0x20, 0x02, // 109 local.get 2
            0x29, 0x03, 0x00, // 10b i64.load
            0x85, // 10e i64.xor
            0x22, 0x03, // 10f local.tee 3
            0x37, 0x03, 0x00, // 111 i64.store
            0x20, 0x02, // 114 local.get 2
            0x41, 0x10, // 116 i32.const 16
            0x6A, // 118 i32.add
            0x21, 0x02, // 119 local.set 2
            0x20, 0x06, // 11b local.get 6
            0x20, 0x04, // 11d local.get 4
            0x41, 0x02, // 11f i32.const 2
            0x6A, // 121 i32.add
            0x22, 0x04, // 122 local.tee 4
            0x47, // 124 i32.ne
            0x0D, 0x00, // 125 br_if 0
            0x0B, // 127 end
            0x0B, // 128 end
        ];
        let found = of(&code);
        assert_eq!(found.len(), 23);
        assert_eq!(flows(&found)[20..], [(0x125, Flow::Branch(0x102)), (0x127, Flow::Next), (0x128, Flow::Return)]);
        let load = Mem { base: Some(Reg(2)), index: None, scale: 1, disp: 0, size: 8, read: true, write: false };
        assert_eq!(at(&found, 0x10B).mem, Some(load));
        assert_eq!(at(&found, 0x10B).class, Class::Move);
        assert_eq!(at(&found, 0x10B).writes, set(&[61]));
        let store = Mem { base: Some(Reg(0)), read: false, write: true, ..load };
        assert_eq!(at(&found, 0x111).mem, Some(store));
        assert_eq!(at(&found, 0x111).reads, set(&[0, 63, 62]));
        assert_eq!(at(&found, 0x10F).writes, set(&[3]));
        assert_eq!(at(&found, 0x10F).step(), None);
        assert_eq!(at(&found, 0x119).step(), Some(Step { reg: Reg(2), by: 16 }));
        assert_eq!(at(&found, 0x119).class, Class::IntAdd);
        // Local 4 is register 6.
        assert_eq!(at(&found, 0x122).step(), Some(Step { reg: Reg(6), by: 2 }));
        assert_eq!(at(&found, 0x122).writes, set(&[6]));
    }

    #[test]
    fn sums_of_arithmetic() {
        let code = [
            0x20, 0x00, // 100 local.get 0
            0x41, 0x05, // 102 i32.const 5
            0x6A, // 104 i32.add
            0x20, 0x01, // 105 local.get 1
            0x6B, // 107 i32.sub
            0x41, 0x03, // 108 i32.const 3
            0x6C, // 10a i32.mul
            0x41, 0x02, // 10b i32.const 2
            0x74, // 10d i32.shl
            0xAD, // 10e i64.extend_i32_u
            0x1A, // 10f drop
            0x0B, // 110 end
        ];
        let found = of(&code);
        let sets = |address| at(&found, address).sets;
        let top = Reg(63);
        assert_eq!(sets(0x100), Some(plus(top, Some(Reg(0)), 0)));
        assert_eq!(sets(0x102), Some(plus(Reg(62), None, 5)));
        assert_eq!(sets(0x104), Some(plus(top, Some(top), 5)));
        let difference = Sum { to: top, base: Some(top), index: Some(Reg(62)), scale: -1, disp: 0 };
        assert_eq!(sets(0x107), Some(difference));
        assert_eq!(sets(0x10A), Some(scaled(top, top, 3)));
        assert_eq!(sets(0x10D), Some(scaled(top, top, 4)));
        assert_eq!(sets(0x10E), Some(plus(top, Some(top), 0)));
        assert_eq!(sets(0x10F), None);
    }

    #[test]
    fn sums_of_constants_copies_and_loads() {
        let code = [
            0x41, 0x08, // 100 i32.const 8
            0x20, 0x00, // 102 local.get 0
            0x6B, // 104 i32.sub
            0x21, 0x02, // 105 local.set 2
            0x41, 0x07, // 107 i32.const 7
            0x22, 0x02, // 109 local.tee 2
            0x28, 0x02, 0x00, // 10b i32.load
            0x1A, // 10e drop
            0x23, 0x00, // 10f global.get 0
            0x1A, // 111 drop
            0x0B, // 112 end
        ];
        let found = of(&code);
        let sets = |address| at(&found, address).sets;
        let difference = Sum { to: Reg(63), base: None, index: Some(Reg(62)), scale: -1, disp: 8 };
        assert_eq!(sets(0x104), Some(difference));
        assert_eq!(sets(0x105), Some(plus(Reg(2), Some(Reg(63)), 0)));
        assert_eq!(sets(0x109), Some(plus(Reg(2), None, 7)));
        assert_eq!(sets(0x10B), None);
        assert_eq!(sets(0x10F), Some(plus(Reg(63), Some(Reg::SP), 0)));
    }

    #[test]
    fn branches_and_code_that_cannot_be_reached() {
        let code = [
            0x02, 0x40, // 100 block
            0x20, 0x00, // 102 local.get 0
            0x0D, 0x01, // 104 br_if 1: the function
            0x0C, 0x00, // 106 br 0
            0x41, 0x00, // 108 dead
            0x1A, // 10a dead
            0x0B, // 10b end, not reached
            0x20, 0x00, // 10c local.get 0
            0x04, 0x40, // 10e if
            0x01, // 110 nop
            0x05, // 111 else
            0x00, // 112 unreachable
            0x0B, // 113 end, not reached
            0x0B, // 114 end
        ];
        assert_eq!(
            flows(&of(&code)),
            [
                (0x100, Flow::Next),
                (0x102, Flow::Next),
                (0x104, Flow::Branch(0x114)),
                (0x106, Flow::Jump(0x10C)),
                (0x10C, Flow::Next),
                (0x10E, Flow::Branch(0x112)),
                (0x110, Flow::Next),
                (0x111, Flow::Jump(0x114)),
                (0x112, Flow::Stop),
                (0x114, Flow::Return),
            ]
        );
    }

    #[test]
    fn an_if_without_else_and_a_table() {
        // local.get 0; if; end; end
        assert_eq!(
            flows(&of(&[0x20, 0x00, 0x04, 0x40, 0x0B, 0x0B])),
            [(0x100, Flow::Next), (0x102, Flow::Branch(0x105)), (0x104, Flow::Next), (0x105, Flow::Return)]
        );
        // block; block; local.get 0; br_table 0 1 2; end; nop; end; end
        let code = [0x02, 0x40, 0x02, 0x40, 0x20, 0x00, 0x0E, 0x02, 0x00, 0x01, 0x02, 0x0B, 0x01, 0x0B, 0x0B];
        assert_eq!(
            flows(&of(&code)),
            [
                (0x100, Flow::Next),
                (0x102, Flow::Next),
                (0x104, Flow::Next),
                (0x106, Flow::Switch(vec![0x10C, 0x10E])),
                (0x10C, Flow::Next),
                (0x10D, Flow::Next),
                (0x10E, Flow::Return),
            ]
        );
    }

    #[test]
    fn calls() {
        let mut image = image(
            &[0x10, 0x00, 0x0B],
            Wasm {
                reached: Default::default(),
                types: vec![Signature { takes: 0, gives: 0 }],
                functions: vec![(0, 0x1000), (0, 0x100)],
            },
        );
        assert_eq!(flows(&run(&image, 3)), [(0x100, Flow::Call(Some(0x1000))), (0x102, Flow::Return)]);
        image.names.insert(0x1000, "abort".to_owned());
        assert_eq!(flows(&run(&image, 3)), [(0x100, Flow::LastCall(Some(0x1000)))]);
        image.names.clear();
        // call 0; unreachable; end
        image.segments[0].bytes = vec![0x10, 0x00, 0x00, 0x0B];
        assert_eq!(flows(&run(&image, 4)), [(0x100, Flow::LastCall(Some(0x1000)))]);
        // return_call 0; end
        image.segments[0].bytes = vec![0x12, 0x00, 0x0B];
        assert_eq!(flows(&run(&image, 3)), [(0x100, Flow::TailCall(Some(0x1000)))]);
    }

    #[test]
    fn addresses() {
        // local.get 1; local.get 2; i32.const 2; i32.shl; i32.add; i32.load offset=8; drop; end
        let found = of(&[0x20, 0x01, 0x20, 0x02, 0x41, 0x02, 0x74, 0x6A, 0x28, 0x02, 0x08, 0x1A, 0x0B]);
        let mem = Mem { base: Some(Reg(1)), index: Some(Reg(2)), scale: 4, disp: 8, size: 4, read: true, write: false };
        assert_eq!(at(&found, 0x108).mem, Some(mem));
        assert_eq!(at(&found, 0x108).reads, set(&[63, 1, 2]));
        // The local is written after it was read: local.get 0; i32.const 0; local.set 0; i32.load; drop; end
        let found = of(&[0x20, 0x00, 0x41, 0x00, 0x21, 0x00, 0x28, 0x02, 0x00, 0x1A, 0x0B]);
        assert_eq!(at(&found, 0x106).mem.map(|mem| (mem.base, mem.disp)), Some((Some(Reg(63)), 0)));
    }

    #[test]
    fn the_shadow_stack() {
        let code = [
            0x23, 0x00, // 100 global.get 0
            0x41, 0x10, // 102 i32.const 16
            0x6B, // 104 i32.sub
            0x22, 0x03, // 105 local.tee 3
            0x24, 0x00, // 107 global.set 0
            0x20, 0x03, // 109 local.get 3
            0x20, 0x01, // 10b local.get 1
            0x36, 0x02, 0x0C, // 10d i32.store offset=12
            0x20, 0x01, // 110 local.get 1
            0x20, 0x03, // 112 local.get 3
            0x6A, // 114 i32.add
            0x28, 0x02, 0x04, // 115 i32.load offset=4
            0x1A, // 118 drop
            0x20, 0x00, // 119 local.get 0
            0x21, 0x03, // 11b local.set 3
            0x20, 0x03, // 11d local.get 3
            0x28, 0x02, 0x00, // 11f i32.load
            0x1A, // 122 drop
            0x0B, // 123 end
        ];
        let found = of(&code);
        let store = Mem { base: Some(Reg::SP), index: None, scale: 1, disp: 12, size: 4, read: false, write: true };
        assert_eq!(at(&found, 0x10D).mem, Some(store));
        let load = Mem { index: Some(Reg(1)), disp: 4, read: true, write: false, ..store };
        assert_eq!(at(&found, 0x115).mem, Some(load));
        // The local holds something else now.
        assert_eq!(at(&found, 0x11F).mem.map(|mem| mem.base), Some(Some(Reg(3))));
    }

    #[test]
    fn classes() {
        for (name, class, packed) in [
            ("visit_i32x4_add", Class::IntAdd, 16),
            ("visit_f64x2_relaxed_madd", Class::FloatFused, 16),
            ("visit_f32x4_neg", Class::Logic, 16),
            ("visit_i8x16_shuffle", Class::Shuffle, 16),
            ("visit_i32x4_splat", Class::Move, 16),
            ("visit_v128_load32_zero", Class::Move, 0),
            ("visit_v128_load8_lane", Class::Shuffle, 16),
            ("visit_i32_trunc_sat_f32_s", Class::Convert, 0),
            ("visit_f32_trunc", Class::FloatOther, 0),
            ("visit_i64_rem_u", Class::IntDiv, 0),
            ("visit_memory_fill", Class::Block, 0),
            ("visit_i32_eqz", Class::Compare, 0),
        ] {
            assert_eq!(kind(name), (class, packed), "{name}");
        }
        assert_eq!(describe(&Operator::I32Add).0, "visit_i32_add");
    }

    #[test]
    fn damaged_code() {
        let stop = [(0x100, Flow::Stop)];
        // No operator, a constant cut off, a drop with nothing to drop, a branch too far out.
        assert_eq!(flows(&of(&[0xFF])), stop);
        assert_eq!(flows(&of(&[0x41])), stop);
        assert_eq!(flows(&of(&[0x1A, 0x0B])), stop);
        assert_eq!(flows(&of(&[0x0C, 0x05, 0x0B])), stop);
        // Runs off the end, with a branch still open.
        assert_eq!(flows(&of(&[0x01])), stop);
        assert_eq!(flows(&of(&[0x02, 0x40, 0x0C, 0x00])), [(0x100, Flow::Next), (0x102, Flow::Stop)]);
        assert!(of(&[]).is_empty());
        for first in 0..=255 {
            for second in 0..=255 {
                of(&[first, second, 0x0B]);
            }
        }
    }
}
