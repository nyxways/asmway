//! What a conditional jump asks, in words.

use std::collections::BTreeMap;

use wasmparser::Operator;

use super::expression::{MAX_BEFORE, Machine, relation};
use super::text::{mnemonic, operator, text};
use crate::model::{Flow, Function, Image, Insn};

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
    match test(image, &before) {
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

/// When the value on top after the straight code is not 0 and when it is.
fn test(image: &Image, ops: &[Operator]) -> Option<(String, String)> {
    let mut machine = Machine::new(image, ops, true);
    (0..ops.len()).for_each(|at| machine.step(at));
    machine.test()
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

#[cfg(test)]
mod tests {
    use wasmparser::MemArg;

    use super::super::expression::MAX_DEPTH;
    use super::*;
    use crate::model::{Signature, Wasm};

    fn words(ops: &[Operator]) -> Option<(String, String)> {
        let image = Image {
            names: [(0x500, "mix".to_owned())].into(),
            wasm: Some(Wasm {
                reached: Default::default(),
                types: vec![Signature { takes: 1, gives: 1 }],
                functions: vec![(0, 0x500)],
            }),
            ..Image::default()
        };
        test(&image, ops)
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
        assert_eq!(words(&[get(0), load(8)]), pair("load32(l0 + 8) != 0", "load32(l0 + 8) == 0"));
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
    fn signs_and_widths_are_said() {
        let shifted = [get(0), number(4), Operator::I32ShrS];
        assert_eq!(words(&shifted), pair("l0 >>s 4 != 0", "l0 >>s 4 == 0"));
        // Sign extension of the low byte changes the value, and so does a wrap.
        assert_eq!(words(&[get(0), Operator::I32Extend8S]), pair("sext8(l0) != 0", "sext8(l0) == 0"));
        assert_eq!(words(&[get(0), Operator::I32WrapI64, Operator::I32Eqz]), pair("low32(l0) == 0", "low32(l0) != 0"));
        let masked = [get(0), get(1), Operator::I32And, load(4)];
        assert_eq!(words(&masked), pair("load32((l0 & l1) + 4) != 0", "load32((l0 & l1) + 4) == 0"));
        // A load is not said after a store that can change it.
        let store = Operator::I32Store { memarg: zero() };
        assert_eq!(words(&[get(0), load(0), get(1), get(2), store, Operator::I32Eqz]), None);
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
