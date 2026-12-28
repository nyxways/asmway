//! One operator as text.

use std::collections::BTreeMap;

use wasmparser::{BinaryReader, MemArg, Operator, OperatorsReader};

use crate::model::{Flow, Function, Image, Insn};
use crate::values::Holder;

/// Below this, a constant is taken to be a number, also where data starts at 0.
const LOWEST_ADDRESS: u64 = 0x1000;

const ELSE: u8 = 0x05;

/// The operator at the address of the instruction.
pub(super) fn operator<'a>(image: &'a Image, function: &Function, insn: &Insn) -> Option<Operator<'a>> {
    let bytes = bytes_of(image, function, insn)?;
    // The reader takes `else` only inside an `if` that it has read itself.
    if bytes.first() == Some(&ELSE) {
        return Some(Operator::Else);
    }
    // The reader panics on an offset that overflows.
    insn.address.checked_add(u64::try_from(bytes.len()).ok()?)?;
    OperatorsReader::new(BinaryReader::new(bytes, insn.address)).read().ok()
}

/// Up to the end of the function, because `len` cannot say the length of a long `br_table`.
fn bytes_of<'a>(image: &'a Image, function: &Function, insn: &Insn) -> Option<&'a [u8]> {
    let rest = function.address.saturating_add(function.size).saturating_sub(insn.address);
    let rest = usize::try_from(rest).ok().filter(|&rest| rest >= usize::from(insn.len));
    rest.and_then(|rest| image.read(insn.address, rest)).or_else(|| image.read(insn.address, usize::from(insn.len)))
}

/// The name of the operator in the text format.
pub(super) fn mnemonic(operator: &Operator) -> String {
    const PREFIXES: [&str; 22] = [
        "i32", "i64", "f32", "f64", "v128", "i8x16", "i16x8", "i32x4", "i64x2", "f32x4", "f64x2", "local", "global",
        "memory", "table", "ref", "data", "elem", "struct", "array", "i31", "atomic",
    ];
    let name = visitor_name(operator);
    let name = name.strip_prefix("visit_").unwrap_or(name);
    if name.starts_with("typed_select") {
        return "select".to_owned();
    }
    match name.split_once('_') {
        Some((head, rest)) if PREFIXES.contains(&head) => {
            let mut rest = rest.replacen("atomic_", "atomic.", 1);
            if let Some(at) = rest.find("rmw")
                && let Some(end) = rest.get(at..).and_then(|tail| tail.find('_')).map(|found| at.saturating_add(found))
            {
                rest.replace_range(end..=end, ".");
            }
            format!("{head}.{rest}")
        }
        _ => name.to_owned(),
    }
}

/// `wasmparser` has no names of its own but those of its visitor.
fn visitor_name(operator: &Operator) -> &'static str {
    macro_rules! names {
        ($( @$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
            match operator {
                $( Operator::$op { .. } => stringify!($visit), )*
                _ => "unknown",
            }
        };
    }
    wasmparser::for_each_operator!(names)
}

/// The memory operand and the lane number, which many operators have under the same field names.
pub(super) fn immediates(operator: &Operator) -> (Option<MemArg>, Option<u8>) {
    let mut memory = None;
    let mut number = None;
    macro_rules! field {
        (memarg $value:ident) => {
            memory = Some(*$value);
        };
        (lane $value:ident) => {
            number = Some(*$value);
        };
        ($other:ident $value:ident) => {
            let _ = $value;
        };
    }
    macro_rules! fields {
        ($( @$proposal:ident $op:ident $({ $($arg:ident: $argty:ty),* })? => $visit:ident ($($ann:tt)*))*) => {
            match operator {
                $( Operator::$op $({ $($arg),* })? => { $($( field!($arg $arg); )*)? } )*
                _ => {}
            }
        };
    }
    wasmparser::for_each_operator!(fields);
    (memory, number)
}

/// Whether the number is the address of data.
pub(super) fn is_data(image: &Image, value: u64) -> bool {
    value >= LOWEST_ADDRESS
        && image.segments.iter().any(|segment| {
            !segment.executable
                && value.checked_sub(segment.address).is_some_and(|offset| offset < segment.bytes.len() as u64)
        })
}

/// A constant, or `[data]` for an address, which another build would have different.
pub(super) fn constant(image: &Image, value: i64) -> String {
    if u64::try_from(value).is_ok_and(|address| is_data(image, address)) {
        "[data]".to_owned()
    } else {
        value.to_string()
    }
}

/// The number of a `const` operator.
pub(super) fn literal(image: &Image, operator: &Operator) -> Option<String> {
    Some(match *operator {
        Operator::I32Const { value } => constant(image, i64::from(value)),
        Operator::I64Const { value } => constant(image, value),
        Operator::F32Const { value } => {
            let number = f32::from_bits(value.bits());
            if number.is_nan() { format!("nan:0x{:08x}", value.bits()) } else { number.to_string() }
        }
        Operator::F64Const { value } => {
            let number = f64::from_bits(value.bits());
            if number.is_nan() { format!("nan:0x{:016x}", value.bits()) } else { number.to_string() }
        }
        Operator::V128Const { value } => format!("0x{:032x}", u128::from_le_bytes(*value.bytes())),
        _ => return None,
    })
}

/// The display name of the function with this index.
pub(super) fn function_name(image: &Image, index: u32) -> Option<String> {
    let index = usize::try_from(index).ok()?;
    let &(_, address) = image.wasm.as_ref()?.functions.get(index)?;
    image.label(address)
}

/// See `isa::text`.
pub fn text(image: &Image, function: &Function, insn: &Insn, labels: &BTreeMap<u64, String>) -> String {
    let Some(operator) = operator(image, function, insn) else {
        let bytes = image.read(insn.address, usize::from(insn.len)).unwrap_or_default();
        let bytes: Vec<String> = bytes.iter().map(|byte| format!("0x{byte:02x}")).collect();
        return format!("db {}", bytes.join(", "));
    };
    let name = mnemonic(&operator);
    match operand(image, insn, labels, &operator) {
        Some(operand) => format!("{name} {operand}"),
        None => name,
    }
}

/// What follows the name. Indexes of types, tables and segments are left out: they depend on the layout.
fn operand(image: &Image, insn: &Insn, labels: &BTreeMap<u64, String>, operator: &Operator) -> Option<String> {
    let label = |address: &u64| labels.get(address).cloned().unwrap_or_else(|| "[code]".to_owned());
    match *operator {
        Operator::LocalGet { local_index: index }
        | Operator::LocalSet { local_index: index }
        | Operator::LocalTee { local_index: index }
        | Operator::GlobalGet { global_index: index }
        | Operator::GlobalSet { global_index: index } => Some(index.to_string()),
        Operator::I32Const { .. }
        | Operator::I64Const { .. }
        | Operator::F32Const { .. }
        | Operator::F64Const { .. }
        | Operator::V128Const { .. } => literal(image, operator),
        Operator::I8x16Shuffle { lanes } => Some(lanes.map(|lane| lane.to_string()).join(" ")),
        Operator::Call { function_index }
        | Operator::ReturnCall { function_index }
        | Operator::RefFunc { function_index } => {
            Some(function_name(image, function_index).unwrap_or_else(|| "[code]".to_owned()))
        }
        Operator::If { .. }
        | Operator::Else
        | Operator::Br { .. }
        | Operator::BrIf { .. }
        | Operator::BrTable { .. } => match &insn.flow {
            Flow::Jump(to) | Flow::Branch(to) | Flow::TailBranch(to) => Some(label(to)),
            Flow::Switch(to) => Some(to.iter().map(label).collect::<Vec<_>>().join(", ")),
            Flow::Return => Some("return".to_owned()),
            _ => None,
        },
        _ => {
            let (memory, lane) = immediates(operator);
            let offset = memory.map(|memory| memory.offset).filter(|&offset| offset != 0).map(|offset| {
                let number = if is_data(image, offset) { "[data]".to_owned() } else { offset.to_string() };
                format!("offset={number}")
            });
            let parts: Vec<String> = offset.into_iter().chain(lane.map(|lane| lane.to_string())).collect();
            (!parts.is_empty()).then(|| parts.join(" "))
        }
    }
}

/// See `isa::register`.
pub fn register(holder: Holder) -> String {
    match holder {
        Holder::General(reg) => match reg.0 {
            number @ 0..4 => format!("l{number}"),
            number @ 6..48 => format!("l{}", number.saturating_sub(2)),
            number @ 48..64 => format!("s{}", 63_u8.saturating_sub(number)),
            number => format!("r{number}"),
        },
        Holder::Vector(number) => format!("v{number}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Arch, Class, Facts, Reg, Segment, Signature, Wasm};

    /// The operator of `code`, which is at 0x100, with 16 bytes of data at 0x2000 and function 0 named at 0x500.
    fn line(code: &[u8], flow: Flow, labels: &[(u64, &str)]) -> String {
        let segment =
            |address, bytes: &[u8], executable| Segment { address, bytes: bytes.to_vec(), executable, writable: false };
        let image = Image {
            arch: Arch::Wasm,
            segments: vec![segment(0x100, code, true), segment(0x2000, &[0; 16], false)],
            names: [(0x500, "_ZN3foo3bar17h05af221e174051e9E".to_owned())].into(),
            wasm: Some(Wasm {
                reached: Default::default(),
                types: vec![Signature { takes: 0, gives: 0 }],
                functions: vec![(0, 0x500)],
            }),
            ..Image::default()
        };
        let function = Function { address: 0x100, size: code.len() as u64, name: None };
        let labels = labels.iter().map(|&(address, label)| (address, label.to_owned())).collect();
        let len = u8::try_from(code.len()).unwrap();
        let insn = Insn { address: 0x100, len, flow, facts: Facts::nothing(Class::Other) };
        text(&image, &function, &insn, &labels)
    }

    fn plain(code: &[u8]) -> String {
        line(code, Flow::Next, &[])
    }

    #[test]
    fn names_and_immediates() {
        assert_eq!(plain(&[0x20, 2]), "local.get 2");
        assert_eq!(plain(&[0x6a]), "i32.add");
        assert_eq!(plain(&[0x28, 2, 8]), "i32.load offset=8");
        assert_eq!(plain(&[0x2d, 0, 0]), "i32.load8_u");
        assert_eq!(plain(&[0x41, 0x7c]), "i32.const -4");
        assert_eq!(plain(&[0x43, 0, 0, 0xc0, 0x3f]), "f32.const 1.5");
        assert_eq!(plain(&[0x0b]), "end");
        assert_eq!(plain(&[0x05]), "else");
        assert_eq!(plain(&[0x02, 0x40]), "block");
        // i32x4.extract_lane 3
        assert_eq!(plain(&[0xfd, 0x1b, 3]), "i32x4.extract_lane 3");
        // i32.atomic.rmw.add
        assert_eq!(plain(&[0xfe, 0x1e, 2, 0]), "i32.atomic.rmw.add");
    }

    #[test]
    fn addresses_are_names_or_data() {
        assert_eq!(plain(&[0x10, 0]), "call foo::bar");
        assert_eq!(plain(&[0x10, 9]), "call [code]");
        // i32.const 0x2000 and 0x3000, a load from offset 0x2004
        assert_eq!(plain(&[0x41, 0x80, 0xc0, 0]), "i32.const [data]");
        assert_eq!(plain(&[0x41, 0x80, 0xe0, 0]), "i32.const 12288");
        assert_eq!(plain(&[0x28, 2, 0x84, 0x40]), "i32.load offset=[data]");
    }

    #[test]
    fn targets_are_labels() {
        assert_eq!(line(&[0x0d, 0], Flow::Branch(0x100), &[(0x100, "b2")]), "br_if b2");
        assert_eq!(line(&[0x0c, 1], Flow::Jump(0x108), &[]), "br [code]");
        assert_eq!(line(&[0x0c, 1], Flow::Return, &[]), "br return");
        let table = line(&[0x0e, 1, 0, 0], Flow::Switch(vec![0x100, 0x104]), &[(0x100, "b1"), (0x104, "b2")]);
        assert_eq!(table, "br_table b1, b2");
    }

    #[test]
    fn bytes_that_are_no_operator() {
        assert_eq!(plain(&[0x28]), "db 0x28");
        assert_eq!(plain(&[0xff]), "db 0xff");
        assert_eq!(plain(&[]), "db ");
    }

    #[test]
    fn registers() {
        let name = |number| register(Holder::General(Reg(number)));
        assert_eq!([name(0), name(3), name(6), name(47)], ["l0", "l3", "l4", "l45"]);
        assert_eq!([name(63), name(48), name(4)], ["s0", "s15", "r4"]);
    }
}
