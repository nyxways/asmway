//! A SPIR-V module, the form that Vulkan takes a shader in. As with DXIL, each instruction becomes an operation of the
//! shared loader of bytecode that takes and gives nothing, so that only what it does and where it jumps is known.
//!
//! Lines come from `OpLine`. Which function the code was inlined from is only said by the instructions of
//! `NonSemantic.Shader.DebugInfo.100`. What the GPU runs is made of this by the driver: a finding says nothing of speed.

use std::collections::{HashMap, HashSet};

use super::LoadError;
use super::managed::Managed;
use crate::bytecode::{Act, Method, Op, Relation};
use crate::model::{Arch, Class, Frame, Image, Lines};

const MAGIC: [u8; 4] = [0x03, 0x02, 0x23, 0x07];
/// Words before the first instruction.
const HEADER: usize = 5;
/// Deeper chains of inlining or of scopes are taken for damage.
const MOST_INLINED: usize = 64;

pub(super) fn is_spirv(file: &[u8]) -> bool {
    file.starts_with(&MAGIC)
}

/// The numbers of the instructions that are told apart by name.
mod code {
    pub const NAME: u16 = 5;
    pub const STRING: u16 = 7;
    pub const LINE: u16 = 8;
    pub const EXT_INST_IMPORT: u16 = 11;
    pub const EXT_INST: u16 = 12;
    pub const TYPE_INT: u16 = 21;
    pub const CONSTANT: u16 = 43;
    pub const FUNCTION: u16 = 54;
    pub const FUNCTION_END: u16 = 56;
    pub const FUNCTION_CALL: u16 = 57;
    pub const VARIABLE: u16 = 59;
    pub const LOAD: u16 = 61;
    pub const STORE: u16 = 62;
    pub const ACCESS_CHAIN: u16 = 65;
    pub const IN_BOUNDS_ACCESS_CHAIN: u16 = 66;
    pub const PTR_ACCESS_CHAIN: u16 = 67;
    pub const COPY_OBJECT: u16 = 83;
    pub const LABEL: u16 = 248;
    pub const BRANCH: u16 = 249;
    pub const BRANCH_CONDITIONAL: u16 = 250;
    pub const SWITCH: u16 = 251;
    pub const KILL: u16 = 252;
    pub const RETURN: u16 = 253;
    pub const RETURN_VALUE: u16 = 254;
    pub const UNREACHABLE: u16 = 255;
    pub const NO_LINE: u16 = 317;
    pub const TERMINATE_INVOCATION: u16 = 4416;
    pub const DEMOTE_TO_HELPER: u16 = 5380;
}

/// The instructions of `NonSemantic.Shader.DebugInfo.100` that are read.
mod debug {
    pub const FUNCTION: u32 = 20;
    pub const LEXICAL_BLOCK: u32 = 21;
    pub const SCOPE: u32 = 23;
    pub const NO_SCOPE: u32 = 24;
    pub const INLINED_AT: u32 = 25;
    pub const SOURCE: u32 = 35;
    pub const LINE: u32 = 103;
    pub const NO_LINE: u32 = 104;
}

/// What the whole module says of its numbers.
#[derive(Default)]
struct Module<'a> {
    names: HashMap<u32, String>,
    strings: HashMap<u32, String>,
    constants: HashMap<u32, u32>,
    /// The sets of extended instructions: `GLSL.std.450` and the debug information.
    math: HashSet<u32>,
    debug_sets: HashSet<u32>,
    /// The nodes of the debug information: what each is, and its operands.
    nodes: HashMap<u32, (u32, &'a [u32])>,
    /// The integer types of 64 bits and the values of them, which make the cases of a `switch` longer.
    wide_types: HashSet<u32>,
    wide: HashSet<u32>,
    /// The storage class of the variable that a pointer points into.
    storage: HashMap<u32, u32>,
}

/// Where an instruction is, before the chain of inlining is followed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
struct Place {
    /// The file and the line.
    line: Option<(u32, u32)>,
    scope: Option<u32>,
    inlined_at: Option<u32>,
}

struct Found {
    kind: Kind,
    place: Place,
}

enum Kind {
    Plain(&'static str, Class),
    /// Of a function of the module, by its number.
    Invoke(u32),
    /// Of a resource, by what is done with it.
    Call(&'static str),
    Jump(u32),
    Branch(u32),
    Switch(Vec<u32>),
    Return,
    Unreachable,
    /// The value that a `switch` takes.
    Value,
}

impl Kind {
    /// The labels that it can go to.
    fn targets(&self) -> &[u32] {
        match self {
            Self::Jump(to) | Self::Branch(to) => std::slice::from_ref(to),
            Self::Switch(to) => to,
            _ => &[],
        }
    }
}

/// One function with a body.
struct Body {
    id: u32,
    found: Vec<Found>,
    /// The index of the first instruction of each block by its label.
    labels: HashMap<u32, usize>,
}

pub(super) fn load(file: &[u8]) -> Result<(Image, Lines), LoadError> {
    let damaged = LoadError::Damaged("SPIR-V");
    let (words, rest) = file.as_chunks::<4>();
    if !rest.is_empty() || words.len() < HEADER {
        return Err(damaged);
    }
    let words: Vec<u32> = words.iter().map(|word| u32::from_le_bytes(*word)).collect();
    let mut module = Module::default();
    let mut bodies: Vec<Body> = Vec::new();
    let mut body: Option<Body> = None;
    let mut place = Place::default();
    let mut at = HEADER;
    while let Some(&first) = words.get(at) {
        let count = usize::from((first >> 16) as u16);
        let operands = at.checked_add(count).filter(|_| count > 0).and_then(|end| words.get(at + 1..end));
        let Some(operands) = operands else { return Err(damaged) };
        at += count;
        let op = first as u16;
        module.declare(op, operands);
        match op {
            code::FUNCTION => {
                let id = operands.get(1).copied().ok_or(damaged.clone())?;
                body = Some(Body { id, found: Vec::new(), labels: HashMap::new() });
                place = Place::default();
            }
            // A function of another module has no block.
            code::FUNCTION_END => bodies.extend(body.take().filter(|body| !body.labels.is_empty())),
            code::LABEL => {
                if let (Some(body), Some(&label)) = (body.as_mut(), operands.first()) {
                    body.labels.insert(label, body.found.len());
                }
            }
            code::LINE => {
                if let &[file, line, ..] = operands {
                    place.line = Some((file, line));
                }
            }
            code::NO_LINE => place.line = None,
            code::EXT_INST if operands.get(2).is_some_and(|set| module.debug_sets.contains(set)) => {
                module.debug(operands, &mut place);
            }
            _ => {
                if let Some(body) = body.as_mut() {
                    module.instruction(op, operands, place, &mut body.found);
                    // Lines and scopes end with their block.
                    if matches!(op, code::BRANCH..=code::UNREACHABLE | code::TERMINATE_INVOCATION) {
                        place = Place::default();
                    }
                }
            }
        }
    }
    // Cut off inside of a function, which would be left out without a word.
    if body.is_some() {
        return Err(damaged);
    }
    build(&module, bodies)
}

fn build(module: &Module<'_>, bodies: Vec<Body>) -> Result<(Image, Lines), LoadError> {
    let mut managed = Managed::default();
    let mut names: HashMap<u32, String> = HashMap::new();
    let mut taken: HashSet<String> = HashSet::new();
    let mut addresses = Vec::new();
    // All of them first: a call can come before the function that it calls.
    for body in &bodies {
        let name = module.name(body.id);
        // Two functions can have the same name.
        let name = if taken.contains(&name) { format!("{name} %{}", body.id) } else { name };
        taken.insert(name.clone());
        names.insert(body.id, name.clone());
        addresses.push(managed.method(name, &vec![0; body.found.len()]));
    }
    for (body, address) in bodies.iter().zip(addresses) {
        // WHY: a jump to a label that was not found would make up a loop.
        let known = |found: &Found| found.kind.targets().iter().all(|label| body.labels.contains_key(label));
        if !body.found.iter().all(known) {
            return Err(LoadError::Damaged("SPIR-V label"));
        }
        let at = |label: u32| body.labels.get(&label).map_or(address, |&index| address + index as u64);
        let ops = body
            .found
            .iter()
            .zip(address..)
            .map(|(found, address)| {
                let call = |managed: &mut Managed, callee: &str| {
                    let target = Some(managed.name(callee));
                    ("call", Some(callee.into()), Act::Call { target, pops: 0, pushes: 0, wide: false })
                };
                let (name, operand, act) = match &found.kind {
                    Kind::Plain(name, class) => {
                        (*name, None, Act::Plain { class: *class, pops: 0, pushes: 0, wide: false })
                    }
                    Kind::Invoke(id) => call(&mut managed, &names.get(id).cloned().unwrap_or_else(|| module.name(*id))),
                    Kind::Call(callee) => call(&mut managed, callee),
                    Kind::Jump(to) => ("OpBranch", None, Act::Jump(at(*to))),
                    Kind::Branch(to) => {
                        ("OpBranchConditional", None, Act::Branch { to: at(*to), relation: Relation::True, pops: 0 })
                    }
                    Kind::Switch(to) => ("OpSwitch", None, Act::Switch(to.iter().map(|&to| at(to)).collect())),
                    Kind::Return => ("OpReturn", None, Act::Return { pops: 0 }),
                    Kind::Unreachable => ("OpUnreachable", None, Act::Throw),
                    Kind::Value => ("value", None, Act::Constant { value: None, wide: false }),
                };
                Op { address, len: 1, name, operand, act }
            })
            .collect();
        managed.body(address, Method { ops, handlers: Vec::new() });
        let own = names.get(&body.id).map(String::as_str).unwrap_or_default();
        module.lines(&mut managed, own, address, &body.found);
    }
    managed.finish(Arch::SpirV)
}

/// A string of the module: UTF-8 in words, ended by a zero byte.
fn string(words: &[u32]) -> String {
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).take_while(|&byte| byte != 0).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

impl<'a> Module<'a> {
    fn declare(&mut self, op: u16, operands: &'a [u32]) {
        match (op, operands) {
            (code::NAME, [id, rest @ ..]) => {
                self.names.insert(*id, string(rest));
            }
            (code::STRING, [id, rest @ ..]) => {
                self.strings.insert(*id, string(rest));
            }
            (code::EXT_INST_IMPORT, [id, rest @ ..]) => match string(rest).as_str() {
                "GLSL.std.450" => {
                    self.math.insert(*id);
                }
                "NonSemantic.Shader.DebugInfo.100" => {
                    self.debug_sets.insert(*id);
                }
                _ => {}
            },
            (code::TYPE_INT, [id, 64, ..]) => {
                self.wide_types.insert(*id);
            }
            (code::CONSTANT, [_, id, value, ..]) => {
                self.constants.insert(*id, *value);
            }
            (code::VARIABLE, [_, id, class, ..]) => {
                self.storage.insert(*id, *class);
            }
            (
                code::ACCESS_CHAIN | code::IN_BOUNDS_ACCESS_CHAIN | code::PTR_ACCESS_CHAIN | code::COPY_OBJECT,
                [_, id, base, ..],
            ) => {
                if let Some(&class) = self.storage.get(base) {
                    self.storage.insert(*id, class);
                }
            }
            _ => {}
        }
        if let [kind, id, ..] = operands
            && self.wide_types.contains(kind)
        {
            self.wide.insert(*id);
        }
    }

    /// An extended instruction of the debug information: `type, result, set, instruction, operands`.
    fn debug(&mut self, operands: &'a [u32], place: &mut Place) {
        let [_, id, _, instruction, rest @ ..] = operands else { return };
        match *instruction {
            debug::FUNCTION | debug::LEXICAL_BLOCK | debug::INLINED_AT | debug::SOURCE => {
                self.nodes.insert(*id, (*instruction, rest));
            }
            debug::SCOPE => {
                place.scope = rest.first().copied();
                place.inlined_at = rest.get(1).copied();
            }
            debug::NO_SCOPE => (place.scope, place.inlined_at) = (None, None),
            debug::LINE => {
                if let [source, line, ..] = rest
                    && let (Some(file), Some(&line)) = (self.file_of(*source), self.constants.get(line))
                {
                    place.line = Some((file, line));
                }
            }
            debug::NO_LINE => place.line = None,
            _ => {}
        }
    }

    /// The string of the name of the file of a `DebugSource`.
    fn file_of(&self, source: u32) -> Option<u32> {
        match self.nodes.get(&source)? {
            (debug::SOURCE, operands) => operands.first().copied(),
            _ => None,
        }
    }

    fn name(&self, id: u32) -> String {
        match self.names.get(&id).filter(|name| !name.is_empty()) {
            Some(name) => name.clone(),
            None => format!("%{id}"),
        }
    }

    fn instruction(&self, op: u16, operands: &[u32], place: Place, found: &mut Vec<Found>) {
        let mut add = |kind| found.push(Found { kind, place });
        match (op, operands) {
            (code::FUNCTION_CALL, [_, _, callee, ..]) => add(Kind::Invoke(*callee)),
            (code::BRANCH, [to, ..]) => add(Kind::Jump(*to)),
            (code::BRANCH_CONDITIONAL, [_, taken, other, ..]) => {
                add(Kind::Branch(*taken));
                add(Kind::Jump(*other));
            }
            (code::SWITCH, [selector, default, cases @ ..]) => {
                let literal = if self.wide.contains(selector) { 2 } else { 1 };
                let targets = cases.chunks_exact(literal + 1).filter_map(|case| case.last().copied());
                add(Kind::Value);
                add(Kind::Switch(std::iter::once(*default).chain(targets).collect()));
            }
            (code::RETURN | code::RETURN_VALUE, _) => add(Kind::Return),
            (code::UNREACHABLE, _) => add(Kind::Unreachable),
            (code::KILL | code::TERMINATE_INVOCATION, _) => {
                add(Kind::Call("discard"));
                add(Kind::Unreachable);
            }
            (code::DEMOTE_TO_HELPER, _) => add(Kind::Call("discard")),
            (code::LOAD, [_, _, pointer, ..]) => add(match self.storage.get(pointer) {
                Some(&class) if is_buffer(class) => Kind::Call("bufferLoad"),
                // The handle of an image or a sampler.
                Some(0) => Kind::Plain("OpLoad", Class::Nothing),
                _ => Kind::Plain("OpLoad", Class::Move),
            }),
            (code::STORE, [pointer, ..]) => add(match self.storage.get(pointer) {
                Some(&class) if is_buffer(class) => Kind::Call("bufferStore"),
                _ => Kind::Plain("OpStore", Class::Move),
            }),
            (code::EXT_INST, [_, _, set, instruction, ..]) => {
                // Other sets, such as the printing of values, only say something to a tool.
                if self.math.contains(set) {
                    let (name, class) = math(*instruction);
                    add(Kind::Plain(name, class));
                }
            }
            // Say something to the compiler and do nothing: variables, undefined values, the shape of loops and branches.
            (1 | 55 | code::VARIABLE | 246 | 247, _) => {}
            _ => add(match resource(op) {
                Some(callee) => Kind::Call(callee),
                None => {
                    let (name, class) = plain(op);
                    Kind::Plain(name, class)
                }
            }),
        }
    }

    /// The frames of a place, the innermost function first. `own` is the function that the code is in.
    fn frames(
        &self,
        managed: &mut Managed,
        functions: &mut HashMap<String, usize>,
        own: &str,
        place: Place,
    ) -> Vec<Frame> {
        let mut number = |managed: &mut Managed, name: &str| {
            *functions.entry(name.to_owned()).or_insert_with(|| managed.function(name))
        };
        let file = |managed: &mut Managed, id: u32| self.strings.get(&id).map(|name| managed.file(name));
        let mut frames = Vec::new();
        if place.scope.is_none() {
            if let Some((source, line)) = place.line {
                let function = Some(number(managed, own));
                frames.push(Frame { file: file(managed, source), line, function });
            }
            return frames;
        }
        let (mut scope, mut inlined_at, mut line) = (place.scope, place.inlined_at, place.line);
        while let Some(id) = scope.filter(|_| frames.len() < MOST_INLINED) {
            let (name, source) = self.scope(id);
            let function = name.map(|name| number(managed, name));
            let source = line.map(|(file, _)| file).or(source);
            let source = source.and_then(|id| file(managed, id));
            frames.push(Frame { file: source, line: line.map_or(0, |(_, line)| line), function });
            // `DebugInlinedAt`: line, scope, and where that one was inlined.
            let Some(&(debug::INLINED_AT, operands)) = inlined_at.and_then(|id| self.nodes.get(&id)) else { break };
            scope = operands.get(1).copied();
            inlined_at = operands.get(2).copied();
            let outer = operands.first().and_then(|id| self.constants.get(id)).copied();
            let file = scope.and_then(|scope| self.scope(scope).1);
            line = file.zip(outer);
        }
        frames
    }

    /// The name of the function of a scope, which can be a block inside one, and the string of the name of its file.
    fn scope(&self, mut id: u32) -> (Option<&str>, Option<u32>) {
        let mut file = None;
        for _ in 0..MOST_INLINED {
            match self.nodes.get(&id) {
                // Name, type, source, line, column, scope.
                Some(&(debug::FUNCTION, operands)) => {
                    file = file.or_else(|| self.file_of(*operands.get(2)?));
                    let name = operands.first().and_then(|name| self.strings.get(name));
                    return (name.map(String::as_str), file);
                }
                // Source, line, column, scope.
                Some(&(debug::LEXICAL_BLOCK, operands)) => {
                    file = file.or_else(|| self.file_of(*operands.first()?));
                    let Some(&outer) = operands.get(3) else { break };
                    id = outer;
                }
                _ => break,
            }
        }
        (None, file)
    }

    fn lines(&self, managed: &mut Managed, own: &str, address: u64, found: &[Found]) {
        let mut functions = HashMap::new();
        let mut known: HashMap<Place, Vec<Frame>> = HashMap::new();
        for (found, address) in found.iter().zip(address..) {
            let frames =
                known.entry(found.place).or_insert_with(|| self.frames(managed, &mut functions, own, found.place));
            managed.frames(address..address + 1, frames);
        }
    }
}

/// Memory outside of the shader: `Uniform`, `PushConstant`, `StorageBuffer` and `PhysicalStorageBuffer`.
fn is_buffer(class: u32) -> bool {
    matches!(class, 2 | 9 | 12 | 5349)
}

/// What an instruction does with an image, a buffer or other invocations.
fn resource(op: u16) -> Option<&'static str> {
    Some(match op {
        87 | 91 => "sample",
        88 | 92 => "sampleLod",
        89 | 93 => "sampleCmp",
        90 | 94 => "sampleCmpLod",
        95 => "textureLoad",
        96 => "gather",
        97 => "gatherCmp",
        98 => "imageLoad",
        99 => "imageStore",
        103..=107 => "getDimensions",
        207..=215 => "derivative",
        224 => "barrier",
        227..=242 => "atomic",
        _ => return None,
    })
}

fn plain(op: u16) -> (&'static str, Class) {
    match op {
        61 => ("OpLoad", Class::Move),
        65..=67 => ("OpAccessChain", Class::Move),
        79 => ("OpVectorShuffle", Class::Move),
        80 => ("OpCompositeConstruct", Class::Move),
        81 => ("OpCompositeExtract", Class::Move),
        82 => ("OpCompositeInsert", Class::Move),
        83 => ("OpCopyObject", Class::Move),
        84 => ("OpTranspose", Class::Move),
        86 => ("OpSampledImage", Class::Nothing),
        100 => ("OpImage", Class::Nothing),
        109 => ("OpConvertFToU", Class::Convert),
        110 => ("OpConvertFToS", Class::Convert),
        111 => ("OpConvertSToF", Class::Convert),
        112 => ("OpConvertUToF", Class::Convert),
        113 => ("OpUConvert", Class::Convert),
        114 => ("OpSConvert", Class::Convert),
        115 => ("OpFConvert", Class::Convert),
        124 => ("OpBitcast", Class::Move),
        126 => ("OpSNegate", Class::IntAdd),
        127 => ("OpFNegate", Class::FloatOther),
        128 => ("OpIAdd", Class::IntAdd),
        129 => ("OpFAdd", Class::FloatAdd),
        130 => ("OpISub", Class::IntAdd),
        131 => ("OpFSub", Class::FloatAdd),
        132 => ("OpIMul", Class::IntMul),
        133 => ("OpFMul", Class::FloatMul),
        134 => ("OpUDiv", Class::IntDiv),
        135 => ("OpSDiv", Class::IntDiv),
        136 => ("OpFDiv", Class::FloatDiv),
        137 => ("OpUMod", Class::IntDiv),
        138 => ("OpSRem", Class::IntDiv),
        139 => ("OpSMod", Class::IntDiv),
        140 => ("OpFRem", Class::FloatDiv),
        141 => ("OpFMod", Class::FloatDiv),
        142 => ("OpVectorTimesScalar", Class::FloatMul),
        143 => ("OpMatrixTimesScalar", Class::FloatMul),
        144 => ("OpVectorTimesMatrix", Class::FloatFused),
        145 => ("OpMatrixTimesVector", Class::FloatFused),
        146 => ("OpMatrixTimesMatrix", Class::FloatFused),
        148 => ("OpDot", Class::FloatFused),
        154 => ("OpAny", Class::Logic),
        155 => ("OpAll", Class::Logic),
        164..=168 => ("OpLogical", Class::Logic),
        169 => ("OpSelect", Class::Compare),
        170..=179 => ("OpICompare", Class::Compare),
        180..=191 => ("OpFCompare", Class::Compare),
        194..=196 => ("OpShift", Class::Shift),
        197..=200 => ("OpBitwise", Class::Logic),
        245 => ("OpPhi", Class::Move),
        _ => ("instruction", Class::Other),
    }
}

/// An instruction of `GLSL.std.450`.
fn math(instruction: u32) -> (&'static str, Class) {
    match instruction {
        1..=3 | 8..=10 => ("round", Class::FloatOther),
        4 => ("fabs", Class::FloatOther),
        13..=25 => ("trig", Class::FloatOther),
        26 => ("pow", Class::FloatOther),
        27 | 29 => ("exp", Class::FloatOther),
        28 | 30 => ("log", Class::FloatOther),
        31 => ("sqrt", Class::FloatOther),
        32 => ("rsqrt", Class::FloatOther),
        37..=39 | 79 => ("min", Class::Compare),
        40..=42 | 80 => ("max", Class::Compare),
        43..=45 | 81 => ("clamp", Class::Compare),
        46 => ("mix", Class::FloatFused),
        50 => ("fma", Class::FloatFused),
        _ => ("intrinsic", Class::Other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Flow;

    /// Puts a module together.
    struct Words(Vec<u32>);

    impl Words {
        fn new() -> Self {
            Self(vec![0x0723_0203, 0x0001_0300, 0, 100, 0])
        }

        fn op(&mut self, code: u16, operands: &[u32]) -> &mut Self {
            self.0.push((operands.len() as u32 + 1) << 16 | u32::from(code));
            self.0.extend_from_slice(operands);
            self
        }

        fn text(&mut self, code: u16, id: u32, text: &str) -> &mut Self {
            let mut bytes = text.as_bytes().to_vec();
            bytes.resize((bytes.len() / 4 + 1) * 4, 0);
            let mut operands = vec![id];
            operands.extend(bytes.as_chunks::<4>().0.iter().map(|word| u32::from_le_bytes(*word)));
            self.op(code, &operands)
        }

        fn bytes(&self) -> Vec<u8> {
            self.0.iter().flat_map(|word| word.to_le_bytes()).collect()
        }
    }

    /// A loop that samples in a function `tap` that was inlined into `fs_main`, and then a call of `helper`,
    /// which comes after it.
    fn shader() -> Vec<u8> {
        let mut words = Words::new();
        words.text(code::EXT_INST_IMPORT, 1, "NonSemantic.Shader.DebugInfo.100");
        words.text(code::STRING, 2, "a.hlsl").text(code::STRING, 3, "fs_main").text(code::STRING, 4, "tap");
        words.text(code::NAME, 5, "fs_main").text(code::NAME, 6, "helper");
        // The lines 3 and 11.
        words.op(code::CONSTANT, &[7, 8, 3]).op(code::CONSTANT, &[7, 9, 11]);
        let ext = |words: &mut Words, id: u32, instruction: u32, rest: &[u32]| {
            let mut operands = vec![10, id, 1, instruction];
            operands.extend_from_slice(rest);
            words.op(code::EXT_INST, &operands);
        };
        ext(&mut words, 11, debug::SOURCE, &[2]);
        ext(&mut words, 12, debug::FUNCTION, &[3, 0, 11, 9, 1, 0]);
        ext(&mut words, 13, debug::FUNCTION, &[4, 0, 11, 8, 1, 0]);
        ext(&mut words, 14, debug::INLINED_AT, &[9, 12]);
        words.op(code::FUNCTION, &[20, 5, 0, 21]).op(code::LABEL, &[30]).op(code::BRANCH, &[31]);
        words.op(code::LABEL, &[31]).op(246, &[32, 31, 0]);
        ext(&mut words, 15, debug::SCOPE, &[13, 14]);
        ext(&mut words, 16, debug::LINE, &[11, 8, 8, 8, 8]);
        words.op(88, &[22, 40, 41, 42, 2, 43]).op(code::BRANCH_CONDITIONAL, &[44, 31, 32]);
        words.op(code::LABEL, &[32]).op(code::FUNCTION_CALL, &[20, 45, 6]).op(code::RETURN, &[]);
        words.op(code::FUNCTION_END, &[]);
        words.op(code::FUNCTION, &[20, 6, 0, 21]).op(code::LABEL, &[50]).op(code::KILL, &[]);
        words.op(code::FUNCTION_END, &[]);
        words.bytes()
    }

    #[test]
    fn blocks_calls_and_the_chain_of_inlining() {
        let file = shader();
        assert!(is_spirv(&file));
        let (image, lines) = load(&file).unwrap();
        let function = image.functions.first().unwrap();
        assert_eq!(function.name.as_deref(), Some("fs_main"));
        let insns = crate::isa::decode(&image, function);
        let header = function.address + 1;
        assert!(insns.iter().any(|insn| insn.flow == Flow::Branch(header)));
        let calls: Vec<_> = insns
            .iter()
            .filter_map(|insn| match insn.flow {
                Flow::Call(target) => image.name_at(target?),
                _ => None,
            })
            .collect();
        assert_eq!(calls, ["sampleLod", "helper"]);
        // The function that comes later is the one that is called.
        let helper = image.functions.get(1).unwrap().address;
        assert!(insns.iter().any(|insn| insn.flow == Flow::Call(Some(helper))));
        let frames = lines.at(header);
        let named: Vec<_> = frames.iter().map(|f| (lines.functions[f.function.unwrap()].as_str(), f.line)).collect();
        assert_eq!(named, [("tap", 3), ("fs_main", 11)]);
    }

    #[test]
    fn a_cut_module_and_a_lost_label_are_damage() {
        let file = shader();
        // Without the end of the last function, and in the middle of an instruction.
        for cut in [file.len() - 4, HEADER * 4 + 4] {
            assert_eq!(load(&file[..cut]).map(|_| ()), Err(LoadError::Damaged("SPIR-V")));
        }
        let mut words = Words::new();
        words.op(code::FUNCTION, &[20, 5, 0, 21]).op(code::LABEL, &[30]).op(code::BRANCH, &[99]);
        words.op(code::FUNCTION_END, &[]);
        assert_eq!(load(&words.bytes()).map(|_| ()), Err(LoadError::Damaged("SPIR-V label")));
    }
}
