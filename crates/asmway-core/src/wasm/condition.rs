//! What a conditional jump asks, in words.

use std::collections::BTreeMap;

use wasmparser::Operator;

use super::text::{constant, function_name, mnemonic, operator, text};
use crate::model::{Flow, Function, Image, Insn};

/// How deep operators are put into words inside each other.
const MAX_DEPTH: u32 = 4;
/// How many operators before the jump are looked at.
const MAX_BEFORE: usize = 64;

/// See `isa::condition`.
pub fn condition(
    image: &Image,
    function: &Function,
    jump: &Insn,
    setter: Option<&Insn>,
    labels: &BTreeMap<u64, String>,
) -> (String, String) {
    let insns = super::decode(image, function);
    let at = insns.partition_point(|insn| insn.address < jump.address);
    // The straight code that runs into the jump, the last operator first until it is turned around.
    let mut before = Vec::new();
    let mut next = jump.address;
    for insn in insns.get(..at).unwrap_or_default().iter().rev().take(MAX_BEFORE) {
        let follows = insn.address.checked_add(u64::from(insn.len)) == Some(next);
        if !follows || !matches!(insn.flow, Flow::Next | Flow::Call(_)) {
            break;
        }
        let Some(one) = operator(image, function, insn).filter(|one| !is_control(one)) else { break };
        before.push(one);
        next = insn.address;
    }
    before.reverse();

    // `if` jumps past its body when the value is 0.
    let inverted = matches!(operator(image, function, jump), Some(Operator::If { .. }));
    let stack = Stack { image, ops: &before };
    match stack.test(before.len()) {
        Some((yes, no)) if inverted => (no, yes),
        Some(words) => words,
        None => {
            let name = if inverted { "if" } else { "br_if" };
            let last = setter.or_else(|| at.checked_sub(1).and_then(|at| insns.get(at)));
            let after = last.map(|insn| format!(" after `{}`", text(image, function, insn, labels)));
            let after = after.unwrap_or_default();
            (format!("{name}{after}"), format!("not {name}{after}"))
        }
    }
}

/// See `isa::sets_flags`.
pub fn sets_flags(image: &Image, function: &Function, insn: &Insn) -> bool {
    let Some(one) = operator(image, function, insn) else { return false };
    let name = mnemonic(&one);
    let (kind, rest) = name.split_once('.').unwrap_or(("", name.as_str()));
    match one {
        Operator::LocalGet { .. }
        | Operator::LocalTee { .. }
        | Operator::Call { .. }
        | Operator::CallIndirect { .. } => true,
        _ if kind == "i32" => !rest.starts_with("store"),
        _ => matches!(kind, "i64" | "f32" | "f64") && (rest == "eqz" || relation(rest).is_some()),
    }
}

/// Where the stack can come from another place than the operator before.
fn is_control(operator: &Operator) -> bool {
    let name = mnemonic(operator);
    matches!(name.as_str(), "block" | "loop" | "if" | "else" | "end" | "unreachable" | "delegate" | "rethrow")
        || ["br", "return", "throw", "try", "catch", "resume", "switch", "suspend"]
            .iter()
            .any(|start| name.starts_with(start))
}

/// The sign of a comparison, its opposite, and whether it reads the numbers as signed.
fn relation(name: &str) -> Option<(&'static str, &'static str, bool)> {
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
        "div" | "div_s" | "div_u" => "/",
        "rem_s" | "rem_u" => "%",
        "and" => "&",
        "or" => "|",
        "xor" => "^",
        "shl" => "<<",
        "shr_s" | "shr_u" => ">>",
        _ => return None,
    })
}

/// A value on the operand stack, in words.
enum Value {
    /// A name or a number.
    Atom(String),
    /// An operation.
    Compound(String),
    /// A comparison: when it holds and when it does not.
    Test(String, String),
}

impl Value {
    /// As an operand of arithmetic.
    fn inner(self) -> String {
        match self {
            Self::Atom(text) => text,
            Self::Compound(text) | Self::Test(text, _) => format!("({text})"),
        }
    }

    /// As a side of a comparison, which binds less than arithmetic.
    fn side(self) -> String {
        match self {
            Self::Atom(text) | Self::Compound(text) => text,
            Self::Test(text, _) => format!("({text})"),
        }
    }

    /// When it is not 0 and when it is.
    fn test(self) -> (String, String) {
        match self {
            Self::Atom(text) | Self::Compound(text) => (format!("{text} != 0"), format!("{text} == 0")),
            Self::Test(yes, no) => (yes, no),
        }
    }
}

/// The operand stack after straight code. A position is the number of operators before it.
struct Stack<'a> {
    image: &'a Image,
    ops: &'a [Operator<'a>],
}

impl Stack<'_> {
    /// When the value on top at `end` is not 0 and when it is.
    fn test(&self, end: usize) -> Option<(String, String)> {
        self.value(end, 0).map(|(value, _)| value.test())
    }

    /// How many values an operator takes and gives. `None`: not known here.
    fn arity(&self, one: &Operator) -> Option<(u32, u32)> {
        let wasm = self.image.wasm.as_ref();
        let signature = |index: usize| wasm.and_then(|wasm| wasm.types.get(index));
        match *one {
            Operator::Call { function_index } => {
                let index = usize::try_from(function_index).ok()?;
                let &(kind, _) = wasm?.functions.get(index)?;
                signature(kind).map(|found| (found.takes, found.gives))
            }
            Operator::CallIndirect { type_index, .. } => {
                let found = signature(usize::try_from(type_index).ok()?)?;
                Some((found.takes.checked_add(1)?, found.gives))
            }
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
            Operator::Nop => Some((0, 0)),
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

    /// Where the operators start that make what the operator at `at` takes.
    fn start_of(&self, mut at: usize) -> Option<usize> {
        let (mut need, _) = self.arity(self.ops.get(at)?)?;
        while need > 0 {
            at = at.checked_sub(1)?;
            let (takes, gives) = self.arity(self.ops.get(at)?)?;
            need = need.checked_sub(gives)?.checked_add(takes)?;
        }
        Some(at)
    }

    /// A local that is written after `at` no longer names what was read or made there.
    fn local(&self, index: u32, at: usize) -> Option<Value> {
        let written = self.ops.get(at.checked_add(1)?..).unwrap_or_default().iter().any(|one| {
            matches!(*one, Operator::LocalSet { local_index } | Operator::LocalTee { local_index }
                if local_index == index)
        });
        (!written).then(|| Value::Atom(format!("l{index}")))
    }

    /// The value on top at `end`, and where the operators that make it start.
    fn value(&self, mut end: usize, depth: u32) -> Option<(Value, usize)> {
        if depth >= MAX_DEPTH {
            return None;
        }
        // Stores and other operators that give nothing can stand between the value and its use.
        let (at, one) = loop {
            let at = end.checked_sub(1)?;
            let one = self.ops.get(at)?;
            match self.arity(one)?.1 {
                0 => end = self.start_of(at)?,
                1 => break (at, one),
                _ => return None,
            }
        };
        let deeper = depth.saturating_add(1);
        let atom = |text: String| Some(Value::Atom(text));
        let value = match *one {
            Operator::LocalGet { local_index } | Operator::LocalTee { local_index } => self.local(local_index, at),
            Operator::GlobalGet { global_index } => atom(format!("g{global_index}")),
            Operator::I32Const { value } => atom(constant(self.image, i64::from(value))),
            Operator::I64Const { value } => atom(constant(self.image, value)),
            Operator::F32Const { value } => atom(f32::from_bits(value.bits()).to_string()),
            Operator::F64Const { value } => atom(f64::from_bits(value.bits()).to_string()),
            Operator::Call { function_index } => {
                function_name(self.image, function_index).and_then(|name| atom(format!("{name}()")))
            }
            _ => return self.operation(at, one, deeper),
        };
        Some((value?, self.start_of(at)?))
    }

    /// The value of an operator that works on other values.
    fn operation(&self, at: usize, one: &Operator, depth: u32) -> Option<(Value, usize)> {
        let name = mnemonic(one);
        let (kind, rest) = name.split_once('.')?;
        let takes = self.arity(one)?.0;
        let (top, start) = self.value(at, depth)?;
        if takes == 1 {
            let value = if rest == "eqz" {
                match top {
                    Value::Test(yes, no) => Value::Test(no, yes),
                    other => {
                        let (yes, no) = other.test();
                        Value::Test(no, yes)
                    }
                }
            } else if rest.starts_with("load") {
                let address = top.side();
                let offset = match *one {
                    Operator::I32Load { memarg }
                    | Operator::I64Load { memarg }
                    | Operator::F32Load { memarg }
                    | Operator::F64Load { memarg }
                    | Operator::I32Load8S { memarg }
                    | Operator::I32Load8U { memarg }
                    | Operator::I32Load16S { memarg }
                    | Operator::I32Load16U { memarg }
                    | Operator::I64Load8S { memarg }
                    | Operator::I64Load8U { memarg }
                    | Operator::I64Load16S { memarg }
                    | Operator::I64Load16U { memarg }
                    | Operator::I64Load32S { memarg }
                    | Operator::I64Load32U { memarg } => memarg.offset,
                    _ => return None,
                };
                let offset = match i64::try_from(offset).ok()? {
                    0 => String::new(),
                    offset => format!(" + {}", constant(self.image, offset)),
                };
                Value::Atom(format!("[{address}{offset}]"))
            } else if rest.starts_with("wrap_") || rest.starts_with("extend") {
                top
            } else {
                return None;
            };
            return Some((value, start));
        }
        if takes != 2 {
            return None;
        }
        let (under, start) = self.value(start, depth)?;
        let value = if let Some((yes, no, signed)) = relation(rest) {
            let (a, b) = (under.side(), top.side());
            let note = if signed { " (signed)" } else { "" };
            let holds = format!("{a} {yes} {b}{note}");
            // With a NaN, neither an order nor its opposite holds.
            let fails = if kind.starts_with('f') && !matches!(yes, "==" | "!=") {
                format!("not {holds}")
            } else {
                format!("{a} {no} {b}{note}")
            };
            Value::Test(holds, fails)
        } else {
            let mut sign = arithmetic(rest)?;
            let a = under.inner();
            let mut b = top.inner();
            if sign == "+"
                && let Some(number) = b.strip_prefix('-')
            {
                sign = "-";
                b = number.to_owned();
            }
            Value::Compound(format!("{a} {sign} {b}"))
        };
        Some((value, start))
    }
}

#[cfg(test)]
mod tests {
    use wasmparser::MemArg;

    use super::*;
    use crate::model::{Signature, Wasm};

    fn words(ops: &[Operator]) -> Option<(String, String)> {
        let image = Image {
            names: [(0x500, "mix".to_owned())].into(),
            wasm: Some(Wasm { types: vec![Signature { takes: 1, gives: 1 }], functions: vec![(0, 0x500)] }),
            ..Image::default()
        };
        Stack { image: &image, ops }.test(ops.len())
    }

    fn pair(yes: &str, no: &str) -> Option<(String, String)> {
        Some((yes.to_owned(), no.to_owned()))
    }

    fn get(local_index: u32) -> Operator<'static> {
        Operator::LocalGet { local_index }
    }

    fn tee(local_index: u32) -> Operator<'static> {
        Operator::LocalTee { local_index }
    }

    fn number(value: i32) -> Operator<'static> {
        Operator::I32Const { value }
    }

    fn load(offset: u64) -> Operator<'static> {
        Operator::I32Load { memarg: MemArg { align: 2, max_align: 2, offset, ..zero() } }
    }

    fn zero() -> MemArg {
        MemArg { align: 0, max_align: 0, offset: 0, target: wasmparser::MemArgTarget::Memory(0), ordering: None }
    }

    #[test]
    fn comparisons() {
        assert_eq!(words(&[get(2), Operator::I32Eqz]), pair("l2 == 0", "l2 != 0"));
        let step = [get(4), number(2), Operator::I32Add, get(6), Operator::I32Ne];
        assert_eq!(words(&step), pair("l4 + 2 != l6", "l4 + 2 == l6"));
        let signed = [get(3), get(5), Operator::I32LtS];
        assert_eq!(words(&signed), pair("l3 < l5 (signed)", "l3 >= l5 (signed)"));
        let float = [get(0), get(1), Operator::F32Lt];
        assert_eq!(words(&float), pair("l0 < l1", "not l0 < l1"));
        let negated = [get(0), get(1), Operator::I32LtU, Operator::I32Eqz];
        assert_eq!(words(&negated), pair("l0 >= l1", "l0 < l1"));
    }

    #[test]
    fn values_that_are_tested_against_zero() {
        assert_eq!(words(&[get(1)]), pair("l1 != 0", "l1 == 0"));
        assert_eq!(words(&[get(0), load(8)]), pair("[l0 + 8] != 0", "[l0 + 8] == 0"));
        let counter = [get(14), number(-4), Operator::I32Add, tee(14)];
        assert_eq!(words(&counter), pair("l14 != 0", "l14 == 0"));
        assert_eq!(words(&[get(2), Operator::Call { function_index: 0 }]), pair("mix() != 0", "mix() == 0"));
        let both = [get(0), get(1), Operator::I32LtU, get(2), get(3), Operator::I32LtU, Operator::I32And];
        assert_eq!(words(&both), pair("(l0 < l1) & (l2 < l3) != 0", "(l0 < l1) & (l2 < l3) == 0"));
    }

    #[test]
    fn statements_between_the_operands() {
        let store = Operator::I32Store { memarg: zero() };
        let set = Operator::LocalSet { local_index: 7 };
        let ops = [get(0), get(2), set, get(2), get(3), store, get(1), Operator::I32Eq];
        assert_eq!(words(&ops), pair("l0 == l1", "l0 != l1"));
    }

    #[test]
    fn what_cannot_be_put_in_words() {
        assert_eq!(words(&[]), None);
        assert_eq!(words(&[Operator::I32Ne]), None);
        assert_eq!(words(&[get(0), get(1), Operator::Select]), None);
        // The first operand is the old value of l4.
        assert_eq!(words(&[get(4), get(4), number(1), Operator::I32Add, tee(4), Operator::I32Ne]), None);
        let mut deep = vec![get(0)];
        for _ in 0..MAX_DEPTH {
            deep.extend([number(1), Operator::I32Add]);
        }
        assert_eq!(words(&deep), None);
    }
}
