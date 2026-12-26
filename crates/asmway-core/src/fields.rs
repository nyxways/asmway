//! What the memory operands of a function are, in the names of the source: `store.items.len`.
//!
//! The debug information says which variable a register or a stack slot has. From there a pointer is followed through
//! copies, sums and loads. Where the paths to an instruction do not agree on what a register points to, nothing is said.

use std::collections::BTreeMap;

use crate::index::target;
use crate::model::{Arch, Cfg, Class, Flow, Function, Image, Insn, Mem, Reg, Sum};
use crate::types::{At, Inside, Local, Pointee, TypeId, Types};
use crate::values::Holder;
use crate::{isa, stack};

/// A longer path is named after its last type.
const MAX_PATH: usize = 80;
const REGS: usize = 64;

/// The names by the address of the instruction.
pub type Fields = BTreeMap<u64, String>;

/// What is known of the value of a register.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    To(Pointer),
    /// In the stack frame, less the stack pointer at the entry.
    Stack(i64),
    /// This far from what the register held that the debug information counts places from.
    Near(Reg, i64),
    Fixed(u64),
    /// No address, but a number that is `rest` more than a multiple of `step`, or `rest` itself where that is 0.
    Number {
        step: u64,
        rest: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Pointer {
    of: TypeId,
    /// From where a value of the type starts.
    offset: i64,
    /// What the pointer is called. `None`: it is one of several, and the type names it.
    name: Option<String>,
    /// The name is the one of what is there, and not of a pointer to it.
    is_object: bool,
    /// There are more values of the type after this one.
    array: bool,
    /// It is one of the array, and not known which.
    any: bool,
}

type State = Vec<Option<Place>>;

/// What the memory operand of each instruction is, as far as it is known.
#[must_use]
pub fn of(image: &Image, function: &Function, cfg: &Cfg, types: &Types) -> Fields {
    if types.list.is_empty() {
        return Fields::new();
    }
    let locals: Vec<Local<'_>> = types.locals.at(function.address).collect();
    let held = held(cfg, &locals);
    let walk = Walk { image, function, cfg, types, locals, held, frames: stack::frames(cfg) };
    let mut states: Vec<Option<State>> = vec![None; cfg.blocks.len()];
    if let Some(first) = states.first_mut() {
        *first = Some(vec![None; REGS]);
    }
    let mut work = vec![0];
    // Ends: what is known of a register only gets less.
    while let Some(block) = work.pop() {
        let (Some(Some(state)), Some(b)) = (states.get(block), cfg.blocks.get(block)) else { continue };
        let mut state = state.clone();
        for at in b.first..b.end {
            walk.step(at, &mut state);
        }
        for &next in &b.next {
            let Some(known) = states.get_mut(next) else { continue };
            let changed = match known {
                Some(known) => walk.meet(known, &state),
                None => {
                    *known = Some(state.clone());
                    true
                }
            };
            if changed {
                work.push(next);
            }
        }
    }
    let mut fields = Fields::new();
    for (state, block) in states.into_iter().zip(&cfg.blocks) {
        let Some(mut state) = state else { continue };
        for at in block.first..block.end {
            let name = walk.step(at, &mut state);
            if let (Some(name), Some(insn)) = (name, cfg.insns.get(at)) {
                fields.insert(insn.address, name);
            }
        }
    }
    fields
}

/// For each instruction, the variables that have a place before it: their number and the number of the place.
fn held(cfg: &Cfg, locals: &[Local<'_>]) -> Vec<Vec<(usize, usize)>> {
    let mut held = vec![Vec::new(); cfg.insns.len()];
    for (number, local) in locals.iter().enumerate() {
        for (span_number, span) in local.spans.iter().enumerate() {
            let first = cfg.insns.partition_point(|insn| insn.address < span.from);
            let end = cfg.insns.partition_point(|insn| insn.address < span.to);
            for slot in held.get_mut(first..end).unwrap_or_default() {
                slot.push((number, span_number));
            }
        }
    }
    held
}

struct Walk<'a> {
    image: &'a Image,
    function: &'a Function,
    cfg: &'a Cfg,
    types: &'a Types,
    locals: Vec<Local<'a>>,
    held: Vec<Vec<(usize, usize)>>,
    frames: Vec<[Option<i64>; 2]>,
}

/// A name and what is there.
struct Named {
    name: String,
    /// `None`: no single value.
    pointee: Option<Pointee>,
}

impl Walk<'_> {
    fn width(&self) -> u64 {
        if self.image.arch == Arch::Wasm { 4 } else { 8 }
    }

    /// The variables that have a place before the instruction.
    fn places(&self, at: usize) -> impl Iterator<Item = (&Local<'_>, At, Option<u64>)> {
        self.held.get(at).into_iter().flatten().filter_map(|&(local, span)| {
            let local = self.locals.get(local)?;
            let span = local.spans.get(span)?;
            Some((local, span.at, span.part))
        })
    }

    /// The stack address in the register, where it is the stack or the frame pointer.
    fn frame(&self, at: usize, reg: Reg) -> Option<i64> {
        let [sp, bp] = *self.frames.get(at)?;
        match reg {
            Reg::SP => sp,
            Reg::BP => bp,
            _ => None,
        }
    }

    /// The name of the memory that the instruction uses or makes the address of. Then `state` is the one after it.
    fn step(&self, at: usize, state: &mut State) -> Option<String> {
        let insn = self.cfg.insns.get(at)?;
        for (local, place, part) in self.places(at) {
            self.learn(at, local, place, part, state);
        }
        let facts = &insn.facts;
        let mut named = facts.mem.and_then(|mem| self.memory(at, insn, mem, state));
        let made = facts.sets.map(|sum| (sum.to, self.sum(at, insn, sum, state)));
        // The address of a field. One of the whole says nothing.
        if facts.mem.is_none()
            && let Some((_, Some(Place::To(pointer)))) = &made
            && pointer.offset != 0
        {
            named = self.start(pointer).map(|name| Named { name, pointee: None });
        }
        let loaded = named.as_ref().filter(|_| self.is_load(insn)).and_then(|named| {
            let pointee = named.pointee?;
            let name = Some(named.name.clone()).filter(|name| name.len() <= MAX_PATH);
            let pointer =
                Pointer { of: pointee.of, offset: 0, name, is_object: false, array: pointee.array, any: false };
            Some(Place::To(pointer))
        });
        let mut writes = facts.writes;
        // The facts have what both conventions let a call overwrite.
        if matches!(insn.flow, Flow::Call(_)) && self.image.arch == Arch::X86_64 && !self.image.windows {
            [Reg(6), Reg(7)].into_iter().for_each(|reg| writes.add(reg));
        }
        for (reg, slot) in (0..).map(Reg).zip(state.iter_mut()) {
            let base = if let Some(Place::Near(base, _)) = slot { *base } else { reg };
            if writes.has(base) && base != reg {
                *slot = None;
            }
            if writes.has(reg) {
                slot.clone_from(&loaded);
            }
        }
        // From the values before the instruction, so one that counts from the register itself is lost too.
        let made = made.map(|(to, place)| match place {
            Some(Place::Near(base, _)) if writes.has(base) => (to, None),
            place => (to, place),
        });
        if let Some((to, place)) = made
            && let Some(slot) = state.get_mut(usize::from(to.0))
        {
            *slot = place;
        }
        named.map(|named| named.name)
    }

    /// Whether the instruction puts a whole pointer from memory into one register and does nothing else to it.
    fn is_load(&self, insn: &Insn) -> bool {
        let facts = &insn.facts;
        let whole = facts.mem.is_some_and(|mem| mem.read && !mem.write && u64::from(mem.size) == self.width());
        if !whole || facts.class != Class::Move || insn.flow != Flow::Next || facts.writes.0.count_ones() != 1 {
            return false;
        }
        // A conditional move is of the same class.
        let text = isa::text(self.image, self.function, insn, &BTreeMap::new());
        let word = isa::mnemonic(self.image.arch, &text);
        word == "mov" || word.starts_with("ldr") || word.starts_with("ldur") || word.ends_with(".load")
    }

    /// What the debug information says of a register before the instruction.
    fn learn(&self, at: usize, local: &Local, place: At, part: Option<u64>, state: &mut State) {
        let Some(of) = local.of else { return };
        let (reg, known) = match place {
            At::Register(Holder::General(reg)) => {
                let inside = match (part, self.types.size(Some(of))) {
                    (None, Some(size)) => self.types.inside(of, 0, size),
                    (Some(part), _) => self.types.inside(of, part, self.width()),
                    (None, None) => None,
                };
                let Some(inside) = inside else { return };
                let Some(pointee) = self.types.pointee(&inside) else { return };
                let name = Some(local.name.to_owned() + &inside.path);
                // One of the variables that the pointer is can say more of what comes after it.
                let before = state.get(usize::from(reg.0)).and_then(Option::as_ref);
                let array = matches!(before, Some(Place::To(known)) if known.of == pointee.of && known.array);
                let array = array || pointee.array;
                (reg, Place::To(Pointer { of: pointee.of, offset: 0, name, is_object: false, array, any: false }))
            }
            At::Memory(reg, _) if reg != Reg::SP && self.frame(at, reg).is_none() => (reg, Place::Near(reg, 0)),
            _ => return,
        };
        // WHY: rustc says that a register has the pointer of an iterator when it has only the distance to it.
        if let Some(slot) = state.get_mut(usize::from(reg.0)).filter(|slot| !matches!(slot, Some(Place::Number { .. })))
        {
            *slot = Some(known);
        }
    }

    fn held_by(&self, at: usize, reg: Reg, state: &State) -> Option<Place> {
        if let Some(offset) = self.frame(at, reg) {
            return Some(Place::Stack(offset));
        }
        state.get(usize::from(reg.0)).cloned().flatten()
    }

    fn memory(&self, at: usize, insn: &Insn, mem: Mem, state: &State) -> Option<Named> {
        let size = u64::from(mem.size);
        let direct = |base: Reg| {
            // Works too where the stack pointer was aligned and is not known any more.
            self.variable(at, |place| match place {
                // A module counts from the local that has the stack pointer, which the model calls that too.
                At::Memory(reg, offset) if reg == base || (base == Reg::SP && self.image.arch == Arch::Wasm) => {
                    mem.disp.checked_sub(offset)
                }
                _ => None,
            })
        };
        let place = if mem.base.is_none() {
            let start = target(self.image, self.function, insn).map(Place::Fixed);
            match mem.index {
                Some(index) => self.with_index(at, start, self.held_by(at, index, state), mem.scale.into()),
                None => start,
            }
        } else {
            let place = mem.base.and_then(|base| {
                direct(base).or_else(|| self.held_by(at, base, state).and_then(|place| shifted(place, mem.disp)))
            });
            match mem.index {
                Some(index) => {
                    let index = self.held_by(at, index, state);
                    let other = index.clone().filter(|_| mem.scale == 1).and_then(|index| shifted(index, mem.disp));
                    let base = mem.base.and_then(|base| self.held_by(at, base, state));
                    // Either of the two can be the pointer.
                    self.with_index(at, place, index, mem.scale.into()).or_else(|| self.with_index(at, other, base, 1))
                }
                None => place.or_else(|| target(self.image, self.function, insn).map(Place::Fixed)),
            }
        };
        self.named(&self.pointer(at, place?)?, size)
    }

    fn sum(&self, at: usize, insn: &Insn, sum: Sum, state: &State) -> Option<Place> {
        let fixed = || target(self.image, self.function, insn).map(Place::Fixed);
        let held = |reg: Reg| self.held_by(at, reg, state);
        let start = Some(Place::Number { step: 0, rest: sum.disp });
        match (sum.base, sum.index) {
            (None, None) => fixed().or(start),
            (Some(base), None) => held(base).and_then(|place| shifted(place, sum.disp)).or_else(fixed),
            (None, Some(index)) => self.with_index(at, start, held(index), sum.scale),
            (Some(base), Some(index)) => {
                let place = held(base).and_then(|place| shifted(place, sum.disp));
                let other = held(index).filter(|_| sum.scale == 1).and_then(|index| shifted(index, sum.disp));
                self.with_index(at, place, held(index), sum.scale).or_else(|| self.with_index(at, other, held(base), 1))
            }
        }
    }

    /// The place with so many times an index added.
    fn with_index(&self, at: usize, place: Option<Place>, index: Option<Place>, scale: i64) -> Option<Place> {
        let (step, rest) = match index {
            Some(Place::Number { step, rest }) => (step, rest),
            Some(_) => return None,
            None => (1, 0),
        };
        let place = shifted(place?, rest.checked_mul(scale)?)?;
        let step = step.checked_mul(scale.unsigned_abs())?;
        match place {
            _ if step == 0 => Some(place),
            Place::Number { step: known, rest } => number(gcd(known, step), rest),
            _ => self.indexed(at, place, step),
        }
    }

    /// The one variable that is in memory at a place, which `offset` gives the distance to.
    fn variable(&self, at: usize, offset: impl Fn(At) -> Option<i64>) -> Option<Place> {
        let mut found = self.places(at).filter_map(|(local, place, part)| {
            let of = local.of.filter(|_| part.is_none())?;
            let offset = offset(place)?;
            let inside =
                u64::try_from(offset).is_ok_and(|offset| self.types.size(Some(of)).is_some_and(|size| offset < size));
            inside.then_some((local, of, offset))
        });
        let (local, of, offset) = found.next()?;
        // Two at one place: one of them is not there yet or not any more.
        if found.any(|(other, ..)| other.name != local.name) {
            return None;
        }
        let name = Some(local.name.to_owned());
        Some(Place::To(Pointer { of, offset, name, is_object: true, array: false, any: false }))
    }

    /// The place as one in something with a type.
    fn pointer(&self, at: usize, place: Place) -> Option<Pointer> {
        let place = match place {
            Place::To(pointer) => return Some(pointer),
            Place::Number { .. } => return None,
            Place::Near(base, address) => self.variable(at, |place| match place {
                At::Memory(reg, offset) if reg == base => address.checked_sub(offset),
                _ => None,
            }),
            Place::Stack(address) => {
                // DWARF counts from the stack pointer before the call, which has put the return address there.
                let entry = if self.image.arch == Arch::X86_64 { 8 } else { 0 };
                self.variable(at, |place| {
                    let start = match place {
                        At::Memory(reg, offset) => self.frame(at, reg)?.checked_add(offset)?,
                        At::Frame(offset) => offset.checked_add(entry)?,
                        _ => return None,
                    };
                    address.checked_sub(start)
                })
            }
            Place::Fixed(address) => {
                let (&start, global) = self.types.globals.range(..=address).next_back()?;
                let of = global.of?;
                let inside = address - start < self.types.size(Some(of))?;
                let name = Some(self.image.label(start)?);
                let offset = i64::try_from(address - start).ok()?;
                inside.then_some(Place::To(Pointer { of, offset, name, is_object: true, array: false, any: false }))
            }
        };
        match place {
            Some(Place::To(pointer)) => Some(pointer),
            _ => None,
        }
    }

    /// The place after an index of so many bytes a step is added.
    fn indexed(&self, at: usize, place: Place, scale: u64) -> Option<Place> {
        let mut pointer = self.pointer(at, place)?;
        let size = self.types.size(Some(pointer.of)).filter(|&size| size > 0)?;
        if !pointer.is_object && scale > 0 && scale.is_multiple_of(size) {
            pointer.offset = pointer.offset.rem_euclid(i64::try_from(size).ok()?);
            pointer.array = true;
            pointer.any = true;
            return Some(Place::To(pointer));
        }
        let (name, offset) = self.element(&pointer)?;
        let (path, of, offset) = self.types.array_at(pointer.of, offset, scale)?;
        let offset = i64::try_from(offset).ok()?;
        let name = Some(name + &path);
        Some(Place::To(Pointer { of, offset, name, is_object: false, array: true, any: true }))
    }

    /// The value of the type that the pointer is in, by name, and the offset in it.
    fn element(&self, pointer: &Pointer) -> Option<(String, u64)> {
        let size = self.types.size(Some(pointer.of)).and_then(|size| i64::try_from(size).ok()).filter(|&s| s > 0)?;
        let (number, offset) = (pointer.offset.div_euclid(size), pointer.offset.rem_euclid(size));
        let offset = u64::try_from(offset).ok()?;
        let Some(name) = &pointer.name else {
            let known = self.types.has_fields(pointer.of) && (number == 0 || pointer.any);
            return known.then(|| (self.types.name(Some(pointer.of)), offset));
        };
        let name = if name.starts_with('*') { format!("({name})") } else { name.clone() };
        if pointer.any {
            return Some((name + "[]", offset));
        }
        if number == 0 {
            return Some((name, offset));
        }
        // Behind a structure can be anything, such as the data that a header is of.
        let more = pointer.array || !self.types.has_fields(pointer.of);
        (number > 0 && more && !pointer.is_object).then(|| (format!("{name}[{number}]"), offset))
    }

    fn named(&self, pointer: &Pointer, size: u64) -> Option<Named> {
        let (name, offset) = self.element(pointer)?;
        let one = self.types.size(Some(pointer.of))?;
        // Several values at once.
        if offset == 0 && size > one && size.is_multiple_of(one) && !pointer.is_object {
            // Bytes that are read as something wider are no array of bytes.
            if one == 1 || self.types.has_fields(pointer.of) && !pointer.array {
                return None;
            }
            let name = match (name.strip_suffix("[]"), name.strip_suffix(']')) {
                (Some(_), _) => name,
                (None, Some(start)) => {
                    let (start, number) = start.rsplit_once('[')?;
                    let number: u64 = number.parse().ok()?;
                    format!("{start}[{number}..{}]", number.checked_add(size / one)?)
                }
                (None, None) => format!("{name}[0..{}]", size / one),
            };
            return Some(Named { name, pointee: None });
        }
        let inside: Inside = self.types.inside(pointer.of, offset, size)?;
        let pointee = self.types.pointee(&inside);
        let whole = inside.path.is_empty() && !pointer.is_object && !name.ends_with(']') && pointer.name.is_some();
        let name = if whole { format!("*{name}") } else { name + &inside.path };
        Some(Named { name, pointee })
    }

    /// The field that the pointer is at the start of.
    fn start(&self, pointer: &Pointer) -> Option<String> {
        let (name, offset) = self.element(pointer)?;
        if offset == 0 {
            return None;
        }
        Some(name + &self.types.field_from(pointer.of, offset)?)
    }

    /// Leaves in `known` what is true on both ways. Whether that is less than before.
    fn meet(&self, known: &mut State, other: &State) -> bool {
        let mut changed = false;
        for (known, other) in known.iter_mut().zip(other) {
            if known.is_none() || known == other {
                continue;
            }
            let both = match (known.as_ref(), other) {
                (Some(Place::To(one)), Some(Place::To(other))) => self.both(one, other).map(Place::To),
                (Some(&Place::Number { step, rest }), &Some(Place::Number { step: other, rest: end })) => {
                    number(gcd(gcd(step, other), rest.abs_diff(end)), rest)
                }
                _ => None,
            };
            if *known != both {
                *known = both;
                changed = true;
            }
        }
        changed
    }

    fn both(&self, one: &Pointer, other: &Pointer) -> Option<Pointer> {
        if one.of != other.of || one.is_object != other.is_object {
            return None;
        }
        let mut both = one.clone();
        both.any |= other.any;
        both.array |= other.array;
        if one.name != other.name {
            both.name = None;
        }
        if one.offset != other.offset || both.any {
            let size = self.types.size(Some(one.of)).and_then(|size| i64::try_from(size).ok()).filter(|&s| s > 0)?;
            both.offset = one.offset.rem_euclid(size);
            if both.is_object || both.offset != other.offset.rem_euclid(size) {
                return None;
            }
            both.array = true;
            both.any = true;
        }
        Some(both)
    }
}

/// The place so many bytes further.
fn shifted(place: Place, by: i64) -> Option<Place> {
    Some(match place {
        Place::To(pointer) => Place::To(Pointer { offset: pointer.offset.checked_add(by)?, ..pointer }),
        Place::Stack(at) => Place::Stack(at.checked_add(by)?),
        Place::Fixed(at) => Place::Fixed(at.checked_add_signed(by)?),
        Place::Near(base, at) => Place::Near(base, at.checked_add(by)?),
        Place::Number { step, rest } => return number(step, rest.checked_add(by)?),
    })
}

/// `None`: any number is one more than a multiple of 1.
fn number(step: u64, rest: i64) -> Option<Place> {
    match i64::try_from(step).ok()? {
        0 => Some(Place::Number { step, rest }),
        1 => None,
        by => Some(Place::Number { step, rest: rest.rem_euclid(by) }),
    }
}

fn gcd(mut one: u64, mut other: u64) -> u64 {
    while other != 0 {
        (one, other) = (other, one % other);
    }
    one
}

/// The text of an instruction with the name of its memory operand in the brackets: `mov eax, [rcx+8=store.len]`.
pub(crate) fn beside(mut text: String, name: &str) -> String {
    let same = |open: usize, close: usize| text.get(open + 1..close).is_some_and(|inside| inside.ends_with(name));
    if let (Some(open), Some(close)) = (text.find('['), text.rfind(']'))
        && open < close
        && !same(open, close)
    {
        text.insert_str(close, &format!("={name}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use iced_x86::IcedError;
    use iced_x86::code_asm::{
        CodeAssembler, byte_ptr, dword_ptr, eax, ecx, edi, edx, qword_ptr, r8, r8d, rax, rdi, rdx, rsi, rsp, xmm0,
        xmmword_ptr,
    };

    use super::*;
    use crate::diff::body;
    use crate::model::{Segment, Variable};
    use crate::types::{Field, Global, Span, Type, TypeKind};

    const CODE: u64 = 0x1000;
    const DATA: u64 = 0x8000;

    const INT: TypeId = 0;
    const NODE: TypeId = 1;
    const TO_NODE: TypeId = 2;
    const OTHER: TypeId = 3;
    const TO_OTHER: TypeId = 4;
    const EITHER: TypeId = 6;
    const VEC: TypeId = 8;

    fn types() -> Types {
        let kind = |name: &str, size, kind| Type { name: name.into(), size: Some(size), kind };
        let field = |name: &str, offset, of| Field::new(name.to_owned(), offset, Some(of));
        let fields = |word, fields| TypeKind::Fields { word, fields };
        let node = vec![
            field("next", 0, TO_NODE),
            field("id", 8, INT),
            field("either", 12, EITHER),
            field("grid", 16, 5),
            field("bytes", 40, 7),
        ];
        let other = vec![field("a", 0, INT), field("b", 4, INT)];
        let raw = vec![field("cap", 0, 11), field("ptr", 8, 10)];
        Types {
            list: vec![
                kind("int", 4, TypeKind::Plain),
                kind("node", 48, fields("struct", node)),
                kind("", 8, TypeKind::Pointer(Some(NODE))),
                kind("other", 8, fields("struct", other)),
                kind("", 8, TypeKind::Pointer(Some(OTHER))),
                kind("", 24, TypeKind::Array { of: Some(INT), counts: vec![Some(2), Some(3)] }),
                kind("either", 4, fields("union", vec![field("x", 0, INT), field("y", 0, INT)])),
                kind("", 8, TypeKind::Array { of: Some(9), counts: vec![Some(8)] }),
                kind("alloc::vec::Vec<other,A>", 24, fields("struct", vec![field("buf", 0, 12), field("len", 16, 11)])),
                kind("u8", 1, TypeKind::Plain),
                kind("", 8, TypeKind::Pointer(Some(9))),
                kind("usize", 8, TypeKind::Plain),
                kind("alloc::raw_vec::RawVec<other,A>", 16, fields("struct", vec![field("inner", 0, 13)])),
                kind("alloc::raw_vec::RawVecInner<A>", 16, fields("struct", raw)),
            ],
            globals: [(DATA, Global { of: Some(NODE), source: None })].into(),
            ..Types::default()
        }
    }

    type Parameter = (&'static str, TypeId, Vec<Span>);

    fn local(name: &'static str, of: TypeId, at: At) -> Parameter {
        (name, of, vec![Span { from: CODE, to: CODE + 0x1000, at, part: None }])
    }

    /// A parameter that is only known where the function starts.
    fn first(name: &'static str, of: TypeId, reg: u8) -> Parameter {
        let mut local = local(name, of, At::Register(Holder::General(Reg(reg))));
        local.2[0].to = CODE + 1;
        local
    }

    /// The names in the order of the code.
    fn names(locals: Vec<Parameter>, code: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Vec<String> {
        let mut assembler = CodeAssembler::new(64).unwrap();
        code(&mut assembler).unwrap();
        let bytes = assembler.assemble(CODE).unwrap();
        let function = Function { address: CODE, size: bytes.len() as u64, name: None };
        let image = Image {
            segments: vec![
                Segment { address: CODE, bytes, executable: true, writable: false },
                Segment { address: DATA, bytes: vec![0; 0x100], executable: false, writable: true },
            ],
            functions: vec![function.clone()],
            variables: vec![Variable { address: DATA, size: Some(48), name: "head".to_owned() }],
            ..Image::default()
        };
        let mut types = types();
        for (name, of, spans) in &locals {
            types.locals.push(CODE, Local { name, of: Some(*of), parameter: true, spans });
        }
        of(&image, &function, &body(&image, &function).cfg, &types).into_values().collect()
    }

    #[test]
    fn a_pointer_goes_through_copies_and_loads() {
        let found = names(vec![first("n", TO_NODE, 7)], |a| {
            a.mov(rax, rdi)?;
            a.mov(ecx, dword_ptr(rax + 8))?;
            a.mov(rax, qword_ptr(rax))?;
            a.mov(ecx, dword_ptr(rax + 8))?;
            a.lea(rdx, qword_ptr(rax + 16))?;
            a.mov(ecx, dword_ptr(rdx + 16))?;
            // It is a number now.
            a.mov(eax, dword_ptr(rax + 8))?;
            a.mov(ecx, dword_ptr(rax + 8))?;
            a.ret()
        });
        assert_eq!(found, ["n.id", "n.next", "n.next.id", "n.next.grid", "n.next.grid[1][1]", "n.next.id"]);
    }

    #[test]
    fn what_differs_between_two_ways_is_not_named() {
        let either = |second: Parameter| {
            names(vec![first("n", TO_NODE, 7), second], |a| {
                let mut end = a.create_label();
                a.test(r8d, r8d)?;
                a.mov(rax, rdi)?;
                a.je(end)?;
                a.mov(rax, rsi)?;
                a.set_label(&mut end)?;
                a.mov(ecx, dword_ptr(rax + 8))?;
                a.ret()
            })
        };
        // Two of one type are named by it.
        assert_eq!(either(first("m", TO_NODE, 6)), ["node.id"]);
        assert_eq!(either(first("m", TO_OTHER, 6)), [""; 0]);
    }

    #[test]
    fn a_loop_over_a_list_and_a_call() {
        let found = names(vec![first("n", TO_NODE, 7)], |a| {
            let mut top = a.create_label();
            a.xor(ecx, ecx)?;
            a.set_label(&mut top)?;
            a.add(ecx, dword_ptr(rdi + 8))?;
            a.mov(rdi, qword_ptr(rdi))?;
            a.test(rdi, rdi)?;
            a.jne(top)?;
            a.mov(rsi, qword_ptr(DATA))?;
            a.call(CODE)?;
            // The call can write it.
            a.mov(ecx, dword_ptr(rsi + 8))?;
            a.ret()
        });
        assert_eq!(found, ["node.id", "node.next", "head.next"]);
    }

    #[test]
    fn parts_that_can_be_several_things() {
        let found = names(vec![first("n", TO_NODE, 7)], |a| {
            a.mov(eax, dword_ptr(rdi + 12))?;
            a.movzx(ecx, byte_ptr(rdi + 13))?;
            a.movups(xmm0, xmmword_ptr(rdi + 24))?;
            a.mov(rax, qword_ptr(rdi + 8))?;
            // Behind the end.
            a.mov(eax, dword_ptr(rdi + 48))?;
            a.ret()
        });
        assert_eq!(found, ["n.either", "n.either+0x1", "n.grid+0x8", "n.{id, either}"]);
    }

    #[test]
    fn indexes_into_arrays() {
        let found = names(vec![first("n", TO_NODE, 7), first("v", VEC, 6)], |a| {
            a.mov(eax, dword_ptr(rdi + rdx * 4 + 16))?;
            // No multiple of an element.
            a.mov(eax, dword_ptr(rdi + rdx * 2 + 16))?;
            // From the array of numbers it could reach the bytes after it.
            a.mov(eax, dword_ptr(rdi + rdx * 4 + 20))?;
            a.ret()
        });
        assert_eq!(found, ["n.grid[]"]);
    }

    #[test]
    fn the_elements_of_a_vec() {
        let vec = local("v", VEC, At::Memory(Reg(6), 0));
        let found = names(vec![vec], |a| {
            a.mov(rax, qword_ptr(rsi))?;
            a.mov(rax, qword_ptr(rsi + 8))?;
            a.mov(ecx, dword_ptr(rax + 12))?;
            a.shl(rdx, 3)?;
            a.mov(ecx, dword_ptr(rax + rdx + 4))?;
            a.mov(ecx, dword_ptr(rax + r8 + 4))?;
            a.cmp(qword_ptr(rsi + 16), 0)?;
            a.ret()
        });
        assert_eq!(found, ["v.buf.cap", "v.buf.ptr", "v.buf.ptr[1].b", "v.buf.ptr[].b", "v.len"]);
    }

    #[test]
    fn a_step_through_an_array_and_a_wrong_place() {
        // The debug information says that rdx is the pointer, and it is the distance.
        let wrong = local("o", TO_OTHER, At::Register(Holder::General(Reg(2))));
        let found = names(vec![first("n", TO_NODE, 7), wrong], |a| {
            let mut top = a.create_label();
            a.lea(rdi, qword_ptr(rdi + 16))?;
            a.xor(edx, edx)?;
            a.set_label(&mut top)?;
            a.add(ecx, dword_ptr(rdi + rdx))?;
            a.add(rdx, 4)?;
            a.cmp(rdx, 24)?;
            a.jne(top)?;
            a.ret()
        });
        assert_eq!(found, ["n.grid", "n.grid[]"]);
    }

    #[test]
    fn variables_on_the_stack_and_in_data() {
        // DWARF counts from before the call: at rsp + 8 after `sub rsp, 0x38`.
        let on_stack = local("here", NODE, At::Frame(-0x38));
        let found = names(vec![on_stack], |a| {
            a.sub(rsp, 0x38)?;
            a.mov(dword_ptr(rsp + 16), edi)?;
            a.lea(rax, qword_ptr(rsp + 8))?;
            a.mov(dword_ptr(rax + 16), edi)?;
            a.mov(eax, dword_ptr(DATA + 8))?;
            a.mov(eax, dword_ptr(rsp))?;
            a.add(rsp, 0x38)?;
            a.ret()
        });
        assert_eq!(found, ["here.id", "here.grid[0][0]", "head.id"]);
    }

    #[test]
    fn the_name_stands_in_the_operand() {
        let text = |line: &str, name| beside(line.to_owned(), name);
        assert_eq!(text("mov eax, [rcx+8]", "n.id"), "mov eax, [rcx+8=n.id]");
        assert_eq!(text("ldr w1, [x0, #8]", "n.id"), "ldr w1, [x0, #8=n.id]");
        assert_eq!(text("inc dword ptr [head]", "head"), "inc dword ptr [head]");
        assert_eq!(text("add rcx, 8", "n.id"), "add rcx, 8");
    }
}
