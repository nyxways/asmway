//! From the name of a field to the places in types that have it.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::path::{MAX_DEPTH, Part, is_of_library};
use super::{Field, Type, TypeId, TypeKind, Types};
use crate::{names, parallel};

/// The most names that a message lists.
const LISTED: usize = 10;

/// A field of a type, or one in it: `items.len`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    /// The type can be there several times.
    pub(crate) types: BTreeSet<TypeId>,
    pub(crate) path: Vec<String>,
}

/// From types to those that have them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Ways {
    /// The types with a name, or with the name as an argument.
    named: HashMap<String, Vec<TypeId>>,
    /// The types that have a type in them or point to it.
    users: HashMap<TypeId, Vec<TypeId>>,
}

/// The type and the fields in a text such as `app::Store.items.len`.
fn split(text: &str) -> Option<(&str, Vec<String>)> {
    let mut depth = 0_u32;
    let dot = text.find(|c: char| {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        c == '.' && depth == 0
    })?;
    let (of, path) = (text.get(..dot)?, text.get(dot + 1..)?);
    let path: Vec<String> = path.split('.').map(str::to_owned).collect();
    (!of.is_empty() && path.iter().all(|name| !name.is_empty())).then_some((of, path))
}

/// Whether the text has the form of a field.
#[must_use]
pub fn is_field(text: &str) -> bool {
    split(text).is_some()
}

/// The one field that the text means, by its whole name and for each of `all`. The name of the type can be a part of it.
/// `None`: no type has the name.
///
/// # Errors
/// Which types or which fields there are instead.
#[must_use]
pub fn seek_field(all: &[Types], text: &str) -> Option<Result<(String, Vec<Wanted>), String>> {
    let (text, path) = split(text)?;
    let end = format!("::{text}");
    // The better a name fits, the lower its number.
    let fits = |types: &Types, at: TypeId| {
        let one = types.list.get(at).filter(|one| !one.name.is_empty())?;
        let (_, plain) = types.plain(at)?;
        let TypeKind::Fields { fields, .. } = &plain.kind else { return None };
        let fit = match &*one.name {
            _ if fields.is_empty() => return None,
            name if name == text || one.name.raw() == text => 0,
            name if name.ends_with(&end) => 1,
            name if name.contains(text) => 2,
            _ => return None,
        };
        Some((fit, one.name.to_string(), at))
    };
    let found: Vec<Vec<(u8, String, TypeId)>> = all
        .iter()
        .map(|types| parallel::map(types.list.len(), |at| fits(types, at)).into_iter().flatten().collect())
        .collect();
    let best = found.iter().flatten().map(|one| one.0).min()?;
    let known: BTreeSet<&str> = found.iter().flatten().filter(|one| one.0 == best).map(|one| one.1.as_str()).collect();
    let (Some(&name), 1) = (known.first(), known.len()) else {
        let list: Vec<&str> = known.iter().copied().take(LISTED).collect();
        let count = known.len();
        return Some(Err(format!(
            "{count} types have {text} in their name, give the whole name of one\n  {}",
            list.join("\n  ")
        )));
    };
    let named = |of: &[(u8, String, TypeId)]| -> Vec<TypeId> {
        of.iter().filter(|one| one.1 == name).map(|one| one.2).collect()
    };
    let wanted: Vec<Wanted> = all
        .iter()
        .zip(&found)
        .map(|(types, found)| {
            let has = |&at: &TypeId| types.follow(at, &path, 0).is_some();
            let ids = named(found).into_iter().filter(has).filter_map(|at| Some(types.plain(at)?.0));
            Wanted { types: ids.collect(), path: path.clone() }
        })
        .collect();
    if wanted.iter().any(|wanted| !wanted.types.is_empty()) {
        return Some(Ok((format!("{name}.{}", path.join(".")), wanted)));
    }
    let (types, at) = all.iter().zip(&found).find_map(|(types, found)| Some((types, *named(found).first()?)))?;
    Some(Err(types.no_field(name, at, &path)))
}

impl Types {
    /// Whether a field is one that paths leave out: a layer of a library around one thing.
    fn is_layer(&self, one: &Type, fields: &[Field]) -> bool {
        self.only(fields).is_some() && is_of_library(one.name.raw())
    }

    /// The type of the field.
    fn follow(&self, id: TypeId, path: &[String], depth: usize) -> Option<Option<TypeId>> {
        let Some((name, rest)) = path.split_first() else { return Some(Some(id)) };
        let (_, one) = self.plain(id).filter(|_| depth < MAX_DEPTH)?;
        match &one.kind {
            TypeKind::Fields { fields, .. } => {
                let of = |field: &Field| match (rest, field.of) {
                    ([], of) => Some(of),
                    (_, of) => self.follow(of?, rest, depth + 1),
                };
                let own = fields.iter().filter(|field| field.name == *name).find_map(of);
                own.or_else(|| {
                    let layer = self.only(fields).filter(|_| self.is_layer(one, fields))?;
                    self.follow(layer.of?, path, depth + 1)
                })
            }
            TypeKind::Array { of, .. } => self.follow((*of)?, path, depth + 1),
            _ => None,
        }
    }

    fn no_field(&self, name: &str, id: TypeId, path: &[String]) -> String {
        // As far as there are such fields.
        let last = (0..path.len()).rev().find_map(|count| {
            let (before, after) = path.split_at(count);
            Some((before, after, self.follow(id, before, 0)??))
        });
        let Some((before, after, mut at)) = last else { return format!("{name} has no such field") };
        let shown = [&[name.to_owned()], before].concat().join(".");
        let missing = after.join(".");
        for _ in 0..MAX_DEPTH {
            let Some((_, one)) = self.plain(at) else { break };
            match &one.kind {
                TypeKind::Pointer(Some(of)) if self.has_fields(*of) => {
                    return format!("{shown} is a pointer, ask for\n  {}.{missing}", self.name(Some(*of)));
                }
                TypeKind::Array { of: Some(of), .. } => at = *of,
                TypeKind::Fields { fields, .. } => {
                    if let Some(layer) = self.only(fields).filter(|_| self.is_layer(one, fields)).and_then(|f| f.of) {
                        at = layer;
                        continue;
                    }
                    let known = || fields.iter().map(|field| field.name.as_str());
                    let close = names::similar(after.first().map_or("", String::as_str), known());
                    if !close.is_empty() {
                        return format!("{shown} has no field {missing}, did you mean\n  {}", close.join("\n  "));
                    }
                    let list: Vec<&str> = known().take(LISTED).collect();
                    return format!("{shown} has no field {missing}, it has\n  {}", list.join("\n  "));
                }
                _ => break,
            }
        }
        format!("{shown} has no fields")
    }

    /// Whether `size` bytes at `offset` in the type have a part of the field in them. Where several things can be there,
    /// they do not.
    pub(crate) fn reaches(&self, of: TypeId, offset: u64, size: u64, wanted: &Wanted) -> bool {
        self.within(of, Part { offset, size }, wanted, 0)
    }

    fn within(&self, id: TypeId, part: Part, wanted: &Wanted, depth: usize) -> bool {
        let Some((at, _)) = self.plain(id).filter(|_| depth < MAX_DEPTH) else { return false };
        wanted.types.contains(&at) && self.along(at, part, &wanted.path, depth)
            || self.inner(at, part).any(|(_, of, part)| self.within(of, part, wanted, depth + 1))
    }

    /// Whether the part has some of the field in it that the path leads to from this type.
    fn along(&self, id: TypeId, part: Part, path: &[String], depth: usize) -> bool {
        let (Some((name, rest)), Some((at, one))) = (path.split_first(), self.plain(id)) else { return false };
        if depth >= MAX_DEPTH {
            return false;
        }
        let layer = matches!(&one.kind, TypeKind::Fields { fields, .. } if self.is_layer(one, fields));
        self.inner(at, part).any(|(field, of, part)| match field {
            Some(field) if field == name => rest.is_empty() || self.along(of, part, rest, depth + 1),
            Some(_) if !layer => false,
            _ => self.along(of, part, path, depth + 1),
        })
    }

    /// Each field of a `struct` that `size` bytes at `offset` in the type have a part of, also in the types inside of it:
    /// the type that has the field, and the field.
    pub(crate) fn touched(&self, of: TypeId, offset: u64, size: u64, found: &mut impl FnMut(TypeId, &Field)) {
        self.touch(of, Part { offset, size }, 0, found);
    }

    fn touch(&self, id: TypeId, part: Part, depth: usize, found: &mut impl FnMut(TypeId, &Field)) {
        let Some((at, one)) = self.plain(id).filter(|_| depth < MAX_DEPTH) else { return };
        if let TypeKind::Fields { word: "struct", fields } = &one.kind {
            self.parts(fields)
                .filter(|&(field, size)| part.overlaps(field, size))
                .for_each(|(field, _)| found(at, field));
        }
        for (_, of, part) in self.inner(at, part) {
            self.touch(of, part, depth + 1, found);
        }
    }

    /// The types through which code can get to those of this name: what has one as a part, points to it or names it as an
    /// argument, and what leads to those.
    pub(crate) fn leading_to(&self, name: &str) -> HashSet<TypeId> {
        let ways = self.ways.get_or_init(|| self.ways());
        let mut work = ways.named.get(name).cloned().unwrap_or_default();
        let mut found = HashSet::new();
        while let Some(at) = work.pop() {
            if found.insert(at) {
                work.extend(ways.users.get(&at).into_iter().flatten());
            }
        }
        found
    }

    /// The types and what code can get to from them: their parts, and what those point to.
    pub(crate) fn behind(&self, types: impl IntoIterator<Item = TypeId>) -> HashSet<TypeId> {
        let mut work: Vec<TypeId> = types.into_iter().collect();
        let mut found = HashSet::new();
        while let Some(at) = work.pop() {
            let Some(one) = self.list.get(at).filter(|_| found.insert(at)) else { continue };
            match &one.kind {
                TypeKind::Alias(of) | TypeKind::Pointer(of) | TypeKind::Array { of, .. } => work.extend(of),
                TypeKind::Fields { fields, .. } => work.extend(fields.iter().filter_map(|field| field.of)),
                TypeKind::Plain | TypeKind::Values(_) => {}
            }
        }
        found
    }

    fn ways(&self) -> Ways {
        let mut ways = Ways::default();
        for (at, one) in self.list.iter().enumerate() {
            let raw = one.name.raw();
            let mut names: BTreeSet<&str> = BTreeSet::from([&*one.name]);
            if raw.contains('<') {
                names.extend(raw.split(['<', '>', ',', '&', '*', '(', ')', ' ']));
            }
            for name in names.into_iter().filter(|name| !name.is_empty()) {
                ways.named.entry(name.to_owned()).or_default().push(at);
            }
            let mut add = |of: Option<TypeId>| of.into_iter().for_each(|of| ways.users.entry(of).or_default().push(at));
            match &one.kind {
                TypeKind::Alias(of) | TypeKind::Pointer(of) | TypeKind::Array { of, .. } => add(*of),
                TypeKind::Fields { fields, .. } => fields.iter().for_each(|field| add(field.of)),
                TypeKind::Plain | TypeKind::Values(_) => {}
            }
        }
        ways
    }

    /// The fields that the part is in or has in it, each with its name, its type and the part of that one. The elements of
    /// an array have no name.
    fn inner(&self, id: TypeId, part: Part) -> impl Iterator<Item = (Option<&String>, TypeId, Part)> {
        let mut inner = Vec::new();
        match self.list.get(id).map(|one| &one.kind) {
            Some(TypeKind::Fields { word: "struct", fields }) => {
                for (field, size) in self.parts(fields).filter(|&(field, size)| part.overlaps(field, size)) {
                    inner.extend(field.of.map(|of| (Some(&field.name), of, part.of_field(field.offset, size))));
                }
            }
            Some(TypeKind::Fields { word, fields }) => {
                let field = self.field_at(word, fields, part);
                inner.extend(field.and_then(|field| Some((Some(&field.name), field.of?, part.after(field.offset)))));
            }
            Some(TypeKind::Array { of: Some(of), .. }) => {
                if let Some(one) = self.size(Some(*of)).filter(|&one| one > 0) {
                    inner.push((None, *of, part.of_element(one)));
                }
            }
            _ => {}
        }
        inner.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NUMBER: TypeId = 0;
    const STORE: TypeId = 2;

    fn types() -> Types {
        let one = |name: &str, size, kind| Type { name: name.into(), size: Some(size), kind };
        let field = |name: &str, offset, of| Field::new(name.to_owned(), offset, Some(of));
        let fields = |word, fields| TypeKind::Fields { word, fields };
        Types {
            list: vec![
                one("u32", 4, TypeKind::Plain),
                one("app::Item", 8, fields("struct", vec![field("id", 0, NUMBER), field("at", 4, NUMBER)])),
                one(
                    "app::Store",
                    40,
                    fields("struct", vec![field("items", 0, 3), field("first", 24, 4), field("cell", 32, 5)]),
                ),
                one("", 24, TypeKind::Array { of: Some(1), counts: vec![Some(3)] }),
                one("", 8, TypeKind::Pointer(Some(1))),
                one("core::cell::Cell<app::Item>", 8, fields("struct", vec![field("value", 0, 1)])),
                one("app::Either", 8, fields("union", vec![field("item", 0, 1), field("number", 0, NUMBER)])),
                one("other::Store", 4, fields("struct", vec![field("x", 0, NUMBER)])),
            ],
            ..Types::default()
        }
    }

    fn sought(text: &str) -> Result<(String, Wanted), String> {
        seek_field(&[types()], text).unwrap().map(|(name, mut wanted)| (name, wanted.remove(0)))
    }

    #[test]
    fn a_text_and_the_field_that_it_means() {
        assert_eq!(sought("app::Store.items.id").unwrap().0, "app::Store.items.id");
        assert_eq!(sought("Item.at").unwrap().0, "app::Item.at");
        // The layer around the item is left out of names, so it need not be given.
        assert!(sought("app::Store.cell.at").is_ok() && sought("app::Store.cell.value.at").is_ok());
        assert_eq!(
            sought("Store.x").unwrap_err(),
            "2 types have Store in their name, give the whole name of one\n  app::Store\n  other::Store"
        );
        assert_eq!(sought("app::Store.itms").unwrap_err(), "app::Store has no field itms, did you mean\n  items");
        assert_eq!(
            sought("app::Store.items.zzz").unwrap_err(),
            "app::Store.items has no field zzz, it has\n  id\n  at"
        );
        assert_eq!(
            sought("app::Store.first.at").unwrap_err(),
            "app::Store.first is a pointer, ask for\n  app::Item.at"
        );
        assert_eq!(sought("app::Item.id.x").unwrap_err(), "app::Item.id has no fields");
        assert_eq!(seek_field(&[types()], "Nothing.x"), None);
        assert!(is_field("Vec<a.b>.len") && !is_field("Vec<a.b>") && !is_field("a.") && !is_field(".text"));
    }

    #[test]
    fn places_that_have_the_field() {
        let types = types();
        let reaches = |text: &str, of, offset, size| types.reaches(of, offset, size, &sought(text).unwrap().1);
        assert!(reaches("app::Item.at", STORE, 12, 4));
        assert!(!reaches("app::Item.at", STORE, 8, 4));
        assert!(reaches("app::Item.at", STORE, 36, 4));
        assert!(reaches("app::Store.cell.at", STORE, 36, 4));
        // More than one field, and more than one element.
        assert!(reaches("app::Item.id", STORE, 0, 16));
        assert!(reaches("app::Store.items", STORE, 16, 16) && reaches("app::Store.first", STORE, 16, 16));
        // The same field of an item that is somewhere else.
        assert!(!reaches("app::Store.items.at", STORE, 36, 4) && !reaches("app::Store.items.at", 1, 4, 4));
        // Where it can be a number too, nobody knows.
        assert!(!reaches("app::Item.id", 6, 0, 4));
        assert!(reaches("app::Item.at", 6, 4, 4));
    }
}
