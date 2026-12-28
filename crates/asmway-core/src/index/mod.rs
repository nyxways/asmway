//! Who defines, calls, reads and writes what, across the functions of one or more files.

mod calls;
mod field;
mod query;
mod report;
mod results;
mod unused;
mod unused_bytecode;
mod unused_report;
mod unused_wasm;
mod uses;

use std::collections::HashMap;

pub(crate) use uses::target;

pub use calls::{Limits, Path, Tree};
pub use field::FieldUses;
pub use query::{Place, Sought, is_like};
pub use report::{calls, definitions, definitions_json, path, path_chart, path_json, references, references_json};
pub use report::{field_references, field_references_json};
pub use report::{tree, tree_chart, tree_json};
pub use unused::{Item, Unused};
pub use unused_report::{unused, unused_json};

use crate::model::{Image, Lines};
use crate::{names, parallel};

/// One of the files that are read together.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    /// For people.
    pub name: &'a str,
    pub image: &'a Image,
    pub lines: &'a Lines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Function,
    Variable,
    /// Named by the files, and defined in none of them.
    Outside,
    /// Has no code of its own, only copies in the functions that it was inlined into.
    Inlined,
}

/// What has a name, or is a function without one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub kind: Kind,
    /// As in the file.
    pub raw: Option<String>,
    /// For people. The address of a function without a name.
    pub name: String,
    /// What it is called without the name that the user gave it.
    pub plain: Option<String>,
    /// The compiler can write one function into several objects. Empty for what is outside or inlined.
    pub at: Vec<Defined>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Defined {
    /// Into the files.
    pub file: usize,
    pub address: u64,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum UseKind {
    /// Also one in tail position.
    Call,
    /// A copy of the function is there.
    Inlined,
    Read,
    Write,
    /// Reads and writes in one instruction.
    Update,
    /// The address is taken, or data holds it.
    Address,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub kind: UseKind,
    pub file: usize,
    /// Of the instruction, or of the data that holds the address.
    pub address: u64,
    /// The function or variable that has the address in it, into `Index::symbols`.
    pub from: Option<usize>,
    /// `None`: data without a name.
    pub to: Option<usize>,
    /// The address that is used, in the same file.
    pub target: u64,
    /// Where in the source an inlined function was called, into `Lines::files`.
    pub called_at: Option<(usize, u32)>,
}

pub struct Index<'a> {
    pub files: Vec<Source<'a>>,
    pub symbols: Vec<Symbol>,
    /// Sorted by file and address.
    pub uses: Vec<Use>,
    /// How many calls of each function go through a register or memory to a target that is not known. By symbol.
    pub unknown: Vec<u32>,
    /// By file: the address, the end and the symbol of each function and variable, sorted. One without a size ends where it
    /// starts.
    places: Vec<Vec<(u64, u64, usize)>>,
}

impl<'a> Index<'a> {
    #[must_use]
    pub fn new(files: Vec<Source<'a>>) -> Self {
        let (mut index, mut named) = Self::defined(files);
        uses::collect(&mut index, &mut named);
        index.unknown.resize(index.symbols.len(), 0);
        index
    }

    /// Without the uses, which take the most time.
    #[must_use]
    pub fn of_names(files: Vec<Source<'a>>) -> Self {
        Self::defined(files).0
    }

    fn defined(files: Vec<Source<'a>>) -> (Self, Named) {
        let mut index = Self { files, symbols: Vec::new(), uses: Vec::new(), unknown: Vec::new(), places: Vec::new() };
        let mut named = Named::default();
        for file in 0..index.files.len() {
            index.define(file, &mut named);
        }
        (index, named)
    }

    fn define(&mut self, file: usize, named: &mut Named) {
        let Some(Source { image, .. }) = self.files.get(file).copied() else { return };
        let functions = image.functions.iter().map(|f| (Kind::Function, f.address, Some(f.size), f.name.as_deref()));
        let variables = image.variables.iter().map(|v| (Kind::Variable, v.address, v.size, Some(v.name.as_str())));
        let given = |address: u64| image.given.places.get(&address)?.name.as_ref();
        let all: Vec<_> = functions.chain(variables).collect();
        let shown = parallel::map(all.len(), |at| all.get(at).and_then(|one| one.3).map(names::display));
        let mut places = Vec::new();
        for ((kind, address, size, raw), shown) in all.into_iter().zip(shown) {
            let defined = Defined { file, address, size };
            // Only the names that compilers make mean the same thing wherever they are: two files of C can each have a `static`
            // of one name.
            let same = raw.filter(|raw| is_mangled(raw)).and_then(|raw| named.first(raw));
            let symbol = if let Some((at, same)) = same.and_then(|at| Some((at, self.symbols.get_mut(at)?)))
                && same.kind == kind
            {
                same.at.push(defined);
                if let (None, Some(name)) = (&same.plain, given(address)) {
                    same.plain = Some(std::mem::replace(&mut same.name, name.clone()));
                }
                at
            } else {
                let own = shown.unwrap_or_else(|| format!("0x{address:x}"));
                let (name, plain) = match given(address) {
                    Some(name) => (name.clone(), Some(own)),
                    None => (own, None),
                };
                self.add(named, Symbol { kind, raw: raw.map(str::to_owned), name, plain, at: vec![defined] })
            };
            places.push((address, address.saturating_add(size.unwrap_or(0)), symbol));
        }
        places.sort_unstable();
        self.places.push(places);
        // Data that has a name from the user only.
        let mut own = Vec::new();
        for (&address, label) in &image.given.places {
            if let Some(name) = label.name.clone().filter(|_| self.at(file, address).is_none()) {
                let plain = Some(format!("0x{address:x}"));
                let at = vec![Defined { file, address, size: None }];
                let symbol = Symbol { kind: Kind::Variable, raw: None, name, plain, at };
                own.push((address, address, self.add(named, symbol)));
            }
        }
        if let Some(places) = self.places.last_mut() {
            places.extend(own);
            places.sort_unstable();
        }
    }

    fn add(&mut self, named: &mut Named, symbol: Symbol) -> usize {
        let at = self.symbols.len();
        if let Some(raw) = &symbol.raw {
            named.raw.entry(raw.clone()).or_default().push(at);
        }
        named.shown.entry(symbol.plain.as_ref().unwrap_or(&symbol.name).clone()).or_insert(at);
        self.symbols.push(symbol);
        at
    }

    /// The function or variable that holds the address, and how far in it is.
    #[must_use]
    pub fn at(&self, file: usize, address: u64) -> Option<(usize, u64)> {
        let places = self.places.get(file)?;
        let last = places.partition_point(|&(start, ..)| start <= address).checked_sub(1)?;
        let &(start, end, symbol) = places.get(last)?;
        (address == start || address < end).then_some((symbol, address - start))
    }
}

/// The symbols by name while they are collected.
#[derive(Default)]
struct Named {
    raw: HashMap<String, Vec<usize>>,
    shown: HashMap<String, usize>,
}

impl Named {
    fn first(&self, raw: &str) -> Option<usize> {
        self.raw.get(raw)?.first().copied()
    }
}

fn is_mangled(raw: &str) -> bool {
    ["_R", "_Z", "?"].iter().any(|prefix| raw.starts_with(prefix))
}

#[cfg(test)]
pub(crate) mod tests;
