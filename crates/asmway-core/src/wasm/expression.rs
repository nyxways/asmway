//! The operand stack of straight code with what its values are in words, for statements and for conditions.
//!
//! The values that can still be told are the top of the stack. When an operator has to happen before one of them could be
//! said, that value and all below it are written out as the operators that make them, which keeps the order of effects.

use std::collections::BTreeMap;

use wasmparser::{MemArgTarget, Operator};

use super::text::{constant, function_name, immediates, literal, mnemonic, operator, text};
use crate::model::{Flow, Function, Image, Insn};

/// How deep operators are put into words inside each other in a condition.
pub(super) const MAX_DEPTH: u32 = 4;
/// How many operators before a jump a condition can be made of.
pub(super) const MAX_BEFORE: usize = 64;
/// How long the operands of one value can be together.
const MAX_TEXT: usize = 160;
/// How many values are held in words, so that looking through them stays cheap.
const MAX_PENDING: usize = 32;

/// What is written, at the operator with this index.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Line {
    /// The operator as it is.
    Operator(usize),
    /// `local.get` of what a `local.tee` has left on the stack.
    Get(usize, u32),
    Statement(usize, String),
}

#[derive(Debug, Clone)]
enum Words {
    /// A name, a number or a call.
    Atom(String),
    /// An addition or a subtraction.
    Sum(String),
    /// Another operation.
    Compound(String),
    /// A comparison: when it holds and when it does not.
    Test(String, String),
}

impl Words {
    fn plain(&self) -> &str {
        match self {
            Self::Atom(text) | Self::Sum(text) | Self::Compound(text) | Self::Test(text, _) => text,
        }
    }

    /// As an operand of arithmetic.
    fn inner(&self) -> String {
        match self {
            Self::Atom(text) => text.clone(),
            Self::Sum(text) | Self::Compound(text) | Self::Test(text, _) => format!("({text})"),
        }
    }

    /// As a side of a comparison, which binds less than arithmetic.
    fn side(&self) -> String {
        match self {
            Self::Atom(text) | Self::Sum(text) | Self::Compound(text) => text.clone(),
            Self::Test(text, _) => format!("({text})"),
        }
    }

    /// When it is not 0 and when it is.
    fn test(&self) -> (String, String) {
        match self {
            Self::Atom(text) | Self::Sum(text) | Self::Compound(text) => {
                (format!("{text} != 0"), format!("{text} == 0"))
            }
            Self::Test(yes, no) => (yes.clone(), no.clone()),
        }
    }
}

/// What a value depends on.
#[derive(Debug, Default)]
struct Needs {
    locals: Vec<u32>,
    global: bool,
    memory: bool,
    trap: bool,
    /// Where the call that the words stand for is.
    call: Option<usize>,
}

impl Needs {
    fn merge(&mut self, other: Self) {
        for local in other.locals {
            if !self.locals.contains(&local) {
                self.locals.push(local);
            }
        }
        self.global |= other.global;
        self.memory |= other.memory;
        self.trap |= other.trap;
        self.call = self.call.or(other.call);
    }
}

#[derive(Debug)]
struct Value {
    words: Words,
    depth: u32,
    needs: Needs,
    /// What is written when the value cannot be said: in the order of the code.
    lines: Vec<Line>,
}

impl Value {
    fn leaf(words: Words, at: usize) -> Self {
        Self { words, depth: 1, needs: Needs::default(), lines: vec![Line::Operator(at)] }
    }

    fn first(&self) -> Option<usize> {
        self.lines.first().map(|line| match *line {
            Line::Operator(at) | Line::Get(at, _) | Line::Statement(at, _) => at,
        })
    }
}

/// The sign of a comparison, its opposite, and whether it reads the numbers as signed.
pub(super) fn relation(name: &str) -> Option<(&'static str, &'static str, bool)> {
    let (name, signed) = match name.split_once('_') {
        Some((name, "s")) => (name, true),
        Some((name, "u")) => (name, false),
        Some(_) => return None,
        None => (name, false),
    };
    let (yes, no) = match name {
        "eq" => ("==", "!="),
        "ne" => ("!=", "=="),
        "lt" => ("<", ">="),
        "ge" => (">=", "<"),
        "le" => ("<=", ">"),
        "gt" => (">", "<="),
        _ => return None,
    };
    Some((yes, no, signed))
}

fn arithmetic(name: &str) -> Option<&'static str> {
    Some(match name {
        "add" => "+",
        "sub" => "-",
        "mul" => "*",
        "div" | "div_u" => "/",
        "div_s" => "/s",
        "rem_u" => "%",
        "rem_s" => "%s",
        "and" => "&",
        "or" => "|",
        "xor" => "^",
        "shl" => "<<",
        "shr_u" => ">>",
        "shr_s" => ">>s",
        _ => return None,
    })
}

/// How many values an operator other than a call takes and gives. `None`: not known here.
fn arity(one: &Operator) -> Option<(usize, usize)> {
    match *one {
        Operator::LocalGet { .. }
        | Operator::GlobalGet { .. }
        | Operator::I32Const { .. }
        | Operator::I64Const { .. }
        | Operator::F32Const { .. }
        | Operator::F64Const { .. }
        | Operator::V128Const { .. }
        | Operator::MemorySize { .. } => Some((0, 1)),
        Operator::LocalSet { .. } | Operator::GlobalSet { .. } | Operator::Drop => Some((1, 0)),
        Operator::LocalTee { .. } => Some((1, 1)),
        Operator::Select | Operator::TypedSelect { .. } | Operator::V128Bitselect => Some((3, 1)),
        Operator::I8x16Shuffle { .. } => Some((2, 1)),
        Operator::MemoryCopy { .. } | Operator::MemoryFill { .. } => Some((3, 0)),
        _ => {
            let name = mnemonic(one);
            let (_, rest) = name.split_once('.')?;
            if rest.contains("atomic") {
                return None;
            }
            if rest.starts_with("load") {
                Some((if rest.ends_with("_lane") { 2 } else { 1 }, 1))
            } else if rest.starts_with("store") {
                Some((2, 0))
            } else if relation(rest).is_some()
                || arithmetic(rest).is_some()
                || matches!(rest, "rotl" | "rotr" | "min" | "max" | "pmin" | "pmax" | "copysign")
                || rest.starts_with("replace_lane")
            {
                Some((2, 1))
            } else if ["eqz", "clz", "ctz", "popcnt", "abs", "neg", "ceil", "floor", "nearest", "sqrt", "not"]
                .contains(&rest)
                || ["wrap_", "extend", "trunc", "convert_", "demote_", "promote_", "reinterpret_", "splat"]
                    .iter()
                    .any(|start| rest.starts_with(start))
                || rest.starts_with("extract_lane")
                || matches!(rest, "any_true" | "all_true" | "bitmask")
            {
                Some((1, 1))
            } else {
                None
            }
        }
    }
}

/// The name of a load or store with the width of the whole type said.
fn access(kind: &str, rest: &str) -> String {
    let (verb, tail) = rest.split_at_checked(if rest.starts_with("load") { 4 } else { 5 }).unwrap_or((rest, ""));
    match (kind, tail) {
        ("i32", "") => format!("{verb}32"),
        ("i64", "") => format!("{verb}64"),
        ("f32", "") => format!("{verb}f32"),
        ("f64", "") => format!("{verb}f64"),
        ("v128", "") => format!("{verb}128"),
        _ => rest.to_owned(),
    }
}

/// The operand stack while straight code is read.
pub(super) struct Machine<'a> {
    image: &'a Image,
    ops: &'a [Operator<'a>],
    /// For a condition: a call is said by its name alone, whatever its arguments are.
    brief: bool,
    /// The top of the stack. What is below is not known.
    pending: Vec<Value>,
    out: Vec<Line>,
}

impl<'a> Machine<'a> {
    pub(super) fn new(image: &'a Image, ops: &'a [Operator<'a>], brief: bool) -> Self {
        Self { image, ops, brief, pending: Vec::new(), out: Vec::new() }
    }

    /// When the value on top is not 0 and when it is.
    pub(super) fn test(&self) -> Option<(String, String)> {
        self.pending.last().filter(|value| value.depth <= MAX_DEPTH).map(|value| value.words.test())
    }

    /// Writes out the `count` lowest values.
    fn flush(&mut self, count: usize) {
        let count = count.min(self.pending.len());
        self.out.extend(self.pending.drain(..count).flat_map(|value| value.lines));
    }

    fn flush_all(&mut self) {
        self.flush(self.pending.len());
    }

    fn plain(&mut self, at: usize) {
        self.flush_all();
        self.out.push(Line::Operator(at));
    }

    /// Writes out what cannot stay below the `operands` top values when something happens that `changes` it.
    fn settle(&mut self, operands: usize, changes: impl Fn(&Needs) -> bool) {
        let below = self.pending.len().saturating_sub(operands);
        let found = self.pending.iter().take(below).rposition(|value| changes(&value.needs));
        if let Some(found) = found {
            self.flush(found.saturating_add(1));
        }
    }

    fn push(&mut self, value: Value) {
        self.pending.push(value);
        if self.pending.len() > MAX_PENDING {
            self.flush_all();
        }
    }

    pub(super) fn step(&mut self, at: usize) {
        let ops = self.ops;
        let Some(one) = ops.get(at) else { return };
        match *one {
            // A condition is not looked for past these, so the values do not go past them either.
            Operator::Block { .. } | Operator::Loop { .. } | Operator::End => self.flush_all(),
            Operator::Nop => {}
            Operator::LocalGet { local_index } => {
                let mut value = Value::leaf(Words::Atom(format!("l{local_index}")), at);
                value.needs.locals.push(local_index);
                self.push(value);
            }
            Operator::GlobalGet { global_index } => {
                let mut value = Value::leaf(Words::Atom(format!("g{global_index}")), at);
                value.needs.global = true;
                self.push(value);
            }
            Operator::LocalSet { local_index } => self.set_local(at, local_index, false),
            Operator::LocalTee { local_index } => self.set_local(at, local_index, true),
            Operator::GlobalSet { global_index } => {
                if self.pending.is_empty() {
                    return self.plain(at);
                }
                self.settle(1, |needs| needs.call.is_some() || needs.global || needs.trap);
                if let Some(value) = self.pending.pop() {
                    let line = format!("g{global_index} = {}", value.words.plain());
                    self.out.push(Line::Statement(at, line));
                }
            }
            Operator::Call { function_index } => self.call(at, function_index),
            Operator::CallIndirect { type_index, .. } => self.call_indirect(at, type_index),
            Operator::Drop => self.drop_top(at),
            _ => match literal(self.image, one) {
                Some(number) => self.push(Value::leaf(Words::Atom(number), at)),
                None => self.other(at, one),
            },
        }
    }

    fn set_local(&mut self, at: usize, local: u32, keeps: bool) {
        let name = format!("l{local}");
        if self.pending.is_empty() {
            self.plain(at);
        } else {
            self.settle(1, |needs| needs.call.is_some() || needs.locals.contains(&local));
            if let Some(value) = self.pending.pop() {
                self.out.push(Line::Statement(at, format!("{name} = {}", value.words.plain())));
            }
        }
        if keeps {
            let mut value = Value::leaf(Words::Atom(name), at);
            value.needs.locals.push(local);
            value.lines = vec![Line::Get(at, local)];
            self.push(value);
        }
    }

    fn signature(&self, function: u32) -> Option<(usize, usize)> {
        let wasm = self.image.wasm.as_ref()?;
        let &(kind, _) = wasm.functions.get(usize::try_from(function).ok()?)?;
        let found = wasm.types.get(kind)?;
        Some((usize::try_from(found.takes).ok()?, usize::try_from(found.gives).ok()?))
    }

    fn call(&mut self, at: usize, function: u32) {
        let name = function_name(self.image, function).unwrap_or_else(|| "[code]".to_owned());
        let Some((takes, gives)) = self.signature(function) else { return self.plain(at) };
        if !self.brief {
            return self.invoke(at, name, takes, gives);
        }
        self.settle(0, |needs| needs.call.is_some() || needs.memory || needs.global || needs.trap);
        match self.pending.len().checked_sub(takes) {
            Some(left) => self.pending.truncate(left),
            None => self.flush_all(),
        }
        match gives {
            0 => {}
            1 => {
                let mut value = Value::leaf(Words::Atom(format!("{name}()")), at);
                value.needs.call = Some(at);
                self.push(value);
            }
            _ => self.flush_all(),
        }
    }

    fn call_indirect(&mut self, at: usize, type_index: u32) {
        let found = usize::try_from(type_index).ok().and_then(|of| self.image.wasm.as_ref()?.types.get(of).copied());
        let counts = found.and_then(|found| {
            Some((usize::try_from(found.takes).ok()?.checked_add(1)?, usize::try_from(found.gives).ok()?))
        });
        match counts {
            // The last operand is the place in the table.
            Some((takes, gives)) if !self.brief => self.invoke(at, String::new(), takes, gives),
            _ => self.plain(at),
        }
    }

    /// A call of `name`, or through the table when the name is empty.
    fn invoke(&mut self, at: usize, name: String, takes: usize, gives: usize) {
        let Some(below) = self.pending.len().checked_sub(takes) else { return self.plain(at) };
        let operands = self.pending.get(below..).unwrap_or_default();
        let length: usize = operands.iter().map(|value| value.words.plain().len()).sum();
        let lines: usize = operands.iter().map(|value| value.lines.len()).sum();
        // One line says one call.
        let calls = operands.iter().any(|value| value.needs.call.is_some());
        if gives > 1 || calls || length > MAX_TEXT || lines >= MAX_BEFORE {
            return self.plain(at);
        }
        self.settle(takes, |needs| needs.call.is_some() || needs.memory || needs.global || needs.trap);
        let below = self.pending.len().saturating_sub(takes);
        let values = self.pending.split_off(below);
        let said: Vec<&str> = values.iter().map(|value| value.words.plain()).collect();
        let call = match said.split_last() {
            Some((place, arguments)) if name.is_empty() => format!("table[{place}]({})", arguments.join(", ")),
            _ => format!("{name}({})", said.join(", ")),
        };
        if gives == 0 {
            self.out.push(Line::Statement(at, call));
            return;
        }
        let mut result = Value::leaf(Words::Atom(call), at);
        result.lines.clear();
        for value in values {
            result.depth = result.depth.max(value.depth.saturating_add(1));
            result.needs.merge(value.needs);
            result.lines.extend(value.lines);
        }
        result.needs.call = Some(at);
        result.lines.push(Line::Operator(at));
        self.push(result);
    }

    fn drop_top(&mut self, at: usize) {
        if self.brief {
            self.pending.pop();
            return;
        }
        match self.pending.last().and_then(|value| value.needs.call) {
            Some(call) => {
                if let Some(value) = self.pending.pop() {
                    self.out.push(Line::Statement(call, value.words.plain().to_owned()));
                }
            }
            None => self.plain(at),
        }
    }

    /// Stores and operators that only compute.
    fn other(&mut self, at: usize, one: &Operator) {
        let Some((takes, gives)) = arity(one) else { return self.plain(at) };
        let Some(below) = self.pending.len().checked_sub(takes) else { return self.plain(at) };
        let operands = self.pending.get(below..).unwrap_or_default();
        if gives == 0 {
            let Some(line) = self.store(one, operands) else { return self.plain(at) };
            self.settle(takes, |needs| needs.call.is_some() || needs.memory || needs.trap);
            self.pending.truncate(self.pending.len().saturating_sub(takes));
            self.out.push(Line::Statement(at, line));
            return;
        }
        let length: usize = operands.iter().map(|value| value.words.plain().len()).sum();
        let lines: usize = operands.iter().map(|value| value.lines.len()).sum();
        let words = (length <= MAX_TEXT && lines < MAX_BEFORE).then(|| self.compose(one, operands)).flatten();
        let Some(words) = words else { return self.plain(at) };
        let name = mnemonic(one);
        let (kind, rest) = name.split_once('.').unwrap_or(("", name.as_str()));
        let mut result = Value::leaf(words, at);
        result.lines.clear();
        for value in self.pending.split_off(below) {
            result.depth = result.depth.max(value.depth.saturating_add(1));
            result.needs.merge(value.needs);
            result.lines.extend(value.lines);
        }
        result.lines.push(Line::Operator(at));
        result.needs.memory |= rest.starts_with("load") || matches!(one, Operator::MemorySize { .. });
        let integer = matches!(kind, "i32" | "i64");
        let traps = rest.starts_with("div")
            || rest.starts_with("rem")
            || rest.starts_with("trunc_") && !rest.starts_with("trunc_sat");
        result.needs.trap |= integer && traps;
        self.push(result);
    }

    /// The address of a load or store. `None`: it is in another memory, or one lane is moved.
    fn address(&self, one: &Operator, base: &Words) -> Option<String> {
        let (memory, lane) = immediates(one);
        let memory = memory.filter(|memory| matches!(memory.target, MemArgTarget::Memory(0)) && lane.is_none())?;
        if memory.offset == 0 {
            return Some(base.side());
        }
        let base = match base {
            Words::Atom(text) | Words::Sum(text) => text.clone(),
            other => other.inner(),
        };
        let offset = match i64::try_from(memory.offset) {
            Ok(offset) => constant(self.image, offset),
            Err(_) => memory.offset.to_string(),
        };
        Some(format!("{base} + {offset}"))
    }

    fn store(&self, one: &Operator, operands: &[Value]) -> Option<String> {
        let said: Vec<&str> = operands.iter().map(|value| value.words.plain()).collect();
        match one {
            Operator::MemoryCopy { dst_mem: 0, src_mem: 0 } => Some(format!("memory_copy({})", said.join(", "))),
            Operator::MemoryFill { mem: 0 } => Some(format!("memory_fill({})", said.join(", "))),
            _ => {
                let name = mnemonic(one);
                let (kind, rest) = name.split_once('.')?;
                let [address, value] = operands else { return None };
                if !rest.starts_with("store") {
                    return None;
                }
                let address = self.address(one, &address.words)?;
                Some(format!("{}({address}, {})", access(kind, rest), value.words.plain()))
            }
        }
    }

    /// The words of an operator that gives one value. `None`: it says more than the words would.
    fn compose(&self, one: &Operator, operands: &[Value]) -> Option<Words> {
        if matches!(one, Operator::MemorySize { mem: 0 }) {
            return Some(Words::Atom("memory_size()".to_owned()));
        }
        let name = mnemonic(one);
        let (kind, rest) = name.split_once('.').unwrap_or(("", name.as_str()));
        if immediates(one).1.is_some() || matches!(one, Operator::I8x16Shuffle { .. }) {
            return None;
        }
        // A vector operator says how wide its lanes are.
        let lanes = kind.contains('x');
        let said = || operands.iter().map(|value| value.words.plain()).collect::<Vec<_>>().join(", ");
        Some(match operands {
            [top] if rest.starts_with("load") => {
                Words::Atom(format!("{}({})", access(kind, rest), self.address(one, &top.words)?))
            }
            [top] if rest == "eqz" => {
                let (yes, no) = top.words.test();
                Words::Test(no, yes)
            }
            [top] if rest.starts_with("extend_i32") => top.words.clone(),
            [_] => {
                let function = match rest {
                    _ if lanes => name.clone(),
                    "wrap_i64" => "low32".to_owned(),
                    "extend8_s" => "sext8".to_owned(),
                    "extend16_s" => "sext16".to_owned(),
                    "extend32_s" => "sext32".to_owned(),
                    _ => rest.to_owned(),
                };
                Words::Atom(format!("{function}({})", said()))
            }
            [under, top] if !lanes && relation(rest).is_some() => {
                let (yes, no, signed) = relation(rest)?;
                let (a, b) = (under.words.side(), top.words.side());
                let note = if signed { " (signed)" } else { "" };
                let holds = format!("{a} {yes} {b}{note}");
                // With a NaN, neither an order nor its opposite holds.
                let fails = if kind.starts_with('f') && !matches!(yes, "==" | "!=") {
                    format!("not {holds}")
                } else {
                    format!("{a} {no} {b}{note}")
                };
                Words::Test(holds, fails)
            }
            [under, top] => match arithmetic(rest).filter(|_| !lanes) {
                Some(mut sign) => {
                    let a = under.words.inner();
                    let mut b = top.words.inner();
                    if sign == "+"
                        && let Some(number) = b.strip_prefix('-')
                    {
                        sign = "-";
                        b = number.to_owned();
                    }
                    let text = format!("{a} {sign} {b}");
                    if matches!(sign, "+" | "-") { Words::Sum(text) } else { Words::Compound(text) }
                }
                None => Words::Atom(format!("{}({})", if lanes { name.as_str() } else { rest }, said())),
            },
            [first, second, condition] if rest != "bitselect" => Words::Compound(format!(
                "{} ? {} : {}",
                condition.words.inner(),
                first.words.inner(),
                second.words.inner()
            )),
            _ => return None,
        })
    }

    /// A conditional jump takes the value on top, which the condition in words says.
    fn branch(&mut self, at: usize) {
        let Some(value) = self.pending.pop() else { return };
        let near = value.first().is_none_or(|first| at.saturating_sub(first) <= MAX_BEFORE);
        if value.depth > MAX_DEPTH || !near {
            self.pending.push(value);
            return;
        }
        self.flush_all();
        if let Some(call) = value.needs.call {
            self.out.push(Line::Statement(call, value.words.plain().to_owned()));
        }
    }

    /// A `br_table`, which `line` says without what picks the target.
    fn switch(&mut self, at: usize, line: &str) {
        match self.pending.pop() {
            Some(value) => {
                self.flush_all();
                self.out.push(Line::Statement(at, format!("{line} on {}", value.words.plain())));
            }
            None => self.plain(at),
        }
    }
}

/// See `isa::lines`.
pub fn statements(
    image: &Image,
    function: &Function,
    insns: &[Insn],
    labels: &BTreeMap<u64, String>,
) -> Vec<(u64, String)> {
    // What is no operator is only written out, as `unreachable` is, so that can stand in its place.
    let read = |insn: &Insn| operator(image, function, insn).unwrap_or(Operator::Unreachable);
    let ops: Vec<Operator<'_>> = insns.iter().map(read).collect();
    let mut machine = Machine::new(image, &ops, false);
    for (at, insn) in insns.iter().enumerate() {
        match insn.flow {
            Flow::Branch(_) => machine.branch(at),
            Flow::Switch(_) => machine.switch(at, &text(image, function, insn, labels)),
            Flow::Jump(_) | Flow::Return => {}
            _ => machine.step(at),
        }
    }
    machine.flush_all();
    let line = |line: Line| {
        let (at, said) = match line {
            Line::Operator(at) => (at, None),
            Line::Get(at, local) => (at, Some(format!("local.get {local}"))),
            Line::Statement(at, said) => (at, Some(said)),
        };
        let insn = insns.get(at)?;
        Some((insn.address, said.unwrap_or_else(|| text(image, function, insn, labels))))
    };
    machine.out.into_iter().filter_map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Arch, Segment, Signature, Wasm};

    /// The statements of a function of `code` at 0x100. Function 0 takes two values and gives one, function 1 takes one
    /// and gives none.
    fn folded(code: &[u8]) -> Vec<(u64, String)> {
        let segment = Segment { address: 0x100, bytes: code.to_vec(), executable: true, writable: false };
        let image = Image {
            arch: Arch::Wasm,
            segments: vec![segment],
            names: [(0x500, "mix".to_owned()), (0x600, "sink".to_owned())].into(),
            wasm: Some(Wasm {
                reached: Default::default(),
                types: vec![Signature { takes: 2, gives: 1 }, Signature { takes: 1, gives: 0 }],
                functions: vec![(0, 0x500), (1, 0x600)],
            }),
            ..Image::default()
        };
        let function = Function { address: 0x100, size: code.len() as u64, name: None };
        let insns = super::super::decode(&image, &function);
        statements(&image, &function, &insns, &BTreeMap::new())
    }

    fn said(code: &[u8]) -> Vec<String> {
        folded(code).into_iter().map(|(_, line)| line).collect()
    }

    #[test]
    fn a_loop_body_of_clang() {
        // The loop of c-store-to-local-before without its `loop`, `br_if` and `end`.
        let code = [
            0x20, 0x00, // 100 local.get 0
            0x20, 0x03, // 102 local.get 3
            0x42, 0x03, // 104 i64.const 3
            0x89, // 106 i64.rotl
            0x20, 0x02, // 107 local.get 2
            0x29, 0x03, 0x00, // 109 i64.load
            0x85, // 10c i64.xor
            0x22, 0x03, // 10d local.tee 3
            0x37, 0x03, 0x00, // 10f i64.store
            0x20, 0x02, // 112 local.get 2
            0x41, 0x10, // 114 i32.const 16
            0x6A, // 116 i32.add
            0x21, 0x02, // 117 local.set 2
            0x0B, // 119 end
        ];
        let expected = [(0x10D, "l3 = rotl(l3, 3) ^ load64(l2)"), (0x10F, "store64(l0, l3)"), (0x117, "l2 = l2 + 16")];
        assert_eq!(folded(&code), expected.map(|(at, line)| (at, line.to_owned())));
    }

    #[test]
    fn a_load_does_not_move_past_a_store() {
        // local.get 0; i32.load; local.get 0; i32.const 1; i32.store offset=4; local.set 1; end
        let code = [0x20, 0, 0x28, 2, 0, 0x20, 0, 0x41, 1, 0x36, 2, 4, 0x21, 1, 0x0B];
        assert_eq!(said(&code), ["local.get 0", "i32.load", "store32(l0 + 4, 1)", "local.set 1"]);
    }

    #[test]
    fn a_local_that_is_written_is_not_read_later() {
        // local.get 1; local.get 1; i32.const 1; i32.add; local.set 1; local.set 2; end
        let code = [0x20, 1, 0x20, 1, 0x41, 1, 0x6A, 0x21, 1, 0x21, 2, 0x0B];
        assert_eq!(said(&code), ["local.get 1", "l1 = l1 + 1", "local.set 2"]);
    }

    #[test]
    fn calls_have_their_own_lines() {
        // local.get 0; i32.const 2; call 0; local.set 3; local.get 3; call 1; end
        let code = [0x20, 0, 0x41, 2, 0x10, 0, 0x21, 3, 0x20, 3, 0x10, 1, 0x0B];
        assert_eq!(said(&code), ["l3 = mix(l0, 2)", "sink(l3)"]);
        // The result of mix waits while sink is called.
        let code = [0x20, 0, 0x41, 2, 0x10, 0, 0x20, 1, 0x10, 1, 0x1A, 0x0B];
        assert_eq!(said(&code), ["local.get 0", "i32.const 2", "call mix", "sink(l1)", "drop"]);
        // A result that is dropped.
        assert_eq!(said(&[0x20, 0, 0x41, 2, 0x10, 0, 0x1A, 0x0B]), ["mix(l0, 2)"]);
    }

    #[test]
    fn a_branch_takes_its_condition() {
        // block; local.get 0; local.get 1; i32.const 1; i32.add; local.tee 1; i32.ne; br_if 0; end; end
        let code = [0x02, 0x40, 0x20, 0, 0x20, 1, 0x41, 1, 0x6A, 0x22, 1, 0x47, 0x0D, 0, 0x0B, 0x0B];
        assert_eq!(said(&code), ["l1 = l1 + 1"]);
    }

    #[test]
    fn what_cannot_be_folded_stays() {
        // Nothing is on the stack for the first set; the lane of an extract would be lost.
        let code = [0x20, 0, 0xfd, 0x1b, 3, 0x21, 1, 0x0B];
        assert_eq!(said(&code), ["local.get 0", "i32x4.extract_lane 3", "local.set 1"]);
        // local.get 0; local.get 1; local.get 2; memory.copy; end
        let code = [0x20, 0, 0x20, 1, 0x20, 2, 0xfc, 0x0a, 0, 0, 0x0B];
        assert_eq!(said(&code), ["memory_copy(l0, l1, l2)"]);
        // local.get 0; i32.extend8_s; local.get 1; i32.const 4; i32.shr_s; select on local.get 2
        let code = [0x20, 0, 0xc0, 0x20, 1, 0x41, 4, 0x75, 0x20, 2, 0x1b, 0x21, 3, 0x0B];
        assert_eq!(said(&code), ["l3 = l2 ? sext8(l0) : (l1 >>s 4)"]);
    }

    #[test]
    fn long_and_damaged_code_is_borne() {
        let mut code = vec![0x20, 0];
        code.extend([0x45].repeat(10_000));
        code.extend([0x21, 0, 0x0B]);
        assert!(said(&code).len() > 9_000);
        for first in 0..=255 {
            for second in 0..=255 {
                folded(&[0x20, 0, first, second, 0x0B]);
            }
        }
    }
}
