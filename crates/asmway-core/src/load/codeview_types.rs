//! Types and variables in the records of CodeView, which a PDB and a COFF object file have.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::pdb_lines::{Bytes, PROCEDURES, Records, procedure, type_key, type_name};
use super::pdb_types::{FORWARD, S_GDATA32, S_LDATA32};
use crate::a64;
use crate::model::{Arch, Reg};
use crate::types::{At, Field, Global, Local, Name, Span, Type, TypeId, TypeKind, Types};
use crate::values::Holder;

const S_END: u16 = 0x0006;
const S_FRAMEPROC: u16 = 0x1012;
const S_BLOCK32: u16 = 0x1103;
const S_CONSTANT: u16 = 0x1107;
const S_REGREL32: u16 = 0x1111;
const S_LOCAL: u16 = 0x113e;
const S_DEFRANGE_REGISTER: u16 = 0x1141;
const S_DEFRANGE_FRAMEPOINTER_REL: u16 = 0x1142;
const S_DEFRANGE_SUBFIELD_REGISTER: u16 = 0x1143;
const S_DEFRANGE_FRAMEPOINTER_REL_FULL_SCOPE: u16 = 0x1144;
const S_DEFRANGE_REGISTER_REL: u16 = 0x1145;
const S_INLINESITE: u16 = 0x114d;
const S_INLINESITE_END: u16 = 0x114e;
const S_INLINESITE2: u16 = 0x115d;

const LF_MODIFIER: u16 = 0x1001;
const LF_POINTER: u16 = 0x1002;
const LF_PROCEDURE: u16 = 0x1008;
const LF_MFUNCTION: u16 = 0x1009;
const LF_FIELDLIST: u16 = 0x1203;
const LF_BITFIELD: u16 = 0x1205;
const LF_ARRAY: u16 = 0x1503;
const LF_CLASS: u16 = 0x1504;
const LF_STRUCTURE: u16 = 0x1505;
const LF_UNION: u16 = 0x1506;
const LF_ENUM: u16 = 0x1507;
const LF_INTERFACE: u16 = 0x1519;

/// Field lists that go on in others end here.
const MAX_LISTS: usize = 1 << 12;

/// Numbers below this are types without a record.
const FIRST_RECORD: u32 = 0x1000;

/// Reads the types once, then the symbols of each module.
pub(super) struct Reader<'a> {
    arch: Arch,
    records: Records<'a>,
    /// Where the record in full is, by the name of the type.
    whole: HashMap<&'a [u8], u32>,
    basic: BTreeMap<u32, TypeId>,
    /// The first ones are the records, in their order.
    types: Types,
    /// The functions whose variables are read.
    seen: HashSet<u64>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(records: Records<'a>, arch: Arch) -> Self {
        // About one record in four is a type with a name. Growing takes the hash of every name again.
        let mut whole = HashMap::with_capacity(records.items.len() / 4);
        for (index, record) in (records.first..).zip(&records.items) {
            let mut bytes = Bytes(record);
            let kind =
                bytes.u16().filter(|kind| [LF_CLASS, LF_STRUCTURE, LF_UNION, LF_ENUM, LF_INTERFACE].contains(kind));
            let forward = kind.and_then(|_| bytes.take(2)).and_then(|_| bytes.u16()).is_none_or(|p| p & FORWARD != 0);
            if let Some(name) = type_key(record).filter(|_| !forward) {
                whole.entry(name).or_insert(index);
            }
        }
        let mut types = Types::default();
        types.list.resize(records.items.len(), Type::default());
        let mut reader = Self { arch, records, whole, basic: BTreeMap::new(), types, seen: HashSet::new() };
        for at in 0..reader.records.items.len() {
            let one = reader.record(at).unwrap_or_default();
            if let Some(slot) = reader.types.list.get_mut(at) {
                *slot = one;
            }
        }
        reader.name_forms();
        reader
    }

    pub(super) fn finish(mut self) -> Types {
        self.types.name_unnamed();
        self.types.locals.sort();
        self.types
    }

    /// Where the rest of a type is that the record only names.
    fn in_full(&self, record: &[u8]) -> Option<u32> {
        let mut bytes = Bytes(record);
        bytes.take(4)?;
        if bytes.u16()? & FORWARD == 0 {
            return None;
        }
        self.whole.get(type_key(record)?).copied()
    }

    fn id(&mut self, index: u32) -> Option<TypeId> {
        if index < FIRST_RECORD {
            return self.basic(index);
        }
        let record = self.records.get(index)?;
        let whole = self.in_full(record).unwrap_or(index);
        usize::try_from(whole.checked_sub(self.records.first)?).ok()
    }

    fn basic(&mut self, index: u32) -> Option<TypeId> {
        if let Some(&id) = self.basic.get(&index) {
            return Some(id);
        }
        let one = if index >> 8 & 7 == 0 {
            let (name, size) = basic(index)?;
            Type { name: name.into(), size: Some(size), kind: TypeKind::Plain }
        } else {
            let size = Some(if index >> 8 & 7 == 6 { 8 } else { 4 });
            Type { name: Name::default(), size, kind: TypeKind::Pointer(self.basic(index & 0xff)) }
        };
        let id = self.types.list.len();
        self.types.list.push(one);
        self.basic.insert(index, id);
        Some(id)
    }

    fn record(&mut self, at: usize) -> Option<Type> {
        let record = *self.records.items.get(at)?;
        let mut bytes = Bytes(record);
        let kind = bytes.u16()?;
        let unnamed = |size, kind| Some(Type { name: Name::default(), size, kind });
        match kind {
            LF_MODIFIER => {
                let of = bytes.u32()?;
                unnamed(None, TypeKind::Alias(self.id(of)))
            }
            LF_POINTER => {
                let (of, attributes) = (bytes.u32()?, bytes.u32()?);
                unnamed(Some(u64::from(attributes >> 13 & 0x3f)), TypeKind::Pointer(self.id(of)))
            }
            LF_PROCEDURE | LF_MFUNCTION => Some(Type { name: "fn".into(), ..Type::default() }),
            LF_ARRAY => {
                let of = bytes.u32()?;
                bytes.u32()?;
                let size = size(&mut bytes)?;
                let of = self.id(of);
                // The record has only the size of the whole.
                let count = self.size(of, 0).filter(|&one| one > 0).map(|one| size / one);
                unnamed(Some(size), TypeKind::Array { of, counts: vec![count] })
            }
            LF_CLASS | LF_STRUCTURE | LF_INTERFACE | LF_UNION | LF_ENUM => {
                let raw = type_name(record)?;
                let (_, properties) = (bytes.u16()?, bytes.u16()?);
                let first = bytes.u32()?;
                // clang and MSVC have these for a type that has no name.
                let raw = String::from_utf8_lossy(raw);
                let last = raw.rfind("::<").and_then(|at| raw.get(at + 2..)).unwrap_or(&raw);
                let unnamed = last.starts_with("<unnamed") || last.starts_with("<anonymous");
                let name = if unnamed { Name::default() } else { Name::from(&*raw) };
                if properties & FORWARD != 0 {
                    return Some(Type { name, ..Type::default() });
                }
                if kind == LF_ENUM {
                    let list = bytes.u32()?;
                    let size = self.id(first).and_then(|of| self.types.list.get(of)).and_then(|of| of.size);
                    let mut values = self.fields(list).1;
                    // clang writes a negative one as if it had no sign.
                    if let (Some((of, bytes @ 1..=8)), Some(_)) = (basic(first), size)
                        && of.starts_with('i')
                    {
                        for (_, value) in &mut values {
                            let unused = 128 - 8 * bytes;
                            *value = *value << unused >> unused;
                        }
                    }
                    return Some(Type { name, size, kind: TypeKind::Values(values) });
                }
                if kind != LF_UNION {
                    bytes.take(8)?;
                }
                let size = size(&mut bytes);
                let word = match kind {
                    _ if raw.starts_with("enum2$<") && kind == LF_UNION => "enum",
                    LF_UNION => "union",
                    _ => "struct",
                };
                Some(Type { name, size, kind: TypeKind::Fields { word, fields: self.fields(first).0 } })
            }
            _ => None,
        }
    }

    /// The records after this one are not read yet, so arrays of arrays look at the records themselves.
    fn size(&self, id: Option<TypeId>, depth: u32) -> Option<u64> {
        let id = id?;
        let Some(record) = self.records.items.get(id) else { return self.types.list.get(id)?.size };
        if depth > 16 {
            return None;
        }
        let mut bytes = Bytes(record);
        let known = |index: u32| {
            if index < FIRST_RECORD {
                return basic_size(index);
            }
            let record = self.records.get(index)?;
            let whole = self.in_full(record).unwrap_or(index);
            self.size(usize::try_from(whole.checked_sub(self.records.first)?).ok(), depth + 1)
        };
        match bytes.u16()? {
            LF_MODIFIER => known(bytes.u32()?),
            LF_POINTER => {
                bytes.take(4)?;
                Some(u64::from(bytes.u32()? >> 13 & 0x3f))
            }
            LF_ENUM => {
                bytes.take(4)?;
                known(bytes.u32()?)
            }
            LF_ARRAY => {
                bytes.take(8)?;
                size(&mut bytes)
            }
            LF_UNION => {
                bytes.take(8)?;
                size(&mut bytes)
            }
            LF_CLASS | LF_STRUCTURE | LF_INTERFACE => {
                bytes.take(16)?;
                size(&mut bytes)
            }
            _ => None,
        }
    }

    /// The parts of a class and the values of an enumeration.
    fn fields(&mut self, list: u32) -> (Vec<Field>, Vec<(String, i128)>) {
        let (mut fields, mut values) = (Vec::new(), Vec::new());
        let mut next = Some(list);
        for _ in 0..MAX_LISTS {
            let Some(record) = next.take().and_then(|index| self.records.get(index)) else { break };
            let mut bytes = Bytes(record);
            if bytes.u16() != Some(LF_FIELDLIST) {
                break;
            }
            // Damage ends the list.
            while !bytes.0.is_empty() && self.member(&mut bytes, &mut fields, &mut values, &mut next).is_some() {
                while let Some(&pad) = bytes.0.first().filter(|&&byte| byte >= 0xf0) {
                    if bytes.take(usize::from(pad & 0xf).max(1)).is_none() {
                        break;
                    }
                }
            }
        }
        (fields, values)
    }

    fn member(
        &mut self,
        bytes: &mut Bytes<'_>,
        fields: &mut Vec<Field>,
        values: &mut Vec<(String, i128)>,
        next: &mut Option<u32>,
    ) -> Option<()> {
        let kind = bytes.u16()?;
        let attributes = bytes.u16()?;
        let text = |bytes: &mut Bytes<'_>| bytes.cstr().map(|name| String::from_utf8_lossy(name).into_owned());
        match kind {
            // LF_MEMBER.
            0x150d => {
                let index = bytes.u32()?;
                let offset = size(bytes)?;
                let name = text(bytes)?;
                let mut field = Field::new(name, offset, None);
                let part = self.records.get(index).map(Bytes).and_then(|mut record| {
                    (record.u16()? == LF_BITFIELD).then_some(())?;
                    Some((record.u32()?, record.u8()?, record.u8()?))
                });
                field.of = match part {
                    Some((of, count, first)) => {
                        field.bits = Some((first.into(), count.into()));
                        self.id(of)
                    }
                    None => self.id(index),
                };
                fields.push(field);
            }
            // LF_BCLASS, LF_BINTERFACE.
            0x1400 | 0x151a => {
                let index = bytes.u32()?;
                let offset = size(bytes)?;
                fields.push(Field::new("(base)".to_owned(), offset, self.id(index)));
            }
            // LF_VBCLASS, LF_IVBCLASS.
            0x1401 | 0x1402 => {
                bytes.take(8)?;
                size(bytes)?;
                size(bytes)?;
            }
            // LF_ENUMERATE.
            0x1502 => {
                let value = number(bytes)?;
                values.push((text(bytes)?, value));
            }
            // LF_INDEX: the list goes on there.
            0x1404 => *next = Some(bytes.u32()?),
            // LF_VFUNCTAB.
            0x1409 => {
                let index = bytes.u32()?;
                fields.push(Field::new("(vtable)".to_owned(), 0, self.id(index)));
            }
            // LF_STMEMBER, LF_METHOD, LF_NESTTYPE.
            0x150e..=0x1510 => {
                bytes.u32()?;
                bytes.cstr()?;
            }
            // LF_ONEMETHOD. One that starts a slot of the vtable has its offset.
            0x1511 => {
                bytes.u32()?;
                if [4, 6].contains(&(attributes >> 2 & 7)) {
                    bytes.u32()?;
                }
                bytes.cstr()?;
            }
            _ => return None,
        }
        Some(())
    }

    /// rustc writes an `enum` as a union of structures `Variant0`, each with the form itself as `value`.
    fn name_forms(&mut self) {
        let form = |types: &Types, field: &Field| {
            let number = field.name.strip_prefix("variant")?;
            (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
            let TypeKind::Fields { fields, .. } = &types.get(field.of)?.kind else { return None };
            let value = fields.iter().find(|field| field.name == "value")?;
            let name = types.get(value.of)?.name.raw();
            // The path before it can have generic arguments with paths in them.
            let start = name.rfind("::").map_or(0, |at| at + 2);
            Some((name.get(start..)?.to_owned(), field.offset.checked_add(value.offset)?, value.of))
        };
        for at in 0..self.types.list.len() {
            let Some(Type { kind: TypeKind::Fields { word: "enum", fields }, .. }) = self.types.list.get(at) else {
                continue;
            };
            let named: Vec<_> = fields.iter().map(|field| form(&self.types, field)).collect();
            if let Some(Type { kind: TypeKind::Fields { fields, .. }, .. }) = self.types.list.get_mut(at) {
                for (field, named) in fields.iter_mut().zip(named) {
                    if let Some((name, offset, of)) = named {
                        *field = Field::new(name, offset, of);
                    }
                }
            }
        }
    }

    /// The variables of a symbol stream. `address` takes a section number and an offset.
    pub(super) fn symbols(&mut self, symbols: &[u8], address: impl Fn(u16, u32) -> Option<u64>) {
        let mut scope = Scope::default();
        for record in Records::numbered(0, symbols).items {
            let mut bytes = Bytes(record);
            let Some(kind) = bytes.u16() else { break };
            if PROCEDURES.contains(&kind) {
                self.close(&mut scope);
                if let Some(found) = procedure(bytes)
                    && let Some(start) = address(found.section, found.offset)
                {
                    scope.function = Some((start, start.saturating_add(found.len.into())));
                    scope.first = self.types.locals.len();
                }
            } else {
                // What is damaged is left out.
                let _ = self.symbol(kind, bytes, &mut scope, &address);
            }
        }
        self.close(&mut scope);
    }

    fn close(&mut self, scope: &mut Scope) {
        let Scope { function, first, .. } = std::mem::take(scope);
        if let Some((start, _)) = function
            && self.types.locals.len() > first
            // Folded functions share an address, and the first is taken, as for the lines.
            && !self.seen.insert(start)
        {
            self.types.locals.truncate(first);
        }
    }

    fn symbol(
        &mut self,
        kind: u16,
        mut bytes: Bytes<'_>,
        scope: &mut Scope,
        address: &impl Fn(u16, u32) -> Option<u64>,
    ) -> Option<()> {
        match kind {
            S_LDATA32 | S_GDATA32 => {
                let (index, offset, section) = (bytes.u32()?, bytes.u32()?, bytes.u16()?);
                let (at, of) = (address(section, offset)?, self.id(index));
                self.types.globals.entry(at).or_insert(Global { of, source: None });
                return Some(());
            }
            S_INLINESITE | S_INLINESITE2 => {
                scope.inlined += 1;
                return Some(());
            }
            S_INLINESITE_END => {
                scope.inlined = scope.inlined.saturating_sub(1);
                return Some(());
            }
            S_BLOCK32 | S_END => {
                scope.open = false;
                return Some(());
            }
            _ => {}
        }
        let (start, end) = scope.function.filter(|_| scope.inlined == 0)?;
        match kind {
            S_FRAMEPROC => {
                bytes.take(22)?;
                let flags = bytes.u32()?;
                scope.bases = [flags >> 14 & 3, flags >> 16 & 3].map(|number| frame_register(self.arch, number));
            }
            S_LOCAL | S_CONSTANT | S_REGREL32 => {
                scope.open = false;
                let before = if kind == S_REGREL32 { bytes.u32()?.cast_signed() } else { 0 };
                let index = bytes.u32()?;
                let mut span = None;
                let mut parameter = false;
                match kind {
                    S_LOCAL => parameter = bytes.u16()? & 1 != 0,
                    S_CONSTANT => span = Some(whole((start, end), At::Sometimes(number(&mut bytes)?))),
                    _ => {
                        let base = general(self.arch, bytes.u16()?)?;
                        span = Some(whole((start, end), At::Memory(base, before.into())));
                    }
                }
                let name = String::from_utf8_lossy(bytes.cstr()?);
                // A structure without a size is a constant 0 to the compiler, which says nothing.
                let of = self.id(index);
                if kind == S_CONSTANT
                    && of
                        .and_then(|of| self.types.list.get(of))
                        .is_some_and(|of| matches!(of.kind, TypeKind::Fields { .. }))
                {
                    return None;
                }
                self.types.locals.push(start, Local { name: &name, of, parameter, spans: span.as_slice() });
                scope.open = kind == S_LOCAL;
            }
            S_DEFRANGE_REGISTER | S_DEFRANGE_SUBFIELD_REGISTER => {
                let holder = register(self.arch, bytes.u16()?)?;
                bytes.u16()?;
                let part = if kind == S_DEFRANGE_REGISTER { None } else { Some(u64::from(bytes.u32()? & 0xfff)) };
                self.add_span(scope, At::Register(holder), part, bytes, address)?;
            }
            S_DEFRANGE_FRAMEPOINTER_REL | S_DEFRANGE_FRAMEPOINTER_REL_FULL_SCOPE => {
                let offset = i64::from(bytes.u32()?.cast_signed());
                let [local, parameter] = scope.bases;
                let last = self.types.locals.last().filter(|_| self.types.locals.len() > scope.first)?;
                let base = if last.parameter { parameter } else { local }?;
                let at = At::Memory(base, offset);
                if kind == S_DEFRANGE_FRAMEPOINTER_REL {
                    self.add_span(scope, at, None, bytes, address)?;
                } else if scope.open {
                    self.types.locals.push_span(whole((start, end), at));
                }
            }
            S_DEFRANGE_REGISTER_REL => {
                let base = general(self.arch, bytes.u16()?)?;
                // The offset in the variable, where only a part of it is there.
                let part = Some(u64::from(bytes.u16()? >> 4)).filter(|&part| part > 0);
                let offset = i64::from(bytes.u32()?.cast_signed());
                self.add_span(scope, At::Memory(base, offset), part, bytes, address)?;
            }
            _ => {}
        }
        Some(())
    }
}

fn whole((from, to): (u64, u64), at: At) -> Span {
    Span { from, to, at, part: None }
}

/// The procedure that is being read.
#[derive(Default)]
struct Scope {
    /// Where it starts and ends.
    function: Option<(u64, u64)>,
    /// How many functions inlined into it are open.
    inlined: u32,
    /// The registers that its variables and its parameters are counted from.
    bases: [Option<Reg>; 2],
    /// How many variables there were before its own.
    first: usize,
    /// The ranges that come are of its last variable.
    open: bool,
}

impl Reader<'_> {
    /// Adds a range of addresses, which has a list of gaps after it.
    fn add_span(
        &mut self,
        scope: &Scope,
        at: At,
        part: Option<u64>,
        mut bytes: Bytes<'_>,
        address: &impl Fn(u16, u32) -> Option<u64>,
    ) -> Option<()> {
        let (offset, section, len) = (bytes.u32()?, bytes.u16()?, bytes.u16()?);
        let start = address(section, offset)?;
        let end = start.checked_add(len.into())?;
        scope.open.then_some(())?;
        let mut from = start;
        while let (Some(gap), Some(len)) = (bytes.u16(), bytes.u16()) {
            let to = start.saturating_add(gap.into());
            if from < to {
                self.types.locals.push_span(Span { from, to: to.min(end), at, part });
            }
            from = from.max(to.saturating_add(len.into()));
        }
        if from < end {
            self.types.locals.push_span(Span { from, to: end, at, part });
        }
        Some(())
    }
}

/// The register that a frame counts from, by its number in `S_FRAMEPROC`.
fn frame_register(arch: Arch, number: u32) -> Option<Reg> {
    match (number, arch) {
        (1, _) => Some(Reg::SP),
        (2, _) => Some(Reg::BP),
        (3, Arch::X86_64) => Some(Reg(13)),
        (3, _) => a64::register_number(19),
        _ => None,
    }
}

fn general(arch: Arch, number: u16) -> Option<Reg> {
    match register(arch, number)? {
        Holder::General(reg) => Some(reg),
        Holder::Vector(_) => None,
    }
}

/// The register of a number in CodeView. A part of one is the whole one, as everywhere here, but not the second byte.
fn register(arch: Arch, number: u16) -> Option<Holder> {
    let low = |first: u16| u8::try_from(number - first).ok();
    if arch == Arch::Aarch64 {
        return match number {
            10..=40 => a64::register_number(low(10)?).map(Holder::General),
            50..=80 => a64::register_number(low(50)?).map(Holder::General),
            81 => Some(Holder::General(Reg::SP)),
            100..=131 => low(100).map(Holder::Vector),
            140..=171 => low(140).map(Holder::Vector),
            180..=211 => low(180).map(Holder::Vector),
            _ => None,
        };
    }
    // rax, rbx, rcx, rdx, rsi, rdi, rbp, rsp.
    const WIDE: [u8; 8] = [0, 3, 1, 2, 6, 7, 5, 4];
    Some(match number {
        1..=4 => Holder::General(Reg(low(1)?)),
        9..=16 => Holder::General(Reg(low(9)?)),
        17..=24 => Holder::General(Reg(low(17)?)),
        154..=161 => Holder::Vector(low(154)?),
        252..=259 => Holder::Vector(low(252)? + 8),
        // sil, dil, bpl, spl.
        324 => Holder::General(Reg(6)),
        325 => Holder::General(Reg(7)),
        326 => Holder::General(Reg(5)),
        327 => Holder::General(Reg(4)),
        328..=335 => Holder::General(Reg(*WIDE.get(usize::from(low(328)?))?)),
        336..=367 => Holder::General(Reg(8 + low(336)? % 8)),
        368..=383 => Holder::Vector(low(368)?),
        _ => return None,
    })
}

/// A number of any width.
fn number(bytes: &mut Bytes<'_>) -> Option<i128> {
    let wide = |bytes: &mut Bytes<'_>| Some(u64::from(bytes.u32()?) | u64::from(bytes.u32()?) << 32);
    Some(match bytes.u16()? {
        small @ 0..0x8000 => small.into(),
        0x8000 => bytes.u8()?.cast_signed().into(),
        0x8001 => bytes.u16()?.cast_signed().into(),
        0x8002 => bytes.u16()?.into(),
        0x8003 => bytes.u32()?.cast_signed().into(),
        0x8004 => bytes.u32()?.into(),
        0x8009 => wide(bytes)?.cast_signed().into(),
        0x800a => wide(bytes)?.into(),
        _ => return None,
    })
}

/// A number that is a size or an offset.
pub(super) fn size(bytes: &mut Bytes<'_>) -> Option<u64> {
    u64::try_from(number(bytes)?).ok()
}

/// The size of a type that has no record: the kind in the low byte, and above it whether it is a pointer to that.
pub(super) fn basic_size(index: u32) -> Option<u64> {
    match index >> 8 & 7 {
        0 => basic(index).map(|(_, size)| size).filter(|&size| size > 0),
        4 => Some(4),
        6 => Some(8),
        _ => None,
    }
}

fn basic(index: u32) -> Option<(&'static str, u64)> {
    Some(match index & 0xff {
        0x03 => ("void", 0),
        0x08 => ("HRESULT", 4),
        0x10 | 0x68 => ("i8", 1),
        0x20 | 0x69 => ("u8", 1),
        0x70 => ("char", 1),
        0x7c => ("char8_t", 1),
        0x11 | 0x72 => ("i16", 2),
        0x21 | 0x73 => ("u16", 2),
        0x71 => ("wchar_t", 2),
        0x7a => ("char16_t", 2),
        0x7b => ("char32_t", 4),
        0x12 | 0x74 => ("i32", 4),
        0x22 | 0x75 => ("u32", 4),
        0x13 | 0x76 => ("i64", 8),
        0x23 | 0x77 => ("u64", 8),
        0x14 | 0x78 => ("i128", 16),
        0x24 | 0x79 => ("u128", 16),
        0x30 => ("bool", 1),
        0x31 => ("bool16", 2),
        0x32 => ("bool32", 4),
        0x40 => ("f32", 4),
        0x41 => ("f64", 8),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Function;
    use crate::types;

    fn halves(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn record(kind: u16, parts: &[Vec<u8>]) -> Vec<u8> {
        let payload = parts.concat();
        [halves(&[u16::try_from(payload.len() + 2).unwrap(), kind]), payload].concat()
    }

    fn text(name: &str) -> Vec<u8> {
        [name.as_bytes(), &[0]].concat()
    }

    fn class(kind: u16, properties: u16, list: u32, size: u16, name: &str) -> Vec<u8> {
        let shape = if kind == LF_UNION { Vec::new() } else { words(&[0, 0]) };
        record(kind, &[halves(&[0, properties]), words(&[list]), shape, halves(&[size]), text(name)])
    }

    fn member(of: u32, offset: u16, name: &str) -> Vec<u8> {
        let mut bytes = [halves(&[0x150d, 3]), words(&[of]), halves(&[offset]), text(name)].concat();
        // Padding to 4 bytes says how much is left.
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0xf0 | u8::try_from(4 - bytes.len() % 4).unwrap());
        }
        bytes
    }

    fn records() -> Vec<u8> {
        let value = |value: &[u16], name: &str| [halves(&[0x1502, 3]), halves(value), text(name)].concat();
        [
            // 1000: only named here, in full at 1006.
            class(LF_STRUCTURE, FORWARD, 0, 0, "node"),
            record(LF_POINTER, &[words(&[0x1000, 8 << 13])]),
            record(LF_BITFIELD, &[words(&[0x75]), vec![5, 3]]),
            record(LF_FIELDLIST, &[value(&[7], "LARGE"), value(&[0x8004, 0xfffe, 0xffff], "NEG")]),
            record(LF_ENUM, &[halves(&[2, 0]), words(&[0x74, 0x1003]), text("kind")]),
            record(
                LF_FIELDLIST,
                &[
                    member(0x1001, 0, "next"),
                    member(0x1002, 8, "flag"),
                    member(0x1004, 12, "kind"),
                    member(0x1008, 16, "u"),
                    member(0x1009, 24, "grid"),
                ],
            ),
            class(LF_STRUCTURE, 0, 0x1005, 48, "node"),
            record(LF_FIELDLIST, &[member(0x13, 0, "l"), member(0x41, 0, "d")]),
            class(LF_UNION, 0, 0x1007, 8, "node::<unnamed-tag>"),
            record(LF_ARRAY, &[words(&[0x100a, 0x23]), halves(&[24]), text("")]),
            record(LF_ARRAY, &[words(&[0x74, 0x23]), halves(&[12]), text("")]),
            // 100b: an `enum` of rustc.
            record(LF_FIELDLIST, &[member(0x100e, 0, "variant0"), member(0x20, 0, "tag")]),
            class(LF_UNION, 0, 0x100b, 8, "enum2$<a::Shape>"),
            record(LF_FIELDLIST, &[member(0x100f, 0, "value")]),
            class(LF_STRUCTURE, 0, 0x100d, 8, "enum2$<a::Shape>::Variant0"),
            class(LF_STRUCTURE, 0, 0, 8, "enum2$<a::Shape>::Dot"),
        ]
        .concat()
    }

    fn symbols() -> Vec<u8> {
        let local = |of: u32, flags: u16, name: &str| record(S_LOCAL, &[words(&[of]), halves(&[flags]), text(name)]);
        let range = |from: u32, len: u16| [words(&[from]), halves(&[1, len])].concat();
        [
            record(S_GDATA32, &[words(&[0x1006, 0x80]), halves(&[2]), text("head")]),
            record(0x1110, &[words(&[0, 0, 0, 0x30, 0, 0, 0, 0x10]), halves(&[1]), vec![0], text("walk")]),
            // Both count from rsp.
            record(S_FRAMEPROC, &[vec![0; 22], words(&[1 << 14 | 1 << 16])]),
            local(0x1001, 1, "n"),
            // rcx, with a gap of 4 bytes at 8.
            record(S_DEFRANGE_REGISTER, &[halves(&[330, 0]), range(0x10, 0x20), halves(&[8, 4])]),
            local(0x1009, 0, "buffer"),
            record(S_DEFRANGE_FRAMEPOINTER_REL_FULL_SCOPE, &[words(&[0x20])]),
            local(0x74, 0, "gone"),
            record(S_CONSTANT, &[words(&[0x74]), halves(&[5]), text("five")]),
            record(S_INLINESITE, &[words(&[0, 0, 0])]),
            local(0x74, 0, "inlined"),
            record(S_INLINESITE_END, &[]),
            record(S_END, &[]),
        ]
        .concat()
    }

    fn read(records: &[u8], symbols: &[u8]) -> Types {
        let mut reader = Reader::new(Records::numbered(FIRST_RECORD, records), Arch::X86_64);
        reader.symbols(symbols, |section, offset| (u64::from(section) << 12).checked_add(offset.into()));
        reader.finish()
    }

    #[test]
    fn types_in_text() {
        let found = read(&records(), &[]);
        assert_eq!(
            types::list(&found, None),
            "a::Shape  8 bytes  enum
a::Shape+0x0  Dot  a::Shape::Dot
a::Shape+0x0  tag  u8

a::Shape::Dot  8 bytes  struct

a::Shape::Variant0  8 bytes  struct
a::Shape::Variant0+0x0  value  a::Shape::Dot

kind  4 bytes  enum
kind = 7  LARGE
kind = -2  NEG

node  48 bytes  struct
node+0x0  next  node*
node+0x8  flag  u32  bits 3 to 7
node+0xc  kind  kind
node+0x10  u  node::u
node+0x18  grid  [[i32; 3]; 2]

node::u  8 bytes  union
node::u+0x0  l  i64
node::u+0x0  d  f64
"
        );
    }

    #[test]
    fn variables_in_text() {
        let found = read(&records(), &symbols());
        let function = Function { address: 0x1010, size: 0x30, name: None };
        assert_eq!(
            types::locals(&found, &function, Arch::X86_64),
            "parameter  n       node*          rcx @0..8 @c..20
variable   buffer  [[i32; 3]; 2]  [rsp+0x20]
variable   gone    i32            not kept
variable   five    i32            is 5 at times
"
        );
        let head = found.globals.get(&0x2080).unwrap();
        assert_eq!((found.name(head.of), found.size(head.of)), ("node".to_owned(), Some(48)));
        // Only what the variables need.
        let used = types::used(&found, &[0x1010].into(), &[].into());
        assert!(!types::list(&found, Some(&used)).contains("Shape"));
    }

    #[test]
    fn survives_cuts_and_flipped_bytes() {
        let (records, symbols) = (records(), symbols());
        let use_all = |found: &Types| {
            let _ = types::list(found, None);
            for (address, _) in found.locals.iter() {
                let _ = types::locals(found, &Function { address, size: 1, name: None }, Arch::X86_64);
            }
        };
        for len in 0..records.len() {
            use_all(&read(&records[..len], &symbols));
        }
        for len in 0..symbols.len() {
            use_all(&read(&records, &symbols[..len]));
        }
        for value in [0, 1, 0x7f, 0xff] {
            for at in 0..records.len() {
                let mut damaged = records.clone();
                damaged[at] = value;
                use_all(&read(&damaged, &symbols));
            }
            for at in 0..symbols.len() {
                let mut damaged = symbols.clone();
                damaged[at] = value;
                use_all(&read(&records, &damaged));
            }
        }
    }
}
