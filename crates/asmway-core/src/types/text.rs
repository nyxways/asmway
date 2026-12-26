//! Types and variables as lines, each of which says all of its place: `Header+0x18  length  u64`.

use std::collections::{BTreeMap, BTreeSet};

use super::{At, Field, Local, Type, TypeId, TypeKind, Types};
use crate::isa;
use crate::model::{Arch, Function, Image};
use crate::names;
use crate::reasons::{is_users, normal};
use crate::values::Holder;

/// Names made of other names end here, so that a type that needs itself ends too.
const MAX_DEPTH: u32 = 12;

impl Types {
    pub(crate) fn get(&self, id: Option<TypeId>) -> Option<&Type> {
        self.list.get(id?)
    }

    /// `?` where the debug information does not say it.
    #[must_use]
    pub fn name(&self, id: Option<TypeId>) -> String {
        self.name_within(id, 0)
    }

    fn name_within(&self, id: Option<TypeId>, depth: u32) -> String {
        let Some(one) = self.get(id).filter(|_| depth < MAX_DEPTH) else { return "?".to_owned() };
        if !one.name.is_empty() {
            return one.name.to_string();
        }
        match &one.kind {
            // C has no type for nothing.
            TypeKind::Pointer(None) => "void*".to_owned(),
            TypeKind::Pointer(of) => self.name_within(*of, depth + 1) + "*",
            TypeKind::Alias(None) => "void".to_owned(),
            TypeKind::Alias(of) => self.name_within(*of, depth + 1),
            TypeKind::Array { of, counts } => {
                let mut name = self.name_within(*of, depth + 1);
                for count in counts.iter().rev() {
                    let count = count.map_or_else(|| "?".to_owned(), |count| count.to_string());
                    name = format!("[{name}; {count}]");
                }
                name
            }
            TypeKind::Plain | TypeKind::Fields { .. } | TypeKind::Values(_) => "?".to_owned(),
        }
    }

    /// In bytes.
    #[must_use]
    pub fn size(&self, id: Option<TypeId>) -> Option<u64> {
        self.size_within(id, 0)
    }

    fn size_within(&self, id: Option<TypeId>, depth: u32) -> Option<u64> {
        let one = self.get(id).filter(|_| depth < MAX_DEPTH)?;
        one.size.or_else(|| match &one.kind {
            TypeKind::Alias(of) => self.size_within(*of, depth + 1),
            TypeKind::Array { of, counts } => {
                let size = self.size_within(*of, depth + 1)?;
                counts.iter().try_fold(size, |size, count| size.checked_mul((*count)?))
            }
            _ => None,
        })
    }
}

/// The types that the variables of the functions and the global ones have, with all that those are made of.
#[must_use]
pub fn used(types: &Types, functions: &BTreeSet<u64>, globals: &BTreeSet<u64>) -> BTreeSet<TypeId> {
    let locals = types.locals.iter().filter(|(at, _)| functions.contains(at)).flat_map(|(_, locals)| locals);
    let globals = types.globals.iter().filter(|(at, _)| globals.contains(at));
    let mut left: Vec<TypeId> =
        locals.filter_map(|local| local.of).chain(globals.filter_map(|(_, global)| global.of)).collect();
    let mut used = BTreeSet::new();
    while let Some(id) = left.pop() {
        let Some(one) = types.list.get(id).filter(|_| used.insert(id)) else { continue };
        match &one.kind {
            TypeKind::Plain | TypeKind::Values(_) => {}
            TypeKind::Alias(of) | TypeKind::Pointer(of) | TypeKind::Array { of, .. } => left.extend(of),
            TypeKind::Fields { fields, .. } => left.extend(fields.iter().filter_map(|field| field.of)),
        }
    }
    used
}

/// The types that have parts, by name, each once: a line for it, then one for each part. `only`: no others.
#[must_use]
pub fn list(types: &Types, only: Option<&BTreeSet<TypeId>>) -> String {
    let mut texts: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (id, one) in types.list.iter().enumerate() {
        if !one.name.is_empty() && only.is_none_or(|only| only.contains(&id)) {
            let text = described(types, one);
            if !text.is_empty() {
                texts.entry(&*one.name).or_default().insert(text);
            }
        }
    }
    texts.into_values().flatten().collect::<Vec<_>>().join("\n")
}

fn described(types: &Types, one: &Type) -> String {
    let name = &one.name;
    let size = one.size.map(|size| format!("  {}", plural(size, "byte"))).unwrap_or_default();
    match &one.kind {
        TypeKind::Fields { fields, .. } if fields.is_empty() && one.size.is_none_or(|size| size == 0) => String::new(),
        TypeKind::Fields { word, fields } => {
            let mut text = format!("{name}{size}  {word}\n");
            // Compilers write them in any order.
            // One of no size says nothing, but in C an array at the end can go on.
            let shown = |field: &&Field| {
                let array = types.get(field.of).is_some_and(|of| matches!(of.kind, TypeKind::Array { .. }));
                array || types.size(field.of) != Some(0)
            };
            let mut fields: Vec<_> = fields.iter().filter(shown).collect();
            fields.sort_by_key(|field| (field.offset, field.bits));
            for field in fields {
                let bits = match field.bits {
                    Some((first, 1)) => format!("  bit {first}"),
                    Some((first, count)) => {
                        format!("  bits {first} to {}", first.saturating_add(count).saturating_sub(1))
                    }
                    None => String::new(),
                };
                let tag = field.tag.map(|tag| format!("  tag {tag}")).unwrap_or_default();
                let own = if field.name.is_empty() { "-" } else { &field.name };
                text.push_str(&format!("{name}+0x{:x}  {own}  {}{bits}{tag}\n", field.offset, types.name(field.of)));
            }
            text
        }
        TypeKind::Values(values) => {
            let mut text = format!("{name}{size}  enum\n");
            for (word, value) in values {
                text.push_str(&format!("{name} = {value}  {word}\n"));
            }
            text
        }
        TypeKind::Plain | TypeKind::Alias(_) | TypeKind::Pointer(_) | TypeKind::Array { .. } => String::new(),
    }
}

/// The addresses of the variables that are not of a library, as far as their source or else their name says it.
pub(crate) fn own_globals(image: &Image, types: &Types) -> BTreeSet<u64> {
    let own = |variable: &&crate::model::Variable| match types.globals.get(&variable.address) {
        Some(super::Global { source: Some((file, _)), .. }) => is_users(&normal(file)),
        Some(_) => {
            let name = names::display(&variable.name);
            // The compiler makes these. The files of DWARF do not have them.
            if name.ends_with("::vtable$") {
                return false;
            }
            let path = name.trim_start_matches("impl$").trim_start_matches(['<', '&']);
            !["core::", "alloc::", "std::", "__", "_"].iter().any(|prefix| path.starts_with(prefix))
        }
        None => false,
    };
    image.variables.iter().filter(own).map(|variable| variable.address).collect()
}

/// A line for each of the variables: its address, size, name and type, and where it is declared.
#[must_use]
pub fn globals(image: &Image, types: &Types, only: Option<&BTreeSet<u64>>) -> String {
    let mut text = String::new();
    for variable in &image.variables {
        if only.is_some_and(|only| !only.contains(&variable.address)) {
            continue;
        }
        let global = types.globals.get(&variable.address);
        let size = variable.size.or_else(|| types.size(global?.of));
        let mut cells = vec![
            format!("0x{:x}", variable.address),
            size.map_or_else(|| "?".to_owned(), |size| plural(size, "byte")),
            image.label(variable.address).unwrap_or_default(),
            types.name(global.and_then(|global| global.of)),
        ];
        cells.extend(global.and_then(|global| global.source.as_ref()).map(|(file, line)| format!("{file}:{line}")));
        text.push_str(&(cells.join("  ") + "\n"));
    }
    text
}

/// The parameters and the variables of the function, each with its type and where it is, from which offset to which.
#[must_use]
pub fn locals(types: &Types, function: &Function, arch: Arch) -> String {
    let locals = types.locals.get(&function.address).map(Vec::as_slice).unwrap_or_default();
    let rows: Vec<[String; 4]> = locals
        .iter()
        .map(|local| {
            let word = if local.parameter { "parameter" } else { "variable" };
            [word.to_owned(), local.name.clone(), types.name(local.of), places(local, function, arch)]
        })
        .collect();
    // Beyond this, one long type would push every place far to the right.
    let width = |column: usize| {
        rows.iter().filter_map(|row| row.get(column)).map(|cell| cell.chars().count()).max().unwrap_or(0).min(40)
    };
    let widths = [width(0), width(1), width(2), 0];
    let line = |row: &[String; 4]| {
        let cells = row.iter().zip(widths).map(|(cell, width)| format!("{cell:<width$}"));
        cells.collect::<Vec<_>>().join("  ").trim_end().to_owned() + "\n"
    };
    rows.iter().map(line).collect()
}

fn places(local: &Local, function: &Function, arch: Arch) -> String {
    if local.spans.is_empty() {
        return "not kept".to_owned();
    }
    let mut groups: Vec<(String, Vec<(u64, u64)>)> = Vec::new();
    for span in &local.spans {
        let place = place(span.at, arch);
        let place = match (span.part, span.at) {
            (Some(part), At::Number(_) | At::Sometimes(_)) => format!("+0x{part:x} {place}"),
            (Some(part), _) => format!("+0x{part:x} in {place}"),
            (None, _) => place,
        };
        let range = (span.from, span.to);
        match groups.iter_mut().find(|(known, _)| *known == place) {
            // The next span often starts where the one before ends.
            Some((_, ranges)) => match ranges.last_mut() {
                Some(last) if last.1 == range.0 => last.1 = range.1,
                _ => ranges.push(range),
            },
            None => groups.push((place, vec![range])),
        }
    }
    let end = function.address.saturating_add(function.size);
    let ranges = |ranges: &[(u64, u64)]| match ranges {
        &[(from, to)] if from <= function.address && to >= end => String::new(),
        _ => {
            let one = |&(from, to): &(u64, u64)| {
                format!("@{:x}..{:x}", from.saturating_sub(function.address), to.saturating_sub(function.address))
            };
            format!(" {}", ranges.iter().map(one).collect::<Vec<_>>().join(" "))
        }
    };
    groups.iter().map(|(place, spans)| format!("{place}{}", ranges(spans))).collect::<Vec<_>>().join(", ")
}

fn place(at: At, arch: Arch) -> String {
    match at {
        At::Register(holder) => isa::register(arch, holder, 0),
        At::Memory(base, offset) => format!("[{}{}]", isa::register(arch, Holder::General(base), 0), signed(offset)),
        At::Frame(offset) => format!("[sp before the call{}]", signed(offset)),
        At::Fixed(address) => format!("[0x{address:x}]"),
        At::Number(number) => format!("is {number}"),
        At::Sometimes(number) => format!("is {number} at times"),
    }
}

fn signed(offset: i64) -> String {
    // As in the text of an instruction.
    let sign = if offset < 0 { '-' } else { '+' };
    match offset.unsigned_abs() {
        0 => String::new(),
        small @ 1..10 => format!("{sign}{small}"),
        large => format!("{sign}0x{large:x}"),
    }
}

fn plural(count: u64, what: &str) -> String {
    let s = if count == 1 { "" } else { "s" };
    format!("{count} {what}{s}")
}
