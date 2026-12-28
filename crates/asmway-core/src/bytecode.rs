//! JVM bytecode and .NET CIL: stack machines that a loader has already split into operations.
//!
//! One walker serves both. Locals and the places of the operand stack are the registers of the model, numbered as those
//! of WebAssembly are.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{Bytecode, Class, Facts, Flow, Function, Image, Insn, Mem, Reg, RegSet, Sum};

/// Stack places below this depth have a register.
const PLACES: usize = 16;
/// A deeper stack is taken for damage.
const MAX_HEIGHT: usize = 0xffff;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    /// Sorted by address.
    pub ops: Vec<Op>,
    /// Where the runtime enters a catch or finally block, with the values it finds on the stack.
    pub handlers: Vec<(u64, u16)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub address: u64,
    pub len: u32,
    pub name: &'static str,
    /// What is written after the name. Jump targets are not in it.
    pub operand: Option<Box<str>>,
    pub act: Act,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Equal,
    NotEqual,
    Less,
    GreaterOrEqual,
    Greater,
    LessOrEqual,
    /// Of one value: it is not zero or null.
    True,
    False,
}

/// What an operation does, as far as the model needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Nothing,
    /// Takes `pops` values and leaves `pushes`. `wide`: the result takes two slots of the JVM.
    Plain {
        class: Class,
        pops: u16,
        pushes: u16,
        wide: bool,
    },
    Constant {
        value: Option<i64>,
        wide: bool,
    },
    Load {
        local: u32,
        wide: bool,
    },
    Store {
        local: u32,
    },
    Increment {
        local: u32,
        by: i64,
    },
    /// An element of an array.
    Element {
        write: bool,
        size: u16,
        wide: bool,
    },
    /// The field at this address. `object`: the field of a value on the stack.
    Field {
        address: u64,
        object: bool,
        write: bool,
        wide: bool,
    },
    /// Takes the address of a method, as a lambda or a delegate does.
    MethodRef {
        address: u64,
        pops: u16,
    },
    /// Also an allocation, which is a call to `new T`.
    Call {
        target: Option<u64>,
        pops: u16,
        pushes: u16,
        wide: bool,
    },
    Jump(u64),
    /// A jump out of a protected block of CIL, which empties the stack.
    Leave(u64),
    Branch {
        to: u64,
        relation: Relation,
        pops: u16,
    },
    Switch(Vec<u64>),
    Return {
        pops: u16,
    },
    Throw,
    /// Copies the top `slots` of the stack and puts the copy `below` further slots down.
    Duplicate {
        slots: u8,
        below: u8,
    },
    Pop {
        slots: u8,
    },
    Swap,
}

#[derive(Debug, Clone)]
struct Value {
    wide: bool,
    /// How a condition names it. Empty: not known.
    text: String,
}

impl Value {
    fn unknown(wide: bool) -> Self {
        Self { wide, text: String::new() }
    }
}

fn method<'a>(bytecode: Option<&'a Bytecode>, function: &Function) -> Option<&'a Method> {
    bytecode?.methods.get(&function.address)
}

/// The operation that starts at the address.
#[must_use]
pub fn op<'a>(image: &'a Image, function: &Function, address: u64) -> Option<&'a Op> {
    let ops = &method(image.bytecode.as_ref(), function)?.ops;
    ops.get(ops.binary_search_by_key(&address, |op| op.address).ok()?)
}

/// Every operation of the method, those of its handlers too.
#[must_use]
pub fn ops<'a>(image: &'a Image, function: &Function) -> &'a [Op] {
    method(image.bytecode.as_ref(), function).map_or(&[], |method| &method.ops)
}

fn local_register(local: u32) -> Option<Reg> {
    // 4 and 5 are the stack and frame pointer of the model.
    let number = if local < 4 { local } else { local.checked_add(2)? };
    u8::try_from(number).ok().filter(|&number| number < 48).map(Reg)
}

fn place(depth: usize) -> Option<Reg> {
    u8::try_from(depth).ok().filter(|&depth| usize::from(depth) < PLACES).map(|depth| Reg(63 - depth))
}

fn places(first: usize, end: usize) -> RegSet {
    let mut set = RegSet::default();
    (first.min(PLACES)..end.min(PLACES)).filter_map(place).for_each(|reg| set.add(reg));
    set
}

fn copy(to: Reg, from: Reg) -> Sum {
    Sum { to, base: Some(from), index: None, scale: 1, disp: 0 }
}

/// The instructions that can be reached from the entry and from the handlers, sorted by address. See `isa::decode`.
#[must_use]
pub fn decode(image: &Image, function: &Function) -> Vec<Insn> {
    walk(image, function).0
}

/// When a conditional jump is taken and when it is not. See `isa::condition`.
#[must_use]
pub fn condition(image: &Image, function: &Function, jump: &Insn) -> (String, String) {
    walk(image, function).1.remove(&jump.address).unwrap_or_else(|| ("taken".to_owned(), "not taken".to_owned()))
}

/// The text of one instruction. `labels` names addresses inside the function.
#[must_use]
pub fn text(image: &Image, function: &Function, insn: &Insn, labels: &BTreeMap<u64, String>) -> String {
    let Some(op) = op(image, function, insn.address) else { return "?".to_owned() };
    let label = |address: &u64| labels.get(address).cloned().unwrap_or_else(|| "[code]".to_owned());
    let operand = match &op.act {
        Act::Jump(to) | Act::Leave(to) | Act::Branch { to, .. } => Some(label(to)),
        Act::Switch(to) => Some(to.iter().map(label).collect::<Vec<_>>().join(", ")),
        _ => op.operand.as_deref().map(str::to_owned),
    };
    match operand {
        Some(operand) => format!("{} {operand}", op.name),
        None => op.name.to_owned(),
    }
}

type Conditions = BTreeMap<u64, (String, String)>;

fn walk(image: &Image, function: &Function) -> (Vec<Insn>, Conditions) {
    let Some(method) = method(image.bytecode.as_ref(), function) else { return Default::default() };
    let index = |address: u64| method.ops.binary_search_by_key(&address, |op| op.address).ok();
    let mut found: Vec<Option<Insn>> = vec![None; method.ops.len()];
    let mut conditions = Conditions::new();
    // The operations that wait, each with the stack that it starts with.
    let mut work: Vec<(usize, Vec<Value>)> = method
        .handlers
        .iter()
        .rev()
        .filter_map(|&(address, values)| Some((index(address)?, vec![Value::unknown(false); usize::from(values)])))
        .collect();
    if !method.ops.is_empty() {
        work.push((0, Vec::new()));
    }
    let mut seen = BTreeSet::new();
    while let Some((mut at, mut stack)) = work.pop() {
        while let Some(op) = method.ops.get(at) {
            if !seen.insert(at) {
                break;
            }
            let (flow, facts) =
                step(op, &mut stack, &mut conditions).unwrap_or_else(|| (Flow::Stop, Facts::nothing(Class::Other)));
            let targets: &[u64] = match &flow {
                Flow::Jump(to) | Flow::Branch(to) => std::slice::from_ref(to),
                Flow::Switch(to) => to,
                _ => &[],
            };
            work.extend(targets.iter().filter_map(|&to| Some((index(to)?, stack.clone()))));
            let goes_on = matches!(flow, Flow::Next | Flow::Call(_) | Flow::Branch(_));
            if let Some(slot) = found.get_mut(at) {
                let len = u8::try_from(op.len).unwrap_or(u8::MAX);
                *slot = Some(Insn { address: op.address, len, flow, facts });
            }
            if !goes_on {
                break;
            }
            at += 1;
        }
    }
    (found.into_iter().flatten().collect(), conditions)
}

fn pop(stack: &mut Vec<Value>, count: u16) -> Option<usize> {
    let low = stack.len().checked_sub(usize::from(count))?;
    stack.truncate(low);
    Some(low)
}

fn push(stack: &mut Vec<Value>, value: Value) -> Option<()> {
    (stack.len() < MAX_HEIGHT).then(|| stack.push(value))
}

/// How many values the top `slots` are.
fn values_of(stack: &[Value], slots: u8) -> Option<usize> {
    let mut left = i32::from(slots);
    let mut count = 0;
    while left > 0 {
        let value = stack.get(stack.len().checked_sub(count + 1)?)?;
        left -= if value.wide { 2 } else { 1 };
        count += 1;
    }
    Some(count)
}

/// `None`: the operation does not fit the stack.
fn step(op: &Op, stack: &mut Vec<Value>, conditions: &mut Conditions) -> Option<(Flow, Facts)> {
    let height = stack.len();
    let mut facts = Facts::nothing(Class::Move);
    facts.kind = crate::isa::kind(op.name);
    let mut flow = Flow::Next;
    let top = height.checked_sub(1);
    match op.act {
        Act::Nothing => facts.class = Class::Nothing,
        Act::Plain { class, pops, pushes, wide } => {
            facts.class = class;
            let words = binary(op.name, stack, pops).or_else(|| length(op.name, stack));
            // A conversion is of the same thing.
            let words = words.or_else(|| {
                let same = stack.last().filter(|_| class == Class::Convert && pops == 1)?;
                (!same.text.is_empty()).then(|| same.text.clone())
            });
            let low = pop(stack, pops)?;
            facts.reads = places(low, height);
            (0..pushes).try_for_each(|_| push(stack, Value::unknown(wide)))?;
            facts.writes = places(low, stack.len());
            if let (Some(words), Some(value)) = (words, stack.last_mut()) {
                value.text = words;
            }
        }
        Act::Constant { value, wide } => {
            let text = op.operand.as_deref().map_or_else(|| op.name.to_owned(), str::to_owned);
            let text = value.map_or(text, |value| value.to_string());
            push(stack, Value { wide, text })?;
            facts.writes = places(height, stack.len());
            facts.sets = place(height).zip(value).map(|(to, disp)| Sum { to, base: None, index: None, scale: 1, disp });
        }
        Act::Load { local, wide } => {
            // The loader writes the name of the variable, or its number.
            let named = op.operand.as_deref().filter(|name| !name.starts_with(|c: char| c.is_ascii_digit()));
            let text = named.map_or_else(|| format!("l{local}"), str::to_owned);
            push(stack, Value { wide, text })?;
            facts.writes = places(height, stack.len());
            if let Some(from) = local_register(local) {
                facts.reads.add(from);
                facts.sets = place(height).map(|to| copy(to, from));
            }
        }
        Act::Store { local } => {
            let low = pop(stack, 1)?;
            facts.reads = places(low, height);
            if let Some(to) = local_register(local) {
                facts.writes.add(to);
                facts.sets = place(low).map(|from| copy(to, from));
            }
        }
        Act::Increment { local, by } => {
            facts.class = Class::IntAdd;
            if let Some(reg) = local_register(local) {
                facts.reads.add(reg);
                facts.writes.add(reg);
                facts.sets = Some(Sum { to: reg, base: Some(reg), index: None, scale: 1, disp: by });
            }
        }
        Act::Element { write, size, wide } => {
            let low = pop(stack, if write { 3 } else { 2 })?;
            facts.reads = places(low, height);
            facts.mem = place(low).zip(place(low + 1)).map(|(base, index)| Mem {
                base: Some(base),
                index: Some(index),
                scale: u8::try_from(size.min(8)).unwrap_or(1),
                disp: 0,
                size,
                read: !write,
                write,
            });
            if !write {
                push(stack, Value::unknown(wide))?;
                facts.writes = places(low, stack.len());
            }
        }
        Act::Field { address, object, write, wide } => {
            let pops = u16::from(object) + u16::from(write);
            let low = pop(stack, pops)?;
            facts.reads = places(low, height);
            facts.mem = Some(Mem {
                base: if object { place(low) } else { None },
                index: None,
                scale: 1,
                // Where a field of the build is said to be is made up, and would differ from build to build.
                disp: if object { 0 } else { address.cast_signed() },
                size: 8,
                read: !write,
                write,
            });
            if !write {
                let text = op.operand.as_deref().unwrap_or_default();
                push(stack, Value { wide, text: text.rsplit('.').next().unwrap_or_default().to_owned() })?;
                facts.writes = places(low, stack.len());
            }
        }
        Act::MethodRef { pops, .. } => {
            let low = pop(stack, pops)?;
            facts.reads = places(low, height);
            push(stack, Value::unknown(false))?;
            facts.writes = places(low, stack.len());
        }
        Act::Call { target, pops, pushes, wide } => {
            facts.class = Class::Control;
            let low = pop(stack, pops)?;
            facts.reads = places(low, height);
            let name = op.operand.as_deref().unwrap_or_default();
            let name = name.split('(').next().unwrap_or_default();
            let name = name.rsplit('.').next().unwrap_or_default();
            (0..pushes).try_for_each(|_| push(stack, Value { wide, text: format!("{name}()") }))?;
            facts.writes = places(low, stack.len());
            flow = Flow::Call(target);
        }
        Act::Jump(to) => {
            facts.class = Class::Control;
            flow = Flow::Jump(to);
        }
        Act::Leave(to) => {
            facts.class = Class::Control;
            stack.clear();
            flow = Flow::Jump(to);
        }
        Act::Branch { to, relation, pops } => {
            facts.class = Class::Control;
            conditions.insert(op.address, words(op.name, stack, relation, pops));
            let low = pop(stack, pops)?;
            facts.reads = places(low, height);
            flow = Flow::Branch(to);
        }
        Act::Switch(ref to) => {
            facts.class = Class::Control;
            let low = pop(stack, 1)?;
            facts.reads = places(low, height);
            flow = Flow::Switch(to.clone());
        }
        Act::Return { pops } => {
            facts.class = Class::Control;
            // A method of CIL returns what is left on the stack.
            let low =
                pop(stack, if op.name == "ret" && pops == 0 { u16::try_from(height).ok()?.min(1) } else { pops })?;
            facts.reads = places(low, height);
            flow = Flow::Return;
        }
        Act::Throw => {
            facts.class = Class::Control;
            facts.reads = places(top.unwrap_or(height), height);
            flow = Flow::Stop;
        }
        Act::Duplicate { slots, below } => {
            let copied = values_of(stack, slots)?;
            let first = height.checked_sub(copied)?;
            let copy = stack.get(first..)?.to_vec();
            let under = values_of(stack.get(..first)?, below)?;
            let at = first.checked_sub(under)?;
            stack.splice(at..at, copy);
            facts.reads = places(at, height);
            facts.writes = places(at, stack.len());
        }
        Act::Pop { slots } => {
            facts.class = Class::Nothing;
            let count = values_of(stack, slots)?;
            stack.truncate(height.checked_sub(count)?);
        }
        Act::Swap => {
            let low = height.checked_sub(2)?;
            stack.swap(low, low + 1);
            facts.reads = places(low, height);
            facts.writes = facts.reads;
        }
    }
    Some((flow, facts))
}

/// The length of an array that has a name.
fn length(name: &str, stack: &[Value]) -> Option<String> {
    let array = stack.last().filter(|_| matches!(name, "arraylength" | "ldlen"))?;
    (!array.text.is_empty()).then(|| format!("{}.length", array.text))
}

/// The text of a comparison or a sum of the two values on top, where both are known.
fn binary(name: &str, stack: &[Value], pops: u16) -> Option<String> {
    if pops != 2 {
        return None;
    }
    let sign = match name.trim_start_matches(['i', 'l', 'f', 'd']) {
        "add" => "+",
        "sub" => "-",
        "mul" => "*",
        _ => return None,
    };
    let [first, second] = stack.last_chunk::<2>()?;
    (!first.text.is_empty() && !second.text.is_empty()).then(|| format!("{} {sign} {}", first.text, second.text))
}

/// When the branch jumps and when it does not.
fn words(name: &str, stack: &[Value], relation: Relation, pops: u16) -> (String, String) {
    let shown = |from_top: usize| {
        let value = stack.len().checked_sub(from_top).and_then(|at| stack.get(at));
        value.map(|value| value.text.as_str()).filter(|text| !text.is_empty()).unwrap_or("value").to_owned()
    };
    let signs = match relation {
        Relation::Equal => ("==", "!="),
        Relation::NotEqual => ("!=", "=="),
        Relation::Less => ("<", ">="),
        Relation::GreaterOrEqual => (">=", "<"),
        Relation::Greater => (">", "<="),
        Relation::LessOrEqual => ("<=", ">"),
        Relation::True => return (shown(1), format!("not {}", shown(1))),
        Relation::False => return (format!("not {}", shown(1)), shown(1)),
    };
    let (first, second) = if pops == 2 {
        (shown(2), shown(1))
    } else {
        (shown(1), if name.contains("null") { "null" } else { "0" }.to_owned())
    };
    (format!("{first} {} {second}", signs.0), format!("{first} {} {second}", signs.1))
}
