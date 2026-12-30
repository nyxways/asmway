//! What the memory operands of a function are, in the names of the source: `store.items.len`.
//!
//! The debug information says which variable a register or a stack slot has. From there a pointer is followed through
//! copies, sums and loads. Where the paths to an instruction do not agree on what a register points to, nothing is said.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::index::{UseKind, target};
use crate::model::{Arch, Cfg, Class, Flow, Function, Image, Insn, Mem, Reg, Sum};
use crate::types::{At, Inside, Local, Pointee, TypeId, Types, Wanted};
use crate::values::Holder;
use crate::{isa, stack};

/// A longer path is named after its last type.
const MAX_PATH: usize = 80;
const REGS: usize = 64;
/// Bytes from the stack pointer up that can have arguments of a call.
const STACK_ARGUMENTS: i64 = 0x60;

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
    /// Nothing is known of it but that it is the value that the instruction of this number put in the register.
    Same(usize, Reg),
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
    name: Option<Rc<str>>,
    /// The name is the one of what is there, and not of a pointer to it.
    is_object: bool,
    /// There are more values of the type after this one.
    array: bool,
    /// It is one of the array, and not known which.
    any: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct State {
    regs: Vec<Option<Place>>,
    /// Whole registers that were put in the stack frame, by the address less the stack pointer at the entry.
    slots: BTreeMap<i64, Place>,
}

impl State {
    fn reg(&self, reg: Reg) -> Option<&Place> {
        self.regs.get(usize::from(reg.0))?.as_ref()
    }

    fn forget(&mut self, which: impl Fn(&Place) -> bool) {
        self.regs.iter_mut().filter(|place| place.as_ref().is_some_and(&which)).for_each(|place| *place = None);
        self.slots.retain(|_, place| !which(place));
    }
}

/// What the memory operand of each instruction is, as far as it is known.
#[must_use]
pub fn of(image: &Image, function: &Function, cfg: &Cfg, types: &Types) -> Fields {
    let mut fields = Fields::new();
    if image.arch.is_bytecode() {
        // The operation itself names its field.
        for op in crate::bytecode::ops(image, function) {
            if matches!(op.act, crate::bytecode::Act::Field { .. })
                && let Some(name) = &op.operand
            {
                fields.insert(op.address, name.to_string());
            }
        }
        return fields;
    }
    each(image, function, cfg, types, |insn, used| {
        if let Some(name) = used.name {
            fields.insert(insn.address, name);
        }
    });
    fields
}

/// An instruction that uses a field, and its operand in the names of the source.
pub(crate) type FieldUse = (u64, UseKind, Option<String>);

/// The instructions that use the field, and how many use memory behind a pointer to something that is not known.
pub(crate) fn uses(
    image: &Image,
    function: &Function,
    cfg: &Cfg,
    types: &Types,
    wanted: &Wanted,
) -> (Vec<FieldUse>, usize) {
    let (mut found, mut unknown) = (Vec::new(), 0);
    each(image, function, cfg, types, |insn, used| {
        let mem = insn.facts.mem;
        let Some((of, offset, size)) = used.place else {
            unknown += usize::from(mem.is_some_and(is_behind));
            return;
        };
        if types.reaches(of, offset, size, wanted) {
            let kind = match mem {
                Some(mem) if mem.read && mem.write => UseKind::Update,
                Some(mem) if mem.write => UseKind::Write,
                Some(mem) if mem.read => UseKind::Read,
                _ => UseKind::Address,
            };
            found.push((insn.address, kind, used.name));
        }
    });
    (found, unknown)
}

/// The part of a type that an instruction uses: the type, how far into it, and how many bytes.
pub(crate) type PlaceUse = (Insn, TypeId, u64, u64);

#[derive(Default)]
pub(crate) struct Places {
    pub uses: Vec<PlaceUse>,
    /// How far behind a pointer to something that is not known the furthest read is.
    pub furthest: Option<i64>,
    /// The functions that get a pointer, where that is known, and the type that it points to.
    pub given: Vec<(Option<u64>, TypeId)>,
}

/// The parts of types that the instructions use.
pub(crate) fn places(image: &Image, function: &Function, cfg: &Cfg, types: &Types) -> Places {
    let mut places = Places::default();
    each(image, function, cfg, types, |insn, used| {
        places.given.extend(used.given.into_iter().map(|of| (insn.flow.callee(), of)));
        if let Some((of, offset, size)) = used.place {
            places.uses.push((insn.clone(), of, offset, size));
        } else {
            let read = insn.facts.mem.filter(|&mem| mem.read && is_behind(mem));
            places.furthest = places.furthest.max(read.map(|mem| mem.disp));
        }
    });
    places
}

/// Whether the memory is reached through a pointer, and is not in the stack frame.
fn is_behind(mem: Mem) -> bool {
    mem.base.is_some_and(|base| base != Reg::SP && base != Reg::BP)
}

/// What an instruction uses or makes the address of.
#[derive(Default)]
struct Used {
    name: Option<String>,
    /// A type, how far into it, and how many bytes.
    place: Option<(TypeId, u64, u64)>,
    /// What the arguments of a call point to.
    given: Vec<TypeId>,
}

fn each(image: &Image, function: &Function, cfg: &Cfg, types: &Types, mut found: impl FnMut(&Insn, Used)) {
    if types.list.is_empty() {
        return;
    }
    let locals: Vec<Local<'_>> = types.locals.at(function.address).collect();
    let held = held(cfg, &locals);
    let walk = Walk { image, function, cfg, types, locals, held, frames: stack::frames(cfg), open: stack::open(cfg) };
    let mut states: Vec<Option<State>> = vec![None; cfg.blocks.len()];
    if let Some(first) = states.first_mut() {
        let regs = (0..).map(|reg| Some(Place::Same(usize::MAX, Reg(reg)))).take(REGS).collect();
        *first = Some(State { regs, slots: BTreeMap::new() });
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
    for (state, block) in states.into_iter().zip(&cfg.blocks) {
        let Some(mut state) = state else { continue };
        for at in block.first..block.end {
            let used = walk.step(at, &mut state);
            if let Some(insn) = cfg.insns.get(at) {
                found(insn, used);
            }
        }
    }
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
    /// From here up, other code can write the stack frame.
    open: i64,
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

    /// Then `state` is the one after the instruction.
    fn step(&self, at: usize, state: &mut State) -> Used {
        let Some(insn) = self.cfg.insns.get(at) else { return Used::default() };
        for (local, place, part) in self.places(at) {
            self.learn(at, local, place, part, state);
        }
        let facts = &insn.facts;
        let there = facts.mem.and_then(|mem| Some((self.memory(at, insn, mem, state)?, u64::from(mem.size))));
        let given = self.given(at, insn, state);
        let mut named = there.as_ref().and_then(|(pointer, size)| self.named(pointer, *size));
        let mut place = there.and_then(|(pointer, size)| Some((pointer.of, self.element(&pointer)?.1, size)));
        let made = facts.sets.map(|sum| (sum.to, self.sum(at, insn, sum, state)));
        // The address of a field. One of the whole says nothing.
        if facts.mem.is_none()
            && let Some((_, Some(Place::To(pointer)))) = &made
            && pointer.offset != 0
        {
            named = self.start(pointer).map(|name| Named { name, pointee: None });
            place = self.element(pointer).map(|(_, offset)| (pointer.of, offset, 1));
        }
        let loaded = named.as_ref().filter(|_| self.is_load(insn)).and_then(|named| {
            let pointee = named.pointee?;
            let name = Some(named.name.as_str()).filter(|name| name.len() <= MAX_PATH).map(Rc::from);
            let pointer =
                Pointer { of: pointee.of, offset: 0, name, is_object: false, array: pointee.array, any: false };
            Some(Place::To(pointer))
        });
        let loaded = loaded.or_else(|| {
            let from = facts.mem.filter(|_| self.is_load(insn)).and_then(|mem| self.on_stack(at, mem))?;
            state.slots.get(&from).cloned()
        });
        // The facts have what both conventions let a call overwrite.
        let mut writes = facts.writes;
        if matches!(insn.flow, Flow::Call(_)) && self.image.arch == Arch::X86_64 && !self.image.windows {
            [Reg(6), Reg(7)].into_iter().for_each(|reg| writes.add(reg));
        }
        // A copy of a value that nothing is known of is still the same value.
        let made = made.map(|(to, place)| {
            let copied = facts.sets.filter(|sum| sum.index.is_none() && sum.disp == 0).and_then(|sum| sum.base);
            let same = || state.reg(copied?).filter(|place| matches!(place, Place::Same(..))).cloned();
            (to, place.or_else(same))
        });
        self.store(at, insn, state);
        // In the next turn of a loop the instruction makes another value.
        state.forget(|place| matches!(place, Place::Same(made, _) if *made == at));
        for (reg, slot) in (0..).map(Reg).zip(state.regs.iter_mut()) {
            let base = if let Some(Place::Near(base, _)) = slot { *base } else { reg };
            if writes.has(base) && base != reg {
                *slot = None;
            }
            if writes.has(reg) {
                *slot = loaded.clone().or(Some(Place::Same(at, reg)));
            }
        }
        // From the values before the instruction, so one that counts from the register itself is lost too.
        let made = made.filter(|(_, place)| !matches!(place, Some(Place::Near(base, _)) if writes.has(*base)));
        if let Some((to, Some(place))) = made
            && let Some(slot) = state.regs.get_mut(usize::from(to.0))
        {
            *slot = Some(place);
        }
        Used { name: named.map(|named| named.name), place, given }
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
        if let Some(start) = self.start_of(at, place).filter(|_| part.is_none()) {
            self.learn_slots(local, of, start, state);
        }
        let (reg, known) = match place {
            At::Register(Holder::General(reg)) => {
                let inside = match (part, self.types.size(Some(of))) {
                    (None, Some(size)) => self.types.inside(of, 0, size),
                    (Some(part), _) => self.types.inside(of, part, self.width()),
                    (None, None) => None,
                };
                let Some(inside) = inside else { return };
                let Some(pointee) = self.types.pointee(&inside) else { return };
                let name = Some((local.name.to_owned() + &inside.path).into());
                // One of the variables that the pointer is can say more of what comes after it.
                let before = state.reg(reg);
                let array = matches!(before, Some(Place::To(known)) if known.of == pointee.of && known.array);
                let array = array || pointee.array;
                (reg, Place::To(Pointer { of: pointee.of, offset: 0, name, is_object: false, array, any: false }))
            }
            At::Memory(reg, _) if reg != Reg::SP && self.frame(at, reg).is_none() => (reg, Place::Near(reg, 0)),
            _ => return,
        };
        // WHY: rustc says that a register has the pointer of an iterator when it has only the distance to it.
        if let Some(slot) =
            state.regs.get_mut(usize::from(reg.0)).filter(|slot| !matches!(slot, Some(Place::Number { .. })))
        {
            *slot = Some(known);
        }
    }

    /// The types that a function gets pointers to. One that is left over in a
    /// register counts too.
    fn given(&self, at: usize, insn: &Insn, state: &State) -> Vec<TypeId> {
        if !matches!(insn.flow, Flow::Call(_) | Flow::LastCall(_) | Flow::TailCall(_) | Flow::TailBranch(_)) {
            return Vec::new();
        }
        let registers: &[u8] = match (self.image.arch, self.image.windows) {
            (Arch::X86_64, true) => &[1, 2, 8, 9],
            (Arch::X86_64, false) => &[7, 6, 2, 1, 8, 9],
            _ => &[0, 1, 2, 3, 4, 5, 6, 7],
        };
        let held = registers.iter().filter_map(|&reg| self.held_by(at, Reg(reg), state));
        // More arguments are on the stack.
        let top = self.frame(at, Reg::SP).unwrap_or(i64::MAX);
        let above = state.slots.range(top..top.saturating_add(STACK_ARGUMENTS)).map(|(_, place)| place.clone());
        held.chain(above).filter_map(|place| Some(self.pointer(at, place)?.of)).collect()
    }

    fn held_by(&self, at: usize, reg: Reg, state: &State) -> Option<Place> {
        if let Some(offset) = self.frame(at, reg) {
            return Some(Place::Stack(offset));
        }
        state.reg(reg).filter(|place| !matches!(place, Place::Same(..))).cloned()
    }

    /// Where a variable in the stack frame starts, less the stack pointer at the entry.
    fn start_of(&self, at: usize, place: At) -> Option<i64> {
        // DWARF counts from the stack pointer before the call, which has put the return address there.
        let entry = if self.image.arch == Arch::X86_64 { 8 } else { 0 };
        match place {
            At::Memory(reg, offset) => self.frame(at, reg)?.checked_add(offset),
            At::Frame(offset) => offset.checked_add(entry),
            _ => None,
        }
    }

    /// The register whose value was put where a variable is has the value of the variable, and so has every copy.
    fn learn_slots(&self, local: &Local, of: TypeId, start: i64, state: &mut State) {
        let size = self.types.size(Some(of)).and_then(|size| i64::try_from(size).ok()).unwrap_or(0);
        let end = start.saturating_add(size.max(0));
        let there: Vec<(i64, usize, Reg)> = state
            .slots
            .range(start..end)
            .filter_map(
                |(&slot, place)| if let Place::Same(made, reg) = place { Some((slot, *made, *reg)) } else { None },
            )
            .collect();
        for (slot, made, reg) in there {
            let Ok(offset) = u64::try_from(slot - start) else { continue };
            let Some(inside) = self.types.inside(of, offset, self.width()) else { continue };
            let Some(Pointee { of, array }) = self.types.pointee(&inside) else { continue };
            let name = Some((local.name.to_owned() + &inside.path).into());
            let known = Place::To(Pointer { of, offset: 0, name, is_object: false, array, any: false });
            for place in state.regs.iter_mut().flatten().chain(state.slots.values_mut()) {
                if *place == Place::Same(made, reg) {
                    place.clone_from(&known);
                }
            }
        }
    }

    /// The address in the stack frame, less the stack pointer at the entry.
    fn on_stack(&self, at: usize, mem: Mem) -> Option<i64> {
        self.frame(at, mem.base?).filter(|_| mem.index.is_none())?.checked_add(mem.disp)
    }

    /// What the instruction does to the slots of the stack frame.
    fn store(&self, at: usize, insn: &Insn, state: &mut State) {
        let facts = &insn.facts;
        if matches!(insn.flow, Flow::Call(_)) || facts.class == Class::Block {
            state.slots.retain(|slot, _| *slot < self.open);
        }
        let width = i64::try_from(self.width()).unwrap_or(8);
        let mut overwrite = |start: i64, size: i64| {
            let end = start.saturating_add(size);
            state.slots.retain(|&slot, _| slot.saturating_add(width) <= start || slot >= end);
        };
        let Some(mem) = facts.mem.filter(|mem| mem.write) else {
            if let Some(sp) = self.frame(at, Reg::SP).filter(|_| facts.sp_change < 0) {
                overwrite(sp.saturating_add(facts.sp_change), facts.sp_change.saturating_neg());
            }
            return;
        };
        let Some(start) = self.on_stack(at, mem) else {
            match mem.base {
                Some(Reg::SP | Reg::BP) => state.slots.clear(),
                None if mem.index.is_none() => {}
                _ => state.slots.retain(|slot, _| *slot < self.open),
            }
            return;
        };
        overwrite(start, mem.size.into());
        let whole = !mem.read && facts.class == Class::Move && insn.flow == Flow::Next && i64::from(mem.size) == width;
        let mut from = (0..).map(Reg).take(REGS).filter(|&reg| facts.reads.has(reg) && mem.base != Some(reg));
        // Counted from a register, it is lost with that one.
        if let (true, Some(reg), None) = (whole, from.next(), from.next())
            && let Some(place) = state.reg(reg).filter(|place| !matches!(place, Place::Near(..)))
        {
            let place = place.clone();
            state.slots.insert(start, place);
        }
    }

    fn memory(&self, at: usize, insn: &Insn, mem: Mem, state: &State) -> Option<Pointer> {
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
        self.pointer(at, place?)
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
        let name = Some(local.name.into());
        Some(Place::To(Pointer { of, offset, name, is_object: true, array: false, any: false }))
    }

    /// The place as one in something with a type.
    fn pointer(&self, at: usize, place: Place) -> Option<Pointer> {
        let place = match place {
            Place::To(pointer) => return Some(pointer),
            Place::Number { .. } | Place::Same(..) => return None,
            Place::Near(base, address) => self.variable(at, |place| match place {
                At::Memory(reg, offset) if reg == base => address.checked_sub(offset),
                _ => None,
            }),
            Place::Stack(address) => self.variable(at, |place| address.checked_sub(self.start_of(at, place)?)),
            Place::Fixed(address) => {
                let (&start, global) = self.types.globals.range(..=address).next_back()?;
                let of = global.of?;
                let inside = address - start < self.types.size(Some(of))?;
                let name = Some(self.image.label(start)?.into());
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
        let name = Some((name + &path).into());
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
        let name = if name.starts_with('*') { format!("({name})") } else { name.to_string() };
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
        for (known, other) in known.regs.iter_mut().zip(&other.regs) {
            let Some(one) = known.as_ref().filter(|_| known != other) else { continue };
            let common = other.as_ref().and_then(|other| self.common(one, other));
            if *known != common {
                *known = common;
                changed = true;
            }
        }
        known.slots.retain(|slot, one| {
            let common = other.slots.get(slot).and_then(|other| self.common(one, other));
            changed |= common.as_ref() != Some(one);
            common.map(|common| *one = common).is_some()
        });
        changed
    }

    fn common(&self, one: &Place, other: &Place) -> Option<Place> {
        match (one, other) {
            _ if one == other => Some(one.clone()),
            (Place::To(one), Place::To(other)) => self.both(one, other).map(Place::To),
            (&Place::Number { step, rest }, &Place::Number { step: other, rest: end }) => {
                number(gcd(gcd(step, other), rest.abs_diff(end)), rest)
            }
            _ => None,
        }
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
        Place::Same(..) => return None,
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
    fn a_pointer_that_was_put_in_the_stack_frame() {
        // The variable is only there after the store, as in a build without optimization.
        let mut kept = local("n", TO_NODE, At::Frame(-0x10));
        kept.2[0].from = CODE + 14;
        let code = |between: fn(&mut CodeAssembler) -> Result<(), IcedError>| {
            names(vec![kept.clone()], |a| {
                a.sub(rsp, 0x38)?;
                a.mov(qword_ptr(rsp + 0x20), rdi)?;
                a.mov(qword_ptr(rsp + 0x30), rdi)?;
                a.mov(edx, dword_ptr(rdi + 8))?;
                between(a)?;
                a.mov(rax, qword_ptr(rsp + 0x20))?;
                a.mov(edx, dword_ptr(rax + 16))?;
                a.add(rsp, 0x38)?;
                a.ret()
            })
        };
        assert_eq!(code(|_| Ok(())), ["n.id", "n.grid[0][0]"]);
        assert_eq!(code(|a| a.call(CODE)), ["n.id", "n.grid[0][0]"]);
        // Something else is there now, or can be.
        assert_eq!(code(|a| a.mov(dword_ptr(rsp + 0x24), edx)), ["n.id"]);
        assert_eq!(code(|a| a.mov(qword_ptr(rsp + rdx * 8), 0)), ["n.id"]);
        let given = |a: &mut CodeAssembler| {
            a.lea(rdx, qword_ptr(rsp + 0x18))?;
            a.call(CODE)
        };
        assert_eq!(code(given), ["n.id"]);
    }

    #[test]
    fn who_uses_a_field() {
        let uses_of = |of: TypeId, path: &str| {
            let image = Image {
                functions: vec![Function { address: CODE, size: 0, name: None }],
                variables: vec![Variable { address: DATA, size: Some(48), name: "head".to_owned() }],
                ..Image::default()
            };
            let mut a = CodeAssembler::new(64).unwrap();
            a.mov(rax, qword_ptr(rdi)).unwrap();
            a.mov(dword_ptr(rax + 8), edx).unwrap();
            a.add(dword_ptr(rdi + 24), 1).unwrap();
            a.lea(rdx, qword_ptr(rdi + 16)).unwrap();
            // Two fields in one load.
            a.mov(rax, qword_ptr(rdi + 8)).unwrap();
            a.mov(ecx, dword_ptr(DATA + 8)).unwrap();
            // Nobody knows what is there.
            a.mov(ecx, dword_ptr(r8)).unwrap();
            a.ret().unwrap();
            let bytes = a.assemble(CODE).unwrap();
            let function = Function { address: CODE, size: bytes.len() as u64, name: None };
            let segments = vec![Segment { address: CODE, bytes, executable: true, writable: false }];
            let image = Image { segments, functions: vec![function.clone()], ..image };
            let mut types = types();
            let (name, to, spans) = first("n", TO_NODE, 7);
            types.locals.push(CODE, Local { name, of: Some(to), parameter: true, spans: &spans });
            let wanted = Wanted { types: [of].into(), path: path.split('.').map(str::to_owned).collect() };
            let (found, unknown) = uses(&image, &function, &body(&image, &function).cfg, &types, &wanted);
            assert_eq!(unknown, 1);
            found.into_iter().map(|(_, kind, name)| (kind, name.unwrap_or_default())).collect::<Vec<_>>()
        };
        let named = |kind, name: &str| (kind, name.to_owned());
        assert_eq!(
            uses_of(NODE, "id"),
            [
                named(UseKind::Write, "n.next.id"),
                named(UseKind::Read, "n.{id, either}"),
                named(UseKind::Read, "head.id")
            ]
        );
        assert_eq!(uses_of(NODE, "grid"), [named(UseKind::Update, "n.grid[0][2]"), named(UseKind::Address, "n.grid")]);
        assert_eq!(uses_of(NODE, "next"), [named(UseKind::Read, "n.next")]);
        assert_eq!(uses_of(OTHER, "a"), []);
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
