//! The types and the variables that debug information describes.

mod name;
mod path;
mod text;

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

pub use name::Name;
pub(crate) use path::{Inside, Pointee};
pub(crate) use text::own_globals;
pub use text::{globals, list, locals, used};

use crate::model::Reg;
use crate::values::Holder;

/// Where a type is in `Types::list`.
pub type TypeId = usize;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Types {
    pub list: Vec<Type>,
    /// By the address of the function. Those of functions that were inlined into it are left out.
    pub locals: BTreeMap<u64, Vec<Local>>,
    /// By address.
    pub globals: BTreeMap<u64, Global>,
    /// Where the type with a name is in `list`. Made at the first question.
    pub(crate) by_name: OnceLock<HashMap<String, TypeId>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Type {
    /// For people. Empty for one that is named after what it is made of.
    pub name: Name,
    pub size: Option<u64>,
    pub kind: TypeKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum TypeKind {
    /// A number, or a type of which only the name is known.
    #[default]
    Plain,
    /// Another name of a type, or that type with a word such as `const`.
    Alias(Option<TypeId>),
    Pointer(Option<TypeId>),
    Array {
        of: Option<TypeId>,
        /// The outer dimension first.
        counts: Vec<Option<u64>>,
    },
    Fields {
        /// `struct`, `union` or `enum`.
        word: &'static str,
        fields: Vec<Field>,
    },
    /// The names of numbers.
    Values(Vec<(String, i128)>),
}

/// A part of a type, or a form that an `enum` of Rust can have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub offset: u64,
    pub of: Option<TypeId>,
    /// The first bit and how many there are, of a part that is no whole bytes.
    pub bits: Option<(u64, u64)>,
    /// The number in `tag` that says that the `enum` has this form.
    pub tag: Option<i128>,
}

impl Field {
    pub(crate) fn new(name: String, offset: u64, of: Option<TypeId>) -> Self {
        Self { name, offset, of, bits: None, tag: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    pub name: String,
    pub of: Option<TypeId>,
    pub parameter: bool,
    /// Empty: the compiler kept it nowhere, or does not say where.
    pub spans: Vec<Span>,
}

/// Where a variable, or a part of it, is while the code from `from` to `to` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub from: u64,
    pub to: u64,
    pub at: At,
    /// How far into the variable this part of it starts.
    pub part: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
    Register(Holder),
    /// In memory, this far from what the register holds.
    Memory(Reg, i64),
    /// In memory, this far from the stack pointer before the call.
    Frame(i64),
    /// In memory at a fixed address.
    Fixed(u64),
    /// Nowhere: it is this number.
    Number(i128),
    /// The same, and the debug information does not say when.
    Sometimes(i128),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Global {
    pub of: Option<TypeId>,
    /// Where it is declared.
    pub source: Option<(String, u32)>,
}

impl Types {
    /// Calls a type with parts and without a name after the first thing that has it: a `typedef`, or a part of a type.
    pub(crate) fn name_unnamed(&mut self) {
        let mut left: Vec<TypeId> = (0..self.list.len()).collect();
        while let Some(at) = left.pop() {
            let Some(one) = self.list.get(at).filter(|one| !one.name.is_empty()) else { continue };
            let parts: Vec<(TypeId, String)> = match &one.kind {
                TypeKind::Alias(of) => {
                    of.and_then(|of| self.unnamed(of)).map(|of| (of, one.name.to_string())).into_iter().collect()
                }
                TypeKind::Fields { fields, .. } => fields
                    .iter()
                    .filter_map(|field| Some((self.unnamed(field.of?)?, format!("{}::{}", one.name, field.name))))
                    .collect(),
                _ => Vec::new(),
            };
            for (of, name) in parts {
                // Two parts can have one type.
                if let Some(part) = self.list.get_mut(of).filter(|part| part.name.is_empty()) {
                    part.name = Name::plain(name);
                    left.push(of);
                }
            }
        }
    }

    /// The type itself or the element of an array, when it has parts and no name.
    fn unnamed(&self, mut of: TypeId) -> Option<TypeId> {
        // An array of them has no name either. Bounded, because damage can make a circle.
        for _ in 0..self.list.len() {
            match self.list.get(of)? {
                Type { kind: TypeKind::Array { of: Some(inner), .. }, .. } => of = *inner,
                one => {
                    let has_parts = matches!(one.kind, TypeKind::Fields { .. } | TypeKind::Values(_));
                    return (has_parts && one.name.is_empty()).then_some(of);
                }
            }
        }
        None
    }

    /// Adds those of the next object of an archive.
    pub(crate) fn add(&mut self, more: Self) {
        self.by_name = OnceLock::new();
        let first = self.list.len();
        let moved = |of: &mut Option<TypeId>| *of = of.map(|of| of + first);
        self.list.extend(more.list.into_iter().map(|mut one| {
            match &mut one.kind {
                TypeKind::Plain | TypeKind::Values(_) => {}
                TypeKind::Alias(of) | TypeKind::Pointer(of) | TypeKind::Array { of, .. } => moved(of),
                TypeKind::Fields { fields, .. } => fields.iter_mut().for_each(|field| moved(&mut field.of)),
            }
            one
        }));
        for (address, mut locals) in more.locals {
            locals.iter_mut().for_each(|local| moved(&mut local.of));
            self.locals.insert(address, locals);
        }
        for (address, mut global) in more.globals {
            moved(&mut global.of);
            self.globals.insert(address, global);
        }
    }
}
