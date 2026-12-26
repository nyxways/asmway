//! Types and variables from the DWARF of an ELF file, an object file or a WebAssembly module.

use std::collections::{HashMap, HashSet};

use addr2line::gimli::{self, AttributeValue as Value, Operation};

use super::LoadError;
use super::dwarf::{Reader, Sections, damaged};
use crate::a64;
use crate::model::{Arch, Image, Reg};
use crate::types::{At, Field, Global, Local, Name, Span, Type, TypeId, TypeKind, Types};
use crate::values::Holder;

type Entry<'a> = gimli::DebuggingInformationEntry<Reader<'a>>;
type Unit<'a> = gimli::Unit<Reader<'a>>;

/// How many entries a name is looked for in: a copy of a function points to the function, and that to its declaration.
const MAX_ORIGINS: usize = 4;

/// `code` is what the addresses of the DWARF count from.
pub(super) fn types(sections: &Sections<'_>, image: &Image, code: u64) -> Result<Types, LoadError> {
    let dwarf = sections.borrow(|(_, data)| gimli::EndianSlice::new(data, gimli::LittleEndian));
    let mut collected = Collected {
        image,
        code,
        types: Types::default(),
        seen: HashSet::new(),
        at: HashMap::new(),
        whole: HashMap::new(),
    };
    let mut units = dwarf.units();
    while let Some(header) = units.next().map_err(damaged)? {
        // The lines leave out a unit that cannot be read, too.
        let Ok(unit) = dwarf.unit(header) else { continue };
        collected.unit(&dwarf, &unit)?;
    }
    Ok(collected.finish())
}

struct Collected<'i> {
    image: &'i Image,
    code: u64,
    types: Types,
    /// The functions that have variables.
    seen: HashSet<u64>,
    /// The type of each entry, by its offset in `.debug_info`. An entry can point to one that comes later.
    at: HashMap<usize, TypeId>,
    /// The type in full by its path, for those that are only declared. C++ has them.
    whole: HashMap<String, TypeId>,
}

/// What an open entry is to those in it.
#[derive(Clone)]
enum Around {
    /// A unit, a namespace or a block: the path to what is in it.
    Path(String),
    Type(TypeId, String),
    /// One form of an `enum`, with its number in the tag.
    Form(TypeId, String, Option<i128>),
    Function(Box<Frame>),
    /// What is in it is left out.
    Nothing,
}

#[derive(Clone)]
struct Frame {
    path: String,
    start: u64,
    end: u64,
    /// What `DW_OP_fbreg` counts from.
    base: Option<At>,
}

impl Collected<'_> {
    fn unit(&mut self, dwarf: &gimli::Dwarf<Reader<'_>>, unit: &Unit<'_>) -> Result<(), LoadError> {
        let mut open: Vec<(isize, Around)> = Vec::new();
        let mut entries = unit.header.entries(&unit.abbreviations);
        while let Some(entry) = entries.next_dfs().map_err(damaged)? {
            while open.last().is_some_and(|&(depth, _)| depth >= entry.depth()) {
                open.pop();
            }
            // What stands in a unit has no path.
            let around = open.last().map_or_else(|| Around::Path(String::new()), |(_, around)| around.clone());
            if let Some(inner) = self.entry(&In { dwarf, unit }, entry, around) {
                open.push((entry.depth(), inner));
            }
        }
        Ok(())
    }

    /// The type that an entry has or will have.
    fn id(&mut self, offset: usize) -> TypeId {
        *self.at.entry(offset).or_insert_with(|| {
            self.types.list.push(Type::default());
            self.types.list.len() - 1
        })
    }

    fn of<'a>(&mut self, from: &In<'_, 'a>, entry: &Entry<'a>) -> Option<TypeId> {
        let offset = from.reference(from.find(entry, gimli::DW_AT_type)?)?;
        Some(self.id(offset))
    }

    fn put<'a>(&mut self, from: &In<'_, 'a>, entry: &Entry<'a>, one: Type) -> Option<TypeId> {
        let id = self.id(from.offset(entry)?);
        *self.types.list.get_mut(id)? = one;
        Some(id)
    }

    /// `None`: the entry changes nothing for those in it.
    fn entry<'a>(&mut self, from: &In<'_, 'a>, entry: &Entry<'a>, around: Around) -> Option<Around> {
        let path = match &around {
            Around::Path(path) | Around::Type(_, path) | Around::Form(_, path, _) => path.as_str(),
            Around::Function(frame) => frame.path.as_str(),
            Around::Nothing => return None,
        };
        let own = from.name(entry).filter(|name| !name.is_empty());
        let full = |name: &str| if path.is_empty() { name.to_owned() } else { format!("{path}::{name}") };
        let named = own.as_deref().map(&full).unwrap_or_default();
        let size = from.number(entry, gimli::DW_AT_byte_size);
        match entry.tag() {
            gimli::DW_TAG_compile_unit | gimli::DW_TAG_partial_unit | gimli::DW_TAG_type_unit => {
                Some(Around::Path(String::new()))
            }
            gimli::DW_TAG_namespace | gimli::DW_TAG_module => {
                Some(Around::Path(own.map_or_else(|| path.to_owned(), |own| full(&own))))
            }
            gimli::DW_TAG_base_type | gimli::DW_TAG_unspecified_type => {
                let name = own.unwrap_or_default().into();
                self.put(from, entry, Type { name, size, kind: TypeKind::Plain });
                Some(Around::Nothing)
            }
            gimli::DW_TAG_pointer_type | gimli::DW_TAG_reference_type | gimli::DW_TAG_rvalue_reference_type => {
                let of = self.of(from, entry);
                let size = size.or(Some(from.unit.encoding().address_size.into()));
                self.put(from, entry, Type { name: own.unwrap_or_default().into(), size, kind: TypeKind::Pointer(of) });
                Some(Around::Nothing)
            }
            gimli::DW_TAG_typedef => {
                let of = self.of(from, entry);
                self.put(from, entry, Type { name: named.into(), size: None, kind: TypeKind::Alias(of) });
                Some(Around::Nothing)
            }
            gimli::DW_TAG_const_type
            | gimli::DW_TAG_volatile_type
            | gimli::DW_TAG_restrict_type
            | gimli::DW_TAG_atomic_type => {
                let of = self.of(from, entry);
                self.put(from, entry, Type { name: Name::default(), size: None, kind: TypeKind::Alias(of) });
                Some(Around::Nothing)
            }
            gimli::DW_TAG_subroutine_type => {
                self.put(from, entry, Type { name: "fn".into(), ..Type::default() });
                Some(Around::Nothing)
            }
            gimli::DW_TAG_array_type => {
                let of = self.of(from, entry);
                let kind = TypeKind::Array { of, counts: Vec::new() };
                let id = self.put(from, entry, Type { name: Name::default(), size, kind })?;
                Some(Around::Type(id, String::new()))
            }
            gimli::DW_TAG_subrange_type => {
                if let Around::Type(id, _) = around
                    && let TypeKind::Array { counts, .. } = &mut self.types.list.get_mut(id)?.kind
                {
                    let last = from.number(entry, gimli::DW_AT_upper_bound).and_then(|last| last.checked_add(1));
                    // Where C leaves the length out, some compilers write the bound -1.
                    let last = last.filter(|&count| count > 0 && count < u64::MAX / 2);
                    counts.push(from.number(entry, gimli::DW_AT_count).or(last));
                }
                None
            }
            gimli::DW_TAG_structure_type
            | gimli::DW_TAG_class_type
            | gimli::DW_TAG_union_type
            | gimli::DW_TAG_interface_type => {
                let word = if entry.tag() == gimli::DW_TAG_union_type { "union" } else { "struct" };
                let kind = TypeKind::Fields { word, fields: Vec::new() };
                self.whole_or_not(from, entry, named, Type { name: Name::default(), size, kind })
            }
            gimli::DW_TAG_enumeration_type => self.whole_or_not(
                from,
                entry,
                named,
                Type { name: Name::default(), size, kind: TypeKind::Values(Vec::new()) },
            ),
            gimli::DW_TAG_enumerator => {
                if let Around::Type(id, _) = around
                    && let TypeKind::Values(values) = &mut self.types.list.get_mut(id)?.kind
                {
                    values.push((own?, from.signed(entry, gimli::DW_AT_const_value)?));
                }
                None
            }
            gimli::DW_TAG_variant_part => {
                if let Around::Type(id, _) = &around
                    && let TypeKind::Fields { word, .. } = &mut self.types.list.get_mut(*id)?.kind
                {
                    *word = "enum";
                }
                None
            }
            gimli::DW_TAG_variant => match around {
                Around::Type(id, path) => Some(Around::Form(id, path, from.signed(entry, gimli::DW_AT_discr_value))),
                _ => None,
            },
            gimli::DW_TAG_member | gimli::DW_TAG_inheritance => {
                let (Around::Type(id, _) | Around::Form(id, ..)) = around else { return None };
                // A static member of C++.
                if from.find(entry, gimli::DW_AT_external).is_some() {
                    return None;
                }
                let artificial = matches!(from.find(entry, gimli::DW_AT_artificial), Some(Value::Flag(true)));
                let name = match own {
                    Some(name) => name,
                    None if entry.tag() == gimli::DW_TAG_inheritance => "(base)".to_owned(),
                    // rustc leaves out the name of what says which form it is.
                    None if artificial => "tag".to_owned(),
                    None => String::new(),
                };
                let mut field = Field::new(
                    name,
                    from.number(entry, gimli::DW_AT_data_member_location).unwrap_or(0),
                    self.of(from, entry),
                );
                if let Around::Form(_, _, tag) = around {
                    field.tag = tag;
                }
                if let Some(count) = from.number(entry, gimli::DW_AT_bit_size) {
                    // Before DWARF 4 it was counted from the highest bit of a number of "byte_size".
                    let from_top = || {
                        let after = from.number(entry, gimli::DW_AT_bit_offset)?.checked_add(count)?;
                        size?.checked_mul(8)?.checked_sub(after)
                    };
                    let first = from.number(entry, gimli::DW_AT_data_bit_offset).or_else(from_top).unwrap_or(0);
                    field.offset = field.offset.checked_add(first / 8)?;
                    field.bits = Some((first % 8, count));
                }
                if let TypeKind::Fields { fields, .. } = &mut self.types.list.get_mut(id)?.kind {
                    fields.push(field);
                }
                None
            }
            gimli::DW_TAG_subprogram => {
                let path = own.map(|own| full(&own)).unwrap_or_default();
                Some(
                    self.function(from, entry, &path)
                        .map_or(Around::Nothing, |frame| Around::Function(Box::new(frame))),
                )
            }
            gimli::DW_TAG_inlined_subroutine | gimli::DW_TAG_call_site | gimli::DW_TAG_GNU_call_site => {
                Some(Around::Nothing)
            }
            gimli::DW_TAG_formal_parameter | gimli::DW_TAG_variable => {
                self.variable(from, entry, &around);
                None
            }
            _ => None,
        }
    }

    /// A type that is only declared here keeps its name, and gets the rest at the end.
    fn whole_or_not<'a>(
        &mut self,
        from: &In<'_, 'a>,
        entry: &Entry<'a>,
        named: String,
        mut one: Type,
    ) -> Option<Around> {
        let declared = matches!(from.find(entry, gimli::DW_AT_declaration), Some(Value::Flag(true)));
        if declared {
            one = Type::default();
        }
        one.name = named.as_str().into();
        let id = self.put(from, entry, one)?;
        if !declared && !named.is_empty() {
            self.whole.entry(named.clone()).or_insert(id);
        }
        Some(Around::Type(id, named))
    }

    fn function<'a>(&mut self, from: &In<'_, 'a>, entry: &Entry<'a>, path: &str) -> Option<Frame> {
        let mut ranges = from.dwarf.die_ranges(from.unit, entry).ok()?;
        let range = std::iter::from_fn(|| ranges.next().ok().flatten()).find(|range| range.begin < range.end)?;
        let functions = &self.image.functions;
        let start = range.begin.checked_add(self.code)?;
        // The DWARF of a module starts a function at its size, before the address that the image has.
        let inside =
            if self.image.arch == Arch::Wasm { range.end.checked_add(self.code)?.checked_sub(1)? } else { start };
        let function = functions.get(functions.partition_point(|f| f.address <= inside).checked_sub(1)?)?;
        if start > function.address
            || inside - function.address >= function.size
            || self.seen.contains(&function.address)
        {
            return None;
        }
        let base = match from.find(entry, gimli::DW_AT_frame_base) {
            Some(Value::Exprloc(expression)) => match self.places(from, expression, None).as_slice() {
                [(At::Register(Holder::General(register)), None)] => Some(At::Memory(*register, 0)),
                [(at, None)] => Some(*at),
                _ => None,
            },
            _ => None,
        };
        let end = function.address.saturating_add(function.size);
        Some(Frame { path: path.to_owned(), start: function.address, end, base })
    }

    fn variable<'a>(&mut self, from: &In<'_, 'a>, entry: &Entry<'a>, around: &Around) -> Option<()> {
        let frame = if let Around::Function(frame) = around { Some(frame) } else { None };
        let base = frame.and_then(|frame| frame.base);
        let mut spans = Vec::new();
        let (start, end) = frame.map_or((0, 0), |frame| (frame.start, frame.end));
        let span = |from: u64, to: u64, (at, part)| Span { from, to, at, part };
        match entry.attr_value(gimli::DW_AT_location) {
            Some(Value::Exprloc(expression)) => {
                let places = self.places(from, expression, base);
                if let [(At::Fixed(address), None)] = places.as_slice() {
                    let of = self.of(from, entry);
                    let source = from.source(entry);
                    self.types.globals.entry(*address).or_insert(Global { of, source });
                    return Some(());
                }
                spans.extend(places.into_iter().map(|place| span(start, end, place)));
            }
            Some(value) => {
                let mut list = from.dwarf.attr_locations(from.unit, value).ok().flatten()?;
                while let Ok(Some(one)) = list.next() {
                    let from_here = one.range.begin.checked_add(self.code)?.max(start);
                    let to = one.range.end.checked_add(self.code)?.min(end);
                    if from_here < to {
                        let places = self.places(from, one.data, base);
                        spans.extend(places.into_iter().map(|place| span(from_here, to, place)));
                    }
                }
            }
            None => {
                if let Some(value) = from.signed(entry, gimli::DW_AT_const_value) {
                    spans.push(span(start, end, (At::Number(value), None)));
                }
            }
        }
        let frame = frame?;
        let name = from.name(entry)?;
        let parameter = entry.tag() == gimli::DW_TAG_formal_parameter;
        let of = self.of(from, entry);
        self.types.locals.push(frame.start, Local { name: &name, of, parameter, spans: &spans });
        self.seen.insert(frame.start);
        Some(())
    }

    /// The places that an expression names, each with the offset of the part that is there. What takes a calculation is
    /// left out.
    fn places<'a>(
        &self,
        from: &In<'_, 'a>,
        expression: gimli::Expression<Reader<'a>>,
        base: Option<At>,
    ) -> Vec<(At, Option<u64>)> {
        let mut places = Vec::new();
        let mut done = 0u64;
        let mut now: Vec<At> = Vec::new();
        let mut known = true;
        let mut operations = expression.operations(from.unit.encoding());
        while let Ok(Some(operation)) = operations.next() {
            let next = match operation {
                Operation::Register { register } => holder(self.image.arch, register.0).map(At::Register),
                Operation::RegisterOffset { register, offset, .. } => match holder(self.image.arch, register.0) {
                    Some(Holder::General(register)) => Some(At::Memory(register, offset)),
                    _ => None,
                },
                Operation::FrameOffset { offset } => match base {
                    Some(At::Memory(register, first)) => first.checked_add(offset).map(|at| At::Memory(register, at)),
                    Some(At::Frame(first)) => first.checked_add(offset).map(At::Frame),
                    _ => None,
                },
                Operation::CallFrameCFA => Some(At::Frame(0)),
                Operation::Address { address } => {
                    Some(At::Fixed(address.wrapping_add(if self.image.arch == Arch::Wasm { 0 } else { self.code })))
                }
                Operation::AddressIndex { index } => from.dwarf.address(from.unit, index).ok().map(At::Fixed),
                Operation::WasmLocal { index } => local(index).map(At::Register),
                Operation::UnsignedConstant { value } => Some(At::Number(value.into())),
                Operation::SignedConstant { value } => Some(At::Number(value.into())),
                Operation::StackValue => {
                    // A place in memory here is a sum that is in no register. A local of WebAssembly is always a value.
                    known &= matches!(now.as_slice(), [At::Number(_) | At::Register(_)]);
                    continue;
                }
                Operation::Piece { size_in_bits, .. } => {
                    if let ([at], true) = (now.as_slice(), known) {
                        places.push((*at, Some(done)));
                    }
                    done = done.saturating_add(size_in_bits / 8);
                    now.clear();
                    known = true;
                    continue;
                }
                _ => None,
            };
            match next {
                Some(next) => now.push(next),
                None => known = false,
            }
        }
        if let ([at], true) = (now.as_slice(), known) {
            places.push((*at, None));
        }
        places
    }

    fn finish(mut self) -> Types {
        for at in 0..self.types.list.len() {
            let Some(one) = self.types.list.get(at) else { continue };
            if one.kind == TypeKind::Plain && one.size.is_none() {
                let whole = self.whole.get(one.name.raw()).and_then(|&whole| self.types.list.get(whole)).cloned();
                if let (Some(whole), Some(slot)) = (whole, self.types.list.get_mut(at)) {
                    *slot = whole;
                }
            }
        }
        self.types.name_unnamed();
        self.types.locals.sort();
        self.types
    }
}

/// Where the entries are.
struct In<'u, 'a> {
    dwarf: &'u gimli::Dwarf<Reader<'a>>,
    unit: &'u Unit<'a>,
}

impl<'a> In<'_, 'a> {
    fn offset(&self, entry: &Entry<'_>) -> Option<usize> {
        Some(entry.offset().to_debug_info_offset(&self.unit.header)?.0)
    }

    /// The offset in `.debug_info` that the attribute points to.
    fn reference(&self, value: Value<Reader<'_>>) -> Option<usize> {
        match value {
            Value::UnitRef(offset) => Some(offset.to_debug_info_offset(&self.unit.header)?.0),
            Value::DebugInfoRef(offset) => Some(offset.0),
            _ => None,
        }
    }

    /// The attribute of the entry, or of the one that it is a copy of.
    fn find(&self, entry: &Entry<'a>, name: gimli::DwAt) -> Option<Value<Reader<'a>>> {
        if let Some(value) = entry.attr_value(name) {
            return Some(value);
        }
        let mut origin = origin(entry)?;
        for _ in 0..MAX_ORIGINS {
            let entry = self.unit.entry(origin).ok()?;
            if let Some(value) = entry.attr_value(name) {
                return Some(value);
            }
            origin = self::origin(&entry)?;
        }
        None
    }

    fn name(&self, entry: &Entry<'a>) -> Option<String> {
        let text = self.dwarf.attr_string(self.unit, self.find(entry, gimli::DW_AT_name)?).ok()?;
        Some(text.to_string_lossy().into_owned())
    }

    fn number(&self, entry: &Entry<'a>, name: gimli::DwAt) -> Option<u64> {
        self.find(entry, name)?.udata_value()
    }

    fn signed(&self, entry: &Entry<'a>, name: gimli::DwAt) -> Option<i128> {
        let value = self.find(entry, name)?;
        // The forms of a fixed width do not say whether there is a sign.
        value.udata_value().map(i128::from).or_else(|| value.sdata_value().map(i128::from))
    }

    /// The file and the line of the declaration.
    fn source(&self, entry: &Entry<'a>) -> Option<(String, u32)> {
        let line = u32::try_from(self.number(entry, gimli::DW_AT_decl_line)?).ok()?;
        let Value::FileIndex(index) = self.find(entry, gimli::DW_AT_decl_file)? else { return None };
        let header = self.unit.line_program.as_ref()?.header();
        let file = header.file(index)?;
        let text =
            |value| self.dwarf.attr_string(self.unit, value).ok().map(|text| text.to_string_lossy().into_owned());
        let mut path = text(file.path_name())?;
        let is_whole = |path: &str| path.starts_with(['/', '\\']) || path.get(1..2) == Some(":");
        let first = self.unit.comp_dir.as_ref().map(|folder| folder.to_string_lossy().into_owned());
        for folder in [file.directory(header).and_then(text), first].into_iter().flatten() {
            if !is_whole(&path) && !folder.is_empty() {
                path = format!("{}/{path}", folder.trim_end_matches('/'));
            }
        }
        Some((path, line))
    }
}

/// The entry in the same unit that this one is a copy or the definition of.
fn origin(entry: &Entry<'_>) -> Option<gimli::UnitOffset> {
    let of = |name| match entry.attr_value(name) {
        Some(Value::UnitRef(offset)) => Some(offset),
        _ => None,
    };
    of(gimli::DW_AT_abstract_origin).or_else(|| of(gimli::DW_AT_specification))
}

/// The register of a number in DWARF.
fn holder(arch: Arch, number: u16) -> Option<Holder> {
    // rax, rdx, rcx, rbx, rsi, rdi, rbp, rsp.
    const FIRST: [u8; 8] = [0, 2, 1, 3, 6, 7, 5, 4];
    let number = u8::try_from(number).ok()?;
    match (arch, number) {
        (Arch::X86_64, 0..=7) => FIRST.get(usize::from(number)).map(|&number| Holder::General(Reg(number))),
        (Arch::X86_64, 8..=15) => Some(Holder::General(Reg(number))),
        (Arch::X86_64, 17..=32) => Some(Holder::Vector(number - 17)),
        (Arch::Aarch64, 0..=31) => a64::register_number(number).map(Holder::General),
        (Arch::Aarch64, 64..=95) => Some(Holder::Vector(number - 64)),
        _ => None,
    }
}

/// A local of WebAssembly, as `wasm` numbers them.
fn local(index: u32) -> Option<Holder> {
    let index = u8::try_from(index).ok().filter(|&index| index < 46)?;
    Some(Holder::General(Reg(if index < 4 { index } else { index + 2 })))
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;
    use crate::model::Function;
    use crate::types;

    type Kind = (u16, bool, &'static [(u16, u8)]);

    /// Each one has the number of its place in the list, from 1: a tag, whether it has entries in it, and pairs of an
    /// attribute and a form.
    const KINDS: [Kind; 18] = [
        (0x11, true, &[]),
        // 2: a type with a size and a name.
        (0x24, false, &[(0x0b, 0x0b), (0x03, 0x08)]),
        // 3: a namespace.
        (0x39, true, &[(0x03, 0x08)]),
        // 4: a structure.
        (0x13, true, &[(0x0b, 0x0b), (0x03, 0x08)]),
        // 5: a member with a type and an offset.
        (0x0d, false, &[(0x03, 0x08), (0x49, 0x13), (0x38, 0x0b)]),
        // 6: a bit field.
        (0x0d, false, &[(0x03, 0x08), (0x49, 0x13), (0x6b, 0x0b), (0x0d, 0x0b)]),
        // 7: a pointer.
        (0x0f, false, &[(0x49, 0x13)]),
        // 8: a variant part, 9: a variant with a number, 10: its member.
        (0x33, true, &[]),
        (0x19, true, &[(0x16, 0x0b)]),
        (0x0d, false, &[(0x49, 0x13), (0x38, 0x0b), (0x03, 0x08)]),
        // 11: a declaration.
        (0x13, false, &[(0x03, 0x08), (0x3c, 0x19)]),
        // 12: a function whose frame base is a register.
        (0x2e, true, &[(0x03, 0x08), (0x11, 0x01), (0x12, 0x06), (0x40, 0x18)]),
        // 13: a parameter, 14: a variable, both with an expression.
        (0x05, false, &[(0x03, 0x08), (0x49, 0x13), (0x02, 0x18)]),
        (0x34, false, &[(0x03, 0x08), (0x49, 0x13), (0x02, 0x18)]),
        // 15: an array, 16: its length.
        (0x01, true, &[(0x49, 0x13)]),
        (0x21, false, &[(0x37, 0x0b)]),
        // 17: an inlined function.
        (0x1d, true, &[]),
        // 18: a member that the compiler made.
        (0x0d, false, &[(0x49, 0x13), (0x38, 0x0b), (0x34, 0x19)]),
    ];

    fn abbreviations() -> Vec<u8> {
        let mut bytes = Vec::new();
        for (number, (tag, inner, attributes)) in (1..).zip(KINDS) {
            bytes.extend([number, tag as u8, inner.into()]);
            attributes.iter().for_each(|&(name, form)| bytes.extend([name as u8, form]));
            bytes.extend([0, 0]);
        }
        bytes.push(0);
        bytes
    }

    fn info() -> Vec<u8> {
        // Version 4, abbreviations at 0, addresses of 8 bytes. The length is filled in below.
        let mut bytes = vec![0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 8, 1];
        let mut entry = |kind: u8, parts: &[&[u8]]| {
            let at = u32::try_from(bytes.len()).unwrap().to_le_bytes();
            bytes.push(kind);
            parts.iter().for_each(|part| bytes.extend(*part));
            at
        };
        let end: (u8, &[&[u8]]) = (0, &[]);
        let int = entry(2, &[&[4], b"int\0"]);
        entry(3, &[b"app\0"]);
        let declared = entry(11, &[b"Node\0"]);
        let pointer = entry(7, &[&declared]);
        let grid = entry(15, &[&int]);
        entry(16, &[&[2]]);
        entry(16, &[&[3]]);
        entry(end.0, end.1);
        let part = entry(4, &[&[4], b"\0"]);
        entry(5, &[b"x\0", &int, &[0]]);
        entry(end.0, end.1);
        let node = entry(4, &[&[40], b"Node\0"]);
        entry(5, &[b"next\0", &pointer, &[0]]);
        entry(6, &[b"flag\0", &int, &[67], &[5]]);
        entry(5, &[b"part\0", &part, &[12]]);
        entry(5, &[b"grid\0", &grid, &[16]]);
        entry(end.0, end.1);
        entry(4, &[&[8], b"Shape\0"]);
        entry(8, &[]);
        entry(18, &[&int, &[0]]);
        entry(9, &[&[7]]);
        entry(10, &[&int, &[4], b"Dot\0"]);
        entry(end.0, end.1);
        entry(end.0, end.1);
        entry(end.0, end.1);
        // At 0x9000.
        entry(14, &[b"HEAD\0", &node, &[9, 3, 0, 0x90, 0, 0, 0, 0, 0, 0]]);
        // At 0x1000, with rbp as the frame base.
        entry(12, &[b"walk\0", &0x1000u64.to_le_bytes(), &0x20u32.to_le_bytes(), &[1, 0x56]]);
        entry(13, &[b"n\0", &pointer, &[1, 0x55]]);
        // In two parts: rsi, then the number 5.
        entry(13, &[b"pair\0", &int, &[7, 0x54, 0x93, 8, 0x35, 0x9f, 0x93, 8]]);
        entry(14, &[b"grid\0", &grid, &[2, 0x91, 0x70]]);
        // rdi + 1 is in no register.
        entry(14, &[b"sum\0", &int, &[3, 0x75, 1, 0x9f]]);
        entry(14, &[b"gone\0", &int, &[0]]);
        entry(17, &[]);
        entry(14, &[b"inlined\0", &int, &[1, 0x55]]);
        for _ in 0..4 {
            entry(end.0, end.1);
        }
        let length = u32::try_from(bytes.len() - 4).unwrap();
        bytes[..4].copy_from_slice(&length.to_le_bytes());
        bytes
    }

    fn function() -> Function {
        Function { address: 0x1000, size: 0x20, name: None }
    }

    fn read(info: &[u8], abbreviations: &[u8]) -> Result<Types, LoadError> {
        let image = Image { functions: vec![function()], ..Image::default() };
        let sections = gimli::DwarfSections::load(|id| {
            let data = match id {
                gimli::SectionId::DebugInfo => info,
                gimli::SectionId::DebugAbbrev => abbreviations,
                _ => &[],
            };
            Ok::<_, LoadError>((id, Cow::Borrowed(data)))
        })?;
        types(&sections, &image, 0)
    }

    #[test]
    fn types_and_variables_in_text() {
        let found = read(&info(), &abbreviations()).unwrap();
        assert_eq!(
            types::list(&found, None),
            "app::Node  40 bytes  struct
app::Node+0x0  next  app::Node*
app::Node+0x8  flag  int  bits 3 to 7
app::Node+0xc  part  app::Node::part
app::Node+0x10  grid  [[int; 3]; 2]

app::Node::part  4 bytes  struct
app::Node::part+0x0  x  int

app::Shape  8 bytes  enum
app::Shape+0x0  tag  int
app::Shape+0x4  Dot  int  tag 7
"
        );
        assert_eq!(
            types::locals(&found, &function(), Arch::X86_64),
            "parameter  n     app::Node*     rdi
parameter  pair  int            +0x0 in rsi, +0x8 is 5
variable   grid  [[int; 3]; 2]  [rbp-0x10]
variable   sum   int            not kept
variable   gone  int            not kept
"
        );
        let head = found.globals.get(&0x9000).unwrap();
        assert_eq!((found.name(head.of), found.size(head.of)), ("app::Node".to_owned(), Some(40)));
    }

    #[test]
    fn survives_cuts_and_flipped_bytes() {
        let (info, abbreviations) = (info(), abbreviations());
        let use_all = |info: &[u8], abbreviations: &[u8]| {
            if let Ok(found) = read(info, abbreviations) {
                let _ = types::list(&found, None);
                let _ = types::locals(&found, &function(), Arch::X86_64);
            }
        };
        for len in 0..info.len() {
            use_all(&info[..len], &abbreviations);
        }
        for value in [0, 1, 0x7f, 0xff] {
            for at in 0..info.len() {
                let mut damaged = info.clone();
                damaged[at] = value;
                use_all(&damaged, &abbreviations);
            }
            for at in 0..abbreviations.len() {
                let mut damaged = abbreviations.clone();
                damaged[at] = value;
                use_all(&info, &damaged);
            }
        }
    }
}
