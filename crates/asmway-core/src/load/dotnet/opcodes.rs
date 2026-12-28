//! The instructions of CIL, ECMA-335 partition III.

use std::collections::HashMap;

use super::super::managed::Managed;
use super::metadata::{FIELD, MEMBER_REF, METHOD, METHOD_SPEC, Names, SIGNATURE, TYPE_DEF, TYPE_REF, TYPE_SPEC};
use super::{Act, Op, Relation, Work};

pub(super) struct Context<'c, 'm, 'a> {
    pub(super) names: &'c Names<'m, 'a>,
    pub(super) arguments: &'c [String],
    pub(super) locals: &'c [(u32, &'a str)],
}

/// The name and the stack of a method that a token refers to, kept by token.
#[derive(Clone)]
pub(super) struct Callee {
    name: String,
    parameters: u16,
    this: bool,
    returns: bool,
    /// Of the type of a constructor, with its arguments.
    of: String,
}

fn callee(names: &Names<'_, '_>, token: u32) -> Option<Callee> {
    let (table, row) = ((token >> 24) as usize, token & 0x00ff_ffff);
    let metadata = names.metadata;
    let (name, of, signature) = match table {
        METHOD => {
            let name = names.method(row)?;
            let signature = names.method_signature(metadata.get(METHOD, row, 4)?)?;
            let of = name.split('(').next()?.rsplit_once("..").map(|(of, _)| of.to_owned());
            let of = of.or_else(|| name.split('(').next()?.rsplit_once('.').map(|(of, _)| of.to_owned()))?;
            (name, of, signature)
        }
        MEMBER_REF => {
            let parent = metadata.get(MEMBER_REF, row, 0)?;
            let (kind, at) = (parent & 7, parent >> 3);
            let (of, full) = match kind {
                0 => (names.type_def(at), names.type_def(at)),
                1 => (names.type_of(TYPE_REF, at, false), names.type_of(TYPE_REF, at, false)),
                4 => (names.type_of(TYPE_SPEC, at, false), names.type_of(TYPE_SPEC, at, true)),
                _ => ("?".to_owned(), "?".to_owned()),
            };
            let member = metadata.text(metadata.get(MEMBER_REF, row, 1)?);
            let signature = names.method_signature(metadata.get(MEMBER_REF, row, 2)?)?;
            (format!("{of}.{member}({})", signature.parameters.join(",")), full, signature)
        }
        METHOD_SPEC => {
            let of = metadata.get(METHOD_SPEC, row, 0)?;
            let table = if of & 1 == 0 { METHOD } else { MEMBER_REF };
            return callee(names, (table as u32) << 24 | of >> 1);
        }
        _ => return None,
    };
    let parameters = u16::try_from(signature.parameters.len()).ok()?;
    Some(Callee { name, parameters, this: signature.this, returns: signature.returns, of })
}

fn type_name(names: &Names<'_, '_>, token: u32) -> String {
    let (table, row) = ((token >> 24) as usize, token & 0x00ff_ffff);
    names.type_of(table, row, true)
}

fn field_name(names: &Names<'_, '_>, token: u32) -> Option<String> {
    let (table, row) = ((token >> 24) as usize, token & 0x00ff_ffff);
    let metadata = names.metadata;
    match table {
        FIELD => names.field(row),
        MEMBER_REF => {
            let parent = metadata.get(MEMBER_REF, row, 0)?;
            let of = match parent & 7 {
                0 => names.type_def(parent >> 3),
                1 => names.type_of(TYPE_REF, parent >> 3, false),
                _ => names.type_of(TYPE_SPEC, parent >> 3, false),
            };
            Some(format!("{of}.{}", metadata.text(metadata.get(MEMBER_REF, row, 1)?)))
        }
        _ => None,
    }
}

struct Code<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Code<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let found = *self.bytes.get(self.at..)?.first_chunk()?;
        self.at += N;
        Some(found)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take().map(u8::from_le_bytes)
    }

    fn u16(&mut self) -> Option<u16> {
        self.take().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }

    fn i32(&mut self) -> Option<i32> {
        self.take().map(i32::from_le_bytes)
    }
}

/// From `0x46`: loads and stores through an address.
const INDIRECT: [&str; 18] = [
    "ldind.i1",
    "ldind.u1",
    "ldind.i2",
    "ldind.u2",
    "ldind.i4",
    "ldind.u4",
    "ldind.i8",
    "ldind.i",
    "ldind.r4",
    "ldind.r8",
    "ldind.ref",
    "stind.ref",
    "stind.i1",
    "stind.i2",
    "stind.i4",
    "stind.i8",
    "stind.r4",
    "stind.r8",
];
/// From `0x58`.
const ARITHMETIC: [(&str, Work); 15] = [
    ("add", Work::IntAdd),
    ("sub", Work::IntAdd),
    ("mul", Work::IntMul),
    ("div", Work::IntDiv),
    ("div.un", Work::IntDiv),
    ("rem", Work::IntDiv),
    ("rem.un", Work::IntDiv),
    ("and", Work::Logic),
    ("or", Work::Logic),
    ("xor", Work::Logic),
    ("shl", Work::Shift),
    ("shr", Work::Shift),
    ("shr.un", Work::Shift),
    ("neg", Work::Logic),
    ("not", Work::Logic),
];
const CONVERT: [&str; 8] = ["conv.i1", "conv.i2", "conv.i4", "conv.i8", "conv.r4", "conv.r8", "conv.u4", "conv.u8"];
const CONVERT_UNSIGNED: [&str; 10] = [
    "conv.ovf.i1.un",
    "conv.ovf.i2.un",
    "conv.ovf.i4.un",
    "conv.ovf.i8.un",
    "conv.ovf.u1.un",
    "conv.ovf.u2.un",
    "conv.ovf.u4.un",
    "conv.ovf.u8.un",
    "conv.ovf.i.un",
    "conv.ovf.u.un",
];
const CONVERT_CHECKED: [&str; 8] = [
    "conv.ovf.i1",
    "conv.ovf.u1",
    "conv.ovf.i2",
    "conv.ovf.u2",
    "conv.ovf.i4",
    "conv.ovf.u4",
    "conv.ovf.i8",
    "conv.ovf.u8",
];
/// From `0x90`.
const ELEMENTS: [(&str, u16); 19] = [
    ("ldelem.i1", 1),
    ("ldelem.u1", 1),
    ("ldelem.i2", 2),
    ("ldelem.u2", 2),
    ("ldelem.i4", 4),
    ("ldelem.u4", 4),
    ("ldelem.i8", 8),
    ("ldelem.i", 8),
    ("ldelem.r4", 4),
    ("ldelem.r8", 8),
    ("ldelem.ref", 8),
    ("stelem.i", 8),
    ("stelem.i1", 1),
    ("stelem.i2", 2),
    ("stelem.i4", 4),
    ("stelem.i8", 8),
    ("stelem.r4", 4),
    ("stelem.r8", 8),
    ("stelem.ref", 8),
];

fn plain(class: Work, pops: u16, pushes: u16) -> Act {
    Act::Plain { class, pops, pushes, wide: false }
}

/// The names and the kind of the jumps from `0x2b`, in their short form. `0x38` starts the long ones.
const BRANCHES: [(&str, Relation, u16); 12] = [
    ("brfalse", Relation::False, 1),
    ("brtrue", Relation::True, 1),
    ("beq", Relation::Equal, 2),
    ("bge", Relation::GreaterOrEqual, 2),
    ("bgt", Relation::Greater, 2),
    ("ble", Relation::LessOrEqual, 2),
    ("blt", Relation::Less, 2),
    ("bne.un", Relation::NotEqual, 2),
    ("bge.un", Relation::GreaterOrEqual, 2),
    ("bgt.un", Relation::Greater, 2),
    ("ble.un", Relation::LessOrEqual, 2),
    ("blt.un", Relation::Less, 2),
];
const SHORT_BRANCHES: [&str; 12] = [
    "brfalse.s",
    "brtrue.s",
    "beq.s",
    "bge.s",
    "bgt.s",
    "ble.s",
    "blt.s",
    "bne.un.s",
    "bge.un.s",
    "bgt.un.s",
    "ble.un.s",
    "blt.un.s",
];

pub(super) fn decode(
    context: &Context<'_, '_, '_>,
    bytes: &[u8],
    start: u64,
    managed: &mut Managed,
    calls: &mut HashMap<u32, Callee>,
) -> Option<Vec<Op>> {
    let mut code = Code { bytes, at: 0 };
    let mut ops = Vec::new();
    while code.at < bytes.len() {
        let at = code.at;
        let mut opcode = u16::from(code.u8()?);
        if opcode == 0xfe {
            opcode = 0xfe00 | u16::from(code.u8()?);
        }
        let (name, operand, act) = one(context, opcode, &mut code, start, managed, calls)?;
        let len = (code.at - at) as u32;
        ops.push(Op { address: start + at as u64, len, name, operand: operand.map(String::into_boxed_str), act });
    }
    Some(ops)
}

type Decoded = (&'static str, Option<String>, Act);

fn argument(context: &Context<'_, '_, '_>, number: u16) -> Option<String> {
    context.arguments.get(usize::from(number)).cloned()
}

/// Arguments have the first numbers of the locals.
fn local(context: &Context<'_, '_, '_>, number: u16) -> (u32, String) {
    let name = context.locals.iter().find(|&&(at, _)| at == u32::from(number));
    let name = name.map_or_else(|| number.to_string(), |&(_, name)| name.to_owned());
    (context.arguments.len() as u32 + u32::from(number), name)
}

fn load(local: u32) -> Act {
    Act::Load { local, wide: false }
}

/// What works on arguments and locals. `kind`: 0 load, 1 address, 2 store.
fn variable(context: &Context<'_, '_, '_>, names: [&'static str; 6], is_local: bool, kind: u8, number: u16) -> Decoded {
    let (local, shown) = if is_local {
        local(context, number)
    } else {
        (u32::from(number), argument(context, number).unwrap_or_else(|| number.to_string()))
    };
    let name = names.get(usize::from(kind) + if is_local { 3 } else { 0 }).copied().unwrap_or("?");
    let act = match kind {
        0 => load(local),
        1 => plain(Work::Move, 0, 1),
        _ => Act::Store { local },
    };
    (name, Some(shown), act)
}

const VARIABLES: [&str; 6] = ["ldarg.s", "ldarga.s", "starg.s", "ldloc.s", "ldloca.s", "stloc.s"];
const LONG_VARIABLES: [&str; 6] = ["ldarg", "ldarga", "starg", "ldloc", "ldloca", "stloc"];

fn one(
    context: &Context<'_, '_, '_>,
    opcode: u16,
    code: &mut Code<'_>,
    start: u64,
    managed: &mut Managed,
    calls: &mut HashMap<u32, Callee>,
) -> Option<Decoded> {
    let names = context.names;
    let at = |offset: i64, end: usize| start.wrapping_add_signed(end as i64 + offset);
    let found = |name: &'static str, act: Act| (name, None, act);
    let constant =
        |name, value: i64| (name, Some(value.to_string()), Act::Constant { value: Some(value), wide: false });
    let mut method = |token: u32| match calls.get(&token) {
        Some(known) => Some(known.clone()),
        None => {
            let known = callee(names, token)?;
            calls.insert(token, known.clone());
            Some(known)
        }
    };
    Some(match opcode {
        0x00 => found("nop", Act::Nothing),
        0x01 => found("break", Act::Nothing),
        0x02..=0x05 => {
            let number = opcode - 0x02;
            let name = ["ldarg.0", "ldarg.1", "ldarg.2", "ldarg.3"].get(usize::from(number))?;
            (name, argument(context, number), load(u32::from(number)))
        }
        0x06..=0x09 => {
            let number = opcode - 0x06;
            let name = ["ldloc.0", "ldloc.1", "ldloc.2", "ldloc.3"].get(usize::from(number))?;
            let (local, shown) = local(context, number);
            (name, (shown != number.to_string()).then_some(shown), load(local))
        }
        0x0a..=0x0d => {
            let number = opcode - 0x0a;
            let name = ["stloc.0", "stloc.1", "stloc.2", "stloc.3"].get(usize::from(number))?;
            let (local, shown) = local(context, number);
            (name, (shown != number.to_string()).then_some(shown), Act::Store { local })
        }
        0x0e..=0x10 => variable(context, VARIABLES, false, (opcode - 0x0e) as u8, code.u8()?.into()),
        0x11..=0x13 => variable(context, VARIABLES, true, (opcode - 0x11) as u8, code.u8()?.into()),
        0xfe09..=0xfe0b => variable(context, LONG_VARIABLES, false, (opcode - 0xfe09) as u8, code.u16()?),
        0xfe0c..=0xfe0e => variable(context, LONG_VARIABLES, true, (opcode - 0xfe0c) as u8, code.u16()?),
        0x14 => ("ldnull", Some("null".to_owned()), Act::Constant { value: None, wide: false }),
        0x15..=0x1e => {
            let value = i64::from(opcode) - 0x16;
            let name = [
                "ldc.i4.m1",
                "ldc.i4.0",
                "ldc.i4.1",
                "ldc.i4.2",
                "ldc.i4.3",
                "ldc.i4.4",
                "ldc.i4.5",
                "ldc.i4.6",
                "ldc.i4.7",
                "ldc.i4.8",
            ]
            .get(usize::from(opcode - 0x15))?;
            (name, None, Act::Constant { value: Some(value), wide: false })
        }
        0x1f => constant("ldc.i4.s", i64::from(code.u8()?.cast_signed())),
        0x20 => constant("ldc.i4", i64::from(code.i32()?)),
        0x21 => constant("ldc.i8", i64::from_le_bytes(code.take()?)),
        0x22 => {
            ("ldc.r4", Some(f32::from_le_bytes(code.take()?).to_string()), Act::Constant { value: None, wide: false })
        }
        0x23 => {
            ("ldc.r8", Some(f64::from_le_bytes(code.take()?).to_string()), Act::Constant { value: None, wide: false })
        }
        0x25 => found("dup", Act::Duplicate { slots: 1, below: 0 }),
        0x26 => found("pop", Act::Pop { slots: 1 }),
        0x27 => {
            let called = method(code.u32()?)?;
            let target = managed.name(&called.name);
            ("jmp", Some(called.name), Act::Call { target: Some(target), pops: 0, pushes: 0, wide: false })
        }
        0x28 | 0x6f => {
            let called = method(code.u32()?)?;
            let target = managed.name(&called.name);
            let pops = called.parameters + u16::from(called.this);
            let act = Act::Call { target: Some(target), pops, pushes: u16::from(called.returns), wide: false };
            (if opcode == 0x28 { "call" } else { "callvirt" }, Some(called.name), act)
        }
        0x29 => {
            let token = code.u32()?;
            let blob = names.metadata.get(SIGNATURE, token & 0x00ff_ffff, 0)?;
            let signature = names.method_signature(blob)?;
            // The address of the function is on top of the arguments.
            let pops = u16::try_from(signature.parameters.len()).ok()? + u16::from(signature.this) + 1;
            found("calli", Act::Call { target: None, pops, pushes: u16::from(signature.returns), wide: false })
        }
        0x2a => {
            // What it returns is on the stack or not, so the stack says.
            found("ret", Act::Return { pops: 0 })
        }
        0x2b..=0x44 => {
            let long = opcode >= 0x38;
            let offset = if long { i64::from(code.i32()?) } else { i64::from(code.u8()?.cast_signed()) };
            let to = at(offset, code.at);
            let number = usize::from(opcode - if long { 0x38 } else { 0x2b });
            match number.checked_sub(1) {
                None => found(if long { "br" } else { "br.s" }, Act::Jump(to)),
                Some(number) => {
                    let &(name, relation, pops) = BRANCHES.get(number)?;
                    let name = if long { name } else { SHORT_BRANCHES.get(number)? };
                    found(name, Act::Branch { to, relation, pops })
                }
            }
        }
        0x45 => {
            let count = code.u32()?;
            let offsets = (0..count).map(|_| code.i32()).collect::<Option<Vec<_>>>()?;
            let end = code.at;
            let mut to: Vec<u64> = offsets.into_iter().map(|offset| at(offset.into(), end)).collect();
            // And on to the next instruction.
            to.push(at(0, end));
            to.sort_unstable();
            to.dedup();
            found("switch", Act::Switch(to))
        }
        0x46..=0x50 => found(INDIRECT.get(usize::from(opcode - 0x46))?, plain(Work::Move, 1, 1)),
        0x51..=0x57 => found(INDIRECT.get(usize::from(opcode - 0x46))?, plain(Work::Move, 2, 0)),
        0xdf => found("stind.i", plain(Work::Move, 2, 0)),
        0x58..=0x66 => {
            let &(name, class) = ARITHMETIC.get(usize::from(opcode - 0x58))?;
            found(name, plain(class, if opcode >= 0x65 { 1 } else { 2 }, 1))
        }
        0x67..=0x6e => found(CONVERT.get(usize::from(opcode - 0x67))?, plain(Work::Convert, 1, 1)),
        0x76 => found("conv.r.un", plain(Work::Convert, 1, 1)),
        0x82..=0x8b => found(CONVERT_UNSIGNED.get(usize::from(opcode - 0x82))?, plain(Work::Convert, 1, 1)),
        0xb3..=0xba => found(CONVERT_CHECKED.get(usize::from(opcode - 0xb3))?, plain(Work::Convert, 1, 1)),
        0xd1 => found("conv.u2", plain(Work::Convert, 1, 1)),
        0xd2 => found("conv.u1", plain(Work::Convert, 1, 1)),
        0xd3 => found("conv.i", plain(Work::Convert, 1, 1)),
        0xd4 => found("conv.ovf.i", plain(Work::Convert, 1, 1)),
        0xd5 => found("conv.ovf.u", plain(Work::Convert, 1, 1)),
        0xe0 => found("conv.u", plain(Work::Convert, 1, 1)),
        0xd6 => found("add.ovf", plain(Work::IntAdd, 2, 1)),
        0xd7 => found("add.ovf.un", plain(Work::IntAdd, 2, 1)),
        0xd8 => found("mul.ovf", plain(Work::IntMul, 2, 1)),
        0xd9 => found("mul.ovf.un", plain(Work::IntMul, 2, 1)),
        0xda => found("sub.ovf", plain(Work::IntAdd, 2, 1)),
        0xdb => found("sub.ovf.un", plain(Work::IntAdd, 2, 1)),
        0xc3 => found("ckfinite", plain(Work::Compare, 1, 1)),
        0x70 => {
            code.u32()?;
            found("cpobj", plain(Work::Move, 2, 0))
        }
        0x71 => ("ldobj", Some(type_name(names, code.u32()?)), plain(Work::Move, 1, 1)),
        0x72 => {
            let text = format!("{:?}", names.metadata.user(code.u32()? & 0x00ff_ffff));
            ("ldstr", Some(text), Act::Constant { value: None, wide: false })
        }
        0x73 => {
            let called = method(code.u32()?)?;
            // An allocation and the constructor that runs on it. One of the build is followed; of another one, the
            // type says more.
            let target = match managed.defined(&called.name) {
                Some(address) => address,
                None => managed.name(&format!("new {}", called.of)),
            };
            let act = Act::Call { target: Some(target), pops: called.parameters, pushes: 1, wide: false };
            ("newobj", Some(called.name), act)
        }
        0x74 => ("castclass", Some(type_name(names, code.u32()?)), plain(Work::Move, 1, 1)),
        0x75 => ("isinst", Some(type_name(names, code.u32()?)), plain(Work::Compare, 1, 1)),
        0x79 => ("unbox", Some(type_name(names, code.u32()?)), plain(Work::Move, 1, 1)),
        0xa5 => ("unbox.any", Some(type_name(names, code.u32()?)), plain(Work::Move, 1, 1)),
        0x7a => found("throw", Act::Throw),
        0xfe1a => found("rethrow", Act::Throw),
        0x7b..=0x80 => {
            let field = field_name(names, code.u32()?)?;
            let address = managed.field_address(&field);
            let (name, act) = match opcode {
                0x7b => ("ldfld", Act::Field { address, object: true, write: false, wide: false }),
                0x7c => ("ldflda", Act::MethodRef { address, pops: 1 }),
                0x7d => ("stfld", Act::Field { address, object: true, write: true, wide: false }),
                0x7e => ("ldsfld", Act::Field { address, object: false, write: false, wide: false }),
                0x7f => ("ldsflda", Act::MethodRef { address, pops: 0 }),
                _ => ("stsfld", Act::Field { address, object: false, write: true, wide: false }),
            };
            (name, Some(field), act)
        }
        0x81 => ("stobj", Some(type_name(names, code.u32()?)), plain(Work::Move, 2, 0)),
        0x8c | 0x8d => {
            let of = type_name(names, code.u32()?);
            let (name, made) =
                if opcode == 0x8c { ("box", format!("box {of}")) } else { ("newarr", format!("new {of}[]")) };
            let target = managed.name(&made);
            (name, Some(of), Act::Call { target: Some(target), pops: 1, pushes: 1, wide: false })
        }
        0x8e => found("ldlen", plain(Work::Move, 1, 1)),
        0x8f => ("ldelema", Some(type_name(names, code.u32()?)), plain(Work::Move, 2, 1)),
        0x90..=0x9a => {
            let &(name, size) = ELEMENTS.get(usize::from(opcode - 0x90))?;
            found(name, Act::Element { write: false, size, wide: false })
        }
        0x9b..=0xa2 => {
            let &(name, size) = ELEMENTS.get(usize::from(opcode - 0x90))?;
            found(name, Act::Element { write: true, size, wide: false })
        }
        0xa3 => ("ldelem", Some(type_name(names, code.u32()?)), Act::Element { write: false, size: 8, wide: false }),
        0xa4 => ("stelem", Some(type_name(names, code.u32()?)), Act::Element { write: true, size: 8, wide: false }),
        0xc2 => ("refanyval", Some(type_name(names, code.u32()?)), plain(Work::Move, 1, 1)),
        0xc6 => ("mkrefany", Some(type_name(names, code.u32()?)), plain(Work::Move, 1, 1)),
        0xd0 => {
            let token = code.u32()?;
            let table = (token >> 24) as usize;
            let shown = matches!(table, TYPE_DEF | TYPE_REF | TYPE_SPEC).then(|| type_name(names, token));
            ("ldtoken", shown, plain(Work::Move, 0, 1))
        }
        0xdc => found("endfinally", Act::Return { pops: 0 }),
        0xdd => {
            let offset = i64::from(code.i32()?);
            found("leave", Act::Leave(at(offset, code.at)))
        }
        0xde => {
            let offset = i64::from(code.u8()?.cast_signed());
            found("leave.s", Act::Leave(at(offset, code.at)))
        }
        0xfe00 => found("arglist", plain(Work::Move, 0, 1)),
        0xfe01..=0xfe05 => {
            let name = ["ceq", "cgt", "cgt.un", "clt", "clt.un"].get(usize::from(opcode - 0xfe01))?;
            found(name, plain(Work::Compare, 2, 1))
        }
        0xfe06 | 0xfe07 => {
            let called = method(code.u32()?)?;
            let address = managed.name(&called.name);
            let (name, pops) = if opcode == 0xfe06 { ("ldftn", 0) } else { ("ldvirtftn", 1) };
            (name, Some(called.name), Act::MethodRef { address, pops })
        }
        0xfe0f => found("localloc", plain(Work::Move, 1, 1)),
        0xfe11 => found("endfilter", Act::Return { pops: 1 }),
        0xfe12 => {
            code.u8()?;
            found("unaligned.", Act::Nothing)
        }
        0xfe13 => found("volatile.", Act::Nothing),
        0xfe14 => found("tail.", Act::Nothing),
        0xfe15 => ("initobj", Some(type_name(names, code.u32()?)), plain(Work::Move, 1, 0)),
        0xfe16 => ("constrained.", Some(type_name(names, code.u32()?)), Act::Nothing),
        0xfe17 => found("cpblk", plain(Work::Block, 3, 0)),
        0xfe18 => found("initblk", plain(Work::Block, 3, 0)),
        0xfe19 => {
            code.u8()?;
            found("no.", Act::Nothing)
        }
        0xfe1c => ("sizeof", Some(type_name(names, code.u32()?)), plain(Work::Move, 0, 1)),
        0xfe1d => found("refanytype", plain(Work::Move, 1, 1)),
        0xfe1e => found("readonly.", Act::Nothing),
        _ => return None,
    })
}
