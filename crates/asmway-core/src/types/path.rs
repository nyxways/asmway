//! From a place inside of a type to the names of the fields that lead there.

use std::collections::HashMap;

use super::{Field, Name, Type, TypeId, TypeKind, Types};

/// Types in types end here, so that one that has itself in it ends too.
pub(super) const MAX_DEPTH: usize = 32;
/// How deep the forms of an `enum` or a `union` are compared.
const MAX_FORMS: usize = 6;

/// What is at a place in a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inside {
    /// Such as `.name.len` or `.grid[2]`. Empty for the whole.
    pub path: String,
    /// `None`: no single field.
    pub of: Option<TypeId>,
    /// The name of the type of the elements, where the code of a library keeps a pointer to them as one to bytes.
    element: Option<String>,
    /// It is a pointer of a slice, which has more elements after the first one.
    slice: bool,
}

/// What a pointer points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pointee {
    pub of: TypeId,
    /// There can be more of them after it.
    pub array: bool,
}

/// How large a part of a type is that is looked for.
#[derive(Clone, Copy)]
pub(super) struct Part {
    pub offset: u64,
    pub size: u64,
}

impl Part {
    fn within(self, field: &Field, size: u64) -> bool {
        field.offset <= self.offset && self.offset.saturating_add(self.size) <= field.offset.saturating_add(size)
    }

    pub(super) fn overlaps(self, field: &Field, size: u64) -> bool {
        field.offset < self.offset.saturating_add(self.size) && self.offset < field.offset.saturating_add(size)
    }

    pub(super) fn after(self, start: u64) -> Self {
        Self { offset: self.offset.saturating_sub(start), ..self }
    }

    /// What of it is in the field that has `size` bytes from `start`.
    pub(super) fn of_field(self, start: u64, size: u64) -> Self {
        let offset = self.offset.max(start);
        let end = self.offset.saturating_add(self.size).min(start.saturating_add(size));
        Self { offset: offset - start, size: end.saturating_sub(offset) }
    }

    /// Its place in one element of an array, or all of one where it is in several.
    pub(super) fn of_element(self, size: u64) -> Self {
        let offset = self.offset % size;
        if offset.saturating_add(self.size) > size { Self { offset: 0, size } } else { Self { offset, ..self } }
    }
}

impl Types {
    /// The type without its other names.
    pub(super) fn plain(&self, mut id: TypeId) -> Option<(TypeId, &Type)> {
        for _ in 0..MAX_DEPTH {
            match self.list.get(id)? {
                Type { kind: TypeKind::Alias(of), .. } => id = (*of)?,
                one => return Some((id, one)),
            }
        }
        None
    }

    /// The fields that take room, each with its size. That of a bit field is up to the byte with its last bit.
    pub(super) fn parts<'t>(&'t self, fields: &'t [Field]) -> impl Iterator<Item = (&'t Field, u64)> {
        fields.iter().filter_map(|field| {
            let size = match field.bits {
                Some((first, count)) => first.checked_add(count)?.div_ceil(8),
                None => self.size(field.of)?,
            };
            (size > 0).then_some((field, size))
        })
    }

    /// The one field that takes room.
    pub(super) fn only<'t>(&'t self, fields: &'t [Field]) -> Option<&'t Field> {
        let mut parts = self.parts(fields);
        let (field, _) = parts.next()?;
        parts.next().is_none().then_some(field)
    }

    /// Whether data of the type is in the part of it. The padding of a form of an `enum` is none.
    fn has_data(&self, id: Option<TypeId>, part: Part, depth: usize) -> bool {
        let Some((_, one)) = id.and_then(|id| self.plain(id)) else { return false };
        match &one.kind {
            TypeKind::Fields { fields, .. } if depth < MAX_FORMS => self.parts(fields).any(|(field, size)| {
                part.overlaps(field, size) && self.has_data(field.of, part.after(field.offset), depth + 1)
            }),
            _ => true,
        }
    }

    /// The one field that has the whole part in it. In an `enum` or a `union`, no other one may have data there.
    pub(super) fn field_at<'t>(&'t self, word: &str, fields: &'t [Field], part: Part) -> Option<&'t Field> {
        let shared = word != "struct";
        let mut found = self.parts(fields).filter(|&(field, size)| {
            part.overlaps(field, size) && (!shared || self.has_data(field.of, part.after(field.offset), 0))
        });
        let (field, size) = found.next()?;
        (found.next().is_none() && part.within(field, size)).then_some(field)
    }

    /// What the `size` bytes at `offset` are. Stops where several things can be there. `None`: nothing is known of them.
    pub(crate) fn inside(&self, of: TypeId, offset: u64, size: u64) -> Option<Inside> {
        let mut path = String::new();
        let mut element = None;
        let mut slice = false;
        let mut part = Part { offset, size };
        let mut id = of;
        for _ in 0..MAX_DEPTH {
            let (at, one) = self.plain(id)?;
            let whole = self.size(Some(at))?;
            if size == 0 || part.offset.checked_add(size)? > whole {
                return None;
            }
            let is_whole = part.offset == 0 && size == whole;
            // What is known up to here, and how far in it the part is.
            let known = |path: String, element| {
                if is_whole {
                    return Some(Inside { path, of: Some(at), element, slice });
                }
                let path = format!("{path}+0x{:x}", part.offset);
                (!path.starts_with('+')).then_some(Inside { path, of: None, element: None, slice: false })
            };
            match &one.kind {
                TypeKind::Fields { word, fields } => {
                    let only = self.only(fields);
                    if is_whole && (only.is_none() || *word != "struct") {
                        return known(path, element);
                    }
                    let Some(field) = self.field_at(word, fields, part) else {
                        if let Some(names) = self.several(word, fields, part) {
                            return Some(Inside { path: path + &names, of: None, element: None, slice: false });
                        }
                        return known(path, element);
                    };
                    element = element_of(one.name.raw()).or(element);
                    slice |= is_slice(&one.name);
                    // The layers of a library around one thing say nothing.
                    if only.is_none() || !is_of_library(one.name.raw()) {
                        path.push('.');
                        path.push_str(if field.name.is_empty() { "-" } else { &field.name });
                    }
                    part = part.after(field.offset);
                    id = field.of?;
                }
                TypeKind::Array { of, counts } => {
                    if is_whole {
                        return known(path, element);
                    }
                    let Some(one) = self.size(*of).filter(|&one| one > 0) else { return known(path, element) };
                    let mut index = part.offset / one;
                    let rest = part.offset % one;
                    if rest.saturating_add(size) > one {
                        if rest == 0 && size.is_multiple_of(one) && counts.len() == 1 {
                            let path = format!("{path}[{index}..{}]", index.saturating_add(size / one));
                            return Some(Inside { path, of: None, element: None, slice: false });
                        }
                        return known(path, element);
                    }
                    let mut indexes = Vec::new();
                    for count in counts.iter().skip(1).rev() {
                        let count = count.filter(|&count| count > 0)?;
                        indexes.push(index % count);
                        index /= count;
                    }
                    indexes.push(index);
                    indexes.iter().rev().for_each(|index| path.push_str(&format!("[{index}]")));
                    part = Part { offset: rest, size };
                    id = (*of)?;
                }
                TypeKind::Alias(_) | TypeKind::Plain | TypeKind::Pointer(_) | TypeKind::Values(_) => {
                    // The low part of a number is still that number.
                    if part.offset == 0 {
                        return Some(Inside { path, of: is_whole.then_some(at), element, slice });
                    }
                    return known(path, element);
                }
            }
        }
        None
    }

    /// The fields that the part has in it, all of them whole: `.{x, y}`.
    fn several(&self, word: &str, fields: &[Field], part: Part) -> Option<String> {
        if word != "struct" {
            return None;
        }
        let mut found: Vec<(&Field, u64)> =
            self.parts(fields).filter(|&(field, size)| part.overlaps(field, size)).collect();
        found.sort_by_key(|(field, _)| field.offset);
        let ((first, _), (last, size)) = (found.first()?, found.last()?);
        let is_whole =
            first.offset == part.offset && last.offset.saturating_add(*size) <= part.offset.saturating_add(part.size);
        let names: Vec<&str> = found.iter().map(|(field, _)| field.name.as_str()).collect();
        let names = if names.len() > 3 { format!("{}..{}", first.name, last.name) } else { names.join(", ") };
        is_whole.then(|| format!(".{{{names}}}"))
    }

    /// The field that starts at the offset, the outermost one, for a place whose size is not known.
    pub(crate) fn field_from(&self, of: TypeId, offset: u64) -> Option<String> {
        let mut path = String::new();
        let mut part = Part { offset, size: 1 };
        let mut id = of;
        for _ in 0..MAX_DEPTH {
            let (at, one) = self.plain(id)?;
            if part.offset >= self.size(Some(at))? {
                return None;
            }
            if part.offset == 0 && !path.is_empty() {
                return Some(path);
            }
            match &one.kind {
                TypeKind::Fields { word, fields } => {
                    let field = self.field_at(word, fields, part)?;
                    if self.only(fields).is_none() || !is_of_library(one.name.raw()) {
                        path.push('.');
                        path.push_str(&field.name);
                    }
                    part = part.after(field.offset);
                    id = field.of?;
                }
                TypeKind::Array { of, counts } if counts.len() == 1 => {
                    let one = self.size(*of).filter(|&one| one > 0)?;
                    path.push_str(&format!("[{}]", part.offset / one));
                    part.offset %= one;
                    id = (*of)?;
                }
                _ => return None,
            }
        }
        None
    }

    /// The array in the type that the offset is in and whose elements the scale of an index fits: the path to it, the type
    /// of an element and the offset in that.
    pub(crate) fn array_at(&self, of: TypeId, offset: u64, scale: u64) -> Option<(String, TypeId, u64)> {
        let mut path = String::new();
        let mut part = Part { offset, size: 1 };
        let mut id = of;
        // `next[index - 1]` starts in the array before it.
        let mut alone = true;
        for _ in 0..MAX_DEPTH {
            let (_, one) = self.plain(id)?;
            match &one.kind {
                TypeKind::Fields { word, fields } => {
                    let field = self.field_at(word, fields, part)?;
                    let next = fields.iter().filter(|next| next.offset > field.offset).min_by_key(|next| next.offset);
                    let next = next.and_then(|next| next.of).and_then(|of| self.plain(of));
                    alone = !next.is_some_and(|(_, next)| matches!(next.kind, TypeKind::Array { .. }));
                    if self.only(fields).is_none() || !is_of_library(one.name.raw()) {
                        path.push('.');
                        path.push_str(&field.name);
                    }
                    part = part.after(field.offset);
                    id = field.of?;
                }
                TypeKind::Array { of, .. } => {
                    let one = self.size(*of).filter(|&one| one > 0)?;
                    let inner = (*of)?;
                    if scale.is_multiple_of(one) {
                        return (alone || part.offset < one).then_some((path, inner, part.offset % one));
                    }
                    // The index is one of an array in the element, and which element is not known.
                    path.push_str("[]");
                    part.offset %= one;
                    id = inner;
                }
                _ => return None,
            }
        }
        None
    }

    /// What a value of the type points to, if it is a pointer, also one in layers that hold nothing else.
    pub(crate) fn pointee(&self, inside: &Inside) -> Option<Pointee> {
        let mut element = inside.element.clone();
        let mut array = inside.slice;
        let mut id = inside.of?;
        for _ in 0..MAX_DEPTH {
            let (_, one) = self.plain(id)?;
            match &one.kind {
                TypeKind::Pointer(of) => {
                    let of = (*of)?;
                    let bytes = matches!(self.plain(of), Some((_, Type { kind: TypeKind::Plain, size: Some(1), .. })));
                    return match element {
                        Some(name) if bytes => Some(Pointee { of: self.named(&name)?, array: true }),
                        _ => Some(Pointee { of, array }),
                    };
                }
                TypeKind::Fields { word: "struct", fields } => {
                    element = element_of(one.name.raw()).or(element);
                    id = self.only(fields)?.of?;
                }
                TypeKind::Fields { word: "enum", fields } => {
                    // `Option` of a pointer: the one form that has data.
                    let size = self.size(Some(id))?;
                    let mut forms = self.parts(fields).filter(|(field, _)| {
                        field.name != "tag" && self.has_data(field.of, Part { offset: 0, size }, 0)
                    });
                    let (form, _) = forms.next()?;
                    if form.offset != 0 || forms.next().is_some() {
                        return None;
                    }
                    id = form.of?;
                }
                _ => return None,
            }
            array |= element.is_some();
        }
        None
    }

    fn named(&self, name: &str) -> Option<TypeId> {
        let by_name = self.by_name.get_or_init(|| {
            let mut by_name = HashMap::new();
            for (at, one) in self.list.iter().enumerate() {
                if !one.name.is_empty() && one.size.is_some_and(|size| size > 0) {
                    by_name.entry(one.name.raw().to_owned()).or_insert(at);
                }
            }
            by_name
        });
        by_name.get(name).copied()
    }

    /// Whether the type has fields, and so a name that says more than that of a number.
    pub(crate) fn has_fields(&self, id: TypeId) -> bool {
        self.plain(id).is_some_and(|(_, one)| matches!(one.kind, TypeKind::Fields { .. }))
    }
}

/// A reference to several values, or what goes through them. A PDB writes `ref$<slice2$<u8> >` for `&[u8]`.
fn is_slice(name: &Name) -> bool {
    ["&", "ref$<", "ref_mut$<", "core::slice::iter::Iter"].iter().any(|start| name.raw().starts_with(start))
}

/// The name is as in the debug information. A PDB puts that of an `enum` in `enum2$<..>`.
pub(super) fn is_of_library(name: &str) -> bool {
    let name = name.strip_prefix("enum2$<").unwrap_or(name);
    ["core::", "alloc::", "std::"].iter().any(|prefix| name.starts_with(prefix))
}

/// WHY: a `Vec` keeps a pointer to bytes in a type that is the same for every element, and only the type around that one
/// names the element.
fn element_of(name: &str) -> Option<String> {
    let arguments = name.strip_prefix("alloc::raw_vec::RawVec<")?;
    let mut depth = 0_u32;
    let mut before = ' ';
    let end = arguments.find(|c: char| {
        let ends = depth == 0 && (c == ',' || (c == '>' && before != '-'));
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' if before == '-' => {}
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        before = c;
        ends
    })?;
    arguments.get(..end).map(|name| name.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_as_a_pdb_has_them() {
        assert!(is_of_library("enum2$<core::option::Option<app::Item> >") && is_of_library("alloc::vec::Vec<u8>"));
        assert!(!is_of_library("enum2$<app::Kind>"));
        assert!(is_slice(&"ref$<slice2$<u8> >".into()) && is_slice(&"&[u8]".into()));
        let of = "alloc::raw_vec::RawVec<enum2$<core::option::Option<u8> >,alloc::alloc::Global>";
        assert_eq!(element_of(of).as_deref(), Some("enum2$<core::option::Option<u8> >"));
    }

    fn kind(name: &str, size: u64, kind: TypeKind) -> Type {
        Type { name: name.into(), size: Some(size), kind }
    }

    fn fields(word: &'static str, fields: &[(&str, u64, TypeId)]) -> TypeKind {
        let fields = fields.iter().map(|&(name, offset, of)| Field::new(name.to_owned(), offset, Some(of))).collect();
        TypeKind::Fields { word, fields }
    }

    fn types() -> Types {
        let array = |of, count| TypeKind::Array { of: Some(of), counts: vec![Some(count)] };
        Types {
            list: vec![
                kind("u32", 4, TypeKind::Plain),
                kind("At", 8, fields("struct", &[("x", 0, 0), ("y", 4, 0)])),
                kind("", 32, array(1, 4)),
                kind("Item", 40, fields("struct", &[("id", 0, 0), ("kind", 4, 0), ("path", 8, 2)])),
                kind("core::num::NonZero", 4, fields("struct", &[("__0", 0, 0)])),
                kind("Key", 4, fields("struct", &[("__0", 0, 4)])),
                kind("Shape", 8, fields("enum", &[("tag", 0, 0), ("Round", 0, 7), ("Flat", 0, 8)])),
                kind("Shape::Round", 8, fields("struct", &[("r", 4, 0)])),
                kind("Shape::Flat", 8, fields("struct", &[("w", 4, 0)])),
                kind("", 8, TypeKind::Pointer(Some(3))),
                kind("Option<&Item>", 8, fields("enum", &[("None", 0, 11), ("Some", 0, 12)])),
                kind("None", 8, fields("struct", &[])),
                kind("Some", 8, fields("struct", &[("__0", 0, 9)])),
            ],
            ..Types::default()
        }
    }

    fn path(of: TypeId, offset: u64, size: u64) -> Option<String> {
        types().inside(of, offset, size).map(|inside| inside.path)
    }

    #[test]
    fn paths_lead_to_the_innermost_field() {
        let some = |text: &str| Some(text.to_owned());
        assert_eq!(path(3, 0, 4), some(".id"));
        assert_eq!(path(3, 20, 4), some(".path[1].y"));
        assert_eq!(path(3, 16, 8), some(".path[1]"));
        assert_eq!(path(3, 8, 16), some(".path[0..2]"));
        assert_eq!(path(3, 0, 8), some(".{id, kind}"));
        assert_eq!(path(3, 0, 40), some(""));
        // A part of a number that does not start where it does.
        assert_eq!(path(3, 5, 1), some(".kind+0x1"));
        // Past the end, and nothing at all.
        assert_eq!(path(3, 38, 4), None);
        assert_eq!(path(3, u64::MAX, 4), None);
        assert_eq!(path(3, 0, 0), None);
        assert_eq!(path(99, 0, 4), None);
    }

    #[test]
    fn a_layer_of_a_library_is_left_out() {
        assert_eq!(path(5, 0, 4), Some(".__0".to_owned()));
    }

    #[test]
    fn the_forms_of_an_enum_share_their_place() {
        assert_eq!(path(6, 0, 4), Some(".tag".to_owned()));
        // The radius or the width.
        assert_eq!(path(6, 4, 4), None);
    }

    #[test]
    fn what_a_pointer_in_an_option_points_to() {
        let types = types();
        let whole = types.inside(10, 0, 8).unwrap();
        assert_eq!(types.pointee(&whole), Some(Pointee { of: 3, array: false }));
    }

    #[test]
    fn the_field_at_an_offset_without_a_size() {
        let types = types();
        assert_eq!(types.field_from(3, 16).as_deref(), Some(".path[1]"));
        assert_eq!(types.field_from(3, 4).as_deref(), Some(".kind"));
        assert_eq!(types.field_from(3, 40), None);
    }

    #[test]
    fn the_element_of_a_vec() {
        let of = |name| element_of(name);
        assert_eq!(of("alloc::raw_vec::RawVec<app::Item,alloc::alloc::Global>").as_deref(), Some("app::Item"));
        assert_eq!(of("alloc::raw_vec::RawVec<(u8, fn() -> u8), A>").as_deref(), Some("(u8, fn() -> u8)"));
        assert_eq!(of("alloc::raw_vec::RawVec<Unclosed"), None);
        assert_eq!(of("app::RawVec<u8, A>"), None);
    }

    #[test]
    fn types_in_a_circle_end() {
        let types = Types {
            list: vec![
                kind("Loop", 8, fields("struct", &[("again", 0, 0)])),
                kind("Alias", 8, TypeKind::Alias(Some(1))),
                kind("Union", 8, fields("union", &[("a", 0, 2), ("b", 0, 2)])),
                kind("", 8, TypeKind::Array { of: Some(3), counts: vec![Some(0), Some(0)] }),
                kind("", 8, TypeKind::Pointer(Some(4))),
            ],
            ..Types::default()
        };
        for of in 0..types.list.len() {
            for (offset, size) in [(0, 8), (0, 4), (4, 4), (7, 8)] {
                if let Some(inside) = types.inside(of, offset, size) {
                    types.pointee(&inside);
                }
                types.field_from(of, offset);
                types.array_at(of, offset, size);
            }
        }
    }
}
