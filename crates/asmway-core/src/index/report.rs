//! The answers as text, as JSON and as Mermaid.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path as FilePath;

use serde::Serialize;

use super::calls::{Branch, Path, Row, Tree};
use super::field::FieldUses;
use super::query::{Place, Sought};
use super::{Defined, Index, Kind, Symbol, Use, UseKind};
use crate::chart::escape;
use crate::reasons::{is_users, normal};
use crate::types::Types;

/// Raised when a program that reads the JSON would have to change.
const FORMAT: u32 = 1;

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Variable => "variable",
            Self::Outside => "outside",
            Self::Inlined => "inlined",
        }
    }
}

impl UseKind {
    fn word(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Inlined => "inlined",
            Self::Read => "read",
            Self::Write => "write",
            Self::Update => "update",
            Self::Address => "address",
        }
    }
}

impl Index<'_> {
    fn name(&self, symbol: usize) -> &str {
        self.symbols.get(symbol).map_or("", |symbol| symbol.name.as_str())
    }

    /// The function or variable with the offset in it, or the address.
    pub(crate) fn place(&self, file: usize, address: u64) -> String {
        match self.at(file, address) {
            Some((symbol, 0)) => self.name(symbol).to_owned(),
            Some((symbol, offset)) => format!("{}+0x{offset:x}", self.name(symbol)),
            None => format!("0x{address:x}"),
        }
    }

    fn line(&self, file: usize, at: Option<(usize, u32)>) -> Option<(String, u32)> {
        let (at, line) = at.filter(|&(_, line)| line > 0)?;
        Some((self.files.get(file)?.lines.files.get(at)?.replace('\\', "/"), line))
    }

    /// The source line of a use, where code of a library is inlined the one that called it. Data has none.
    fn source(&self, one: &Use) -> Option<(String, u32)> {
        if one.called_at.is_some() {
            return self.line(one.file, one.called_at);
        }
        self.source_at(one.file, one.address)
    }

    pub(super) fn source_at(&self, file: usize, address: u64) -> Option<(String, u32)> {
        let lines = self.files.get(file)?.lines;
        let known = lines.at(address).iter().filter_map(|frame| Some((frame.file?, frame.line)));
        let own = |&(file, _): &(usize, u32)| lines.files.get(file).is_some_and(|file| is_users(&normal(file)));
        self.line(file, known.clone().find(own).or_else(|| known.clone().next()))
    }

    /// The line where the code of a function starts.
    fn start(&self, defined: &Defined) -> Option<(String, u32)> {
        let frame = self.files.get(defined.file)?.lines.at(defined.address).last()?;
        self.line(defined.file, frame.file.map(|file| (file, frame.line)))
    }

    /// The name of the file, when there are several.
    fn file(&self, file: usize) -> Option<String> {
        let name = self.files.get(file).filter(|_| self.files.len() > 1)?.name;
        Some(
            FilePath::new(name).file_name().map_or_else(|| name.to_owned(), |name| name.to_string_lossy().into_owned()),
        )
    }

    /// The uses of what was asked for, in the order of the kinds.
    fn uses_of(&self, sought: &Sought) -> Vec<&Use> {
        let wanted: BTreeSet<usize> = sought.symbols.iter().copied().collect();
        let fits = |one: &&Use| match sought.place {
            None => one.to.is_some_and(|to| wanted.contains(&to)),
            Some(Place::Address(address)) => one.to.is_none() && one.target == address,
            Some(Place::Offset(offset)) => {
                one.kind != UseKind::Inlined
                    && self.at(one.file, one.target).is_some_and(|(to, at)| at == offset && wanted.contains(&to))
            }
        };
        let mut uses: Vec<&Use> = self.uses.iter().filter(fits).collect();
        uses.sort_by_key(|one| one.kind);
        uses
    }

    /// Calls to a target that is not known, when one of them may be to a function that was asked for: its address is taken.
    fn hidden_calls(&self, sought: &Sought, uses: &[&Use]) -> u32 {
        let function = |&at: &usize| self.symbols.get(at).is_some_and(|symbol| symbol.kind == Kind::Function);
        let taken = uses.iter().any(|one| one.kind == UseKind::Address);
        if taken && sought.symbols.iter().any(function) { self.unknown.iter().sum() } else { 0 }
    }

    /// What was asked for, for a heading.
    fn title(&self, sought: &Sought) -> String {
        let name = sought.symbols.first().map(|&at| self.name(at)).unwrap_or_default();
        match sought.place {
            None => name.to_owned(),
            Some(Place::Offset(offset)) => format!("{name}+0x{offset:x}"),
            Some(Place::Address(address)) => format!("0x{address:x}"),
        }
    }
}

pub(super) fn plural(count: usize, what: &str) -> String {
    if count == 1 { format!("1 {what}") } else { format!("{count} {what}s") }
}

/// Columns next to each other. The last one of a row is not filled up, and a wide cell moves only its own row.
pub(super) fn table(rows: &[Vec<String>]) -> String {
    const WIDEST: usize = 48;
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        widths.resize(widths.len().max(row.len()), 0);
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count().min(WIDEST));
        }
    }
    let mut text = String::new();
    for row in rows {
        let cells: Vec<String> = row.iter().zip(&widths).map(|(cell, &width)| format!("{cell:<width$}")).collect();
        text.push_str(cells.join("  ").trim_end());
        text.push('\n');
    }
    text
}

pub(super) fn shown_line(line: Option<(String, u32)>) -> String {
    line.map(|(file, line)| format!("{file}:{line}")).unwrap_or_default()
}

pub(super) fn more(text: &mut String, count: usize) {
    if count > 0 {
        text.push_str(&format!("{count} more; --all shows them\n"));
    }
}

/// Everything that uses what was asked for, at most `limit` lines.
#[must_use]
pub fn references(index: &Index<'_>, sought: &Sought, types: &[Types], limit: Option<usize>) -> String {
    let uses = index.uses_of(sought);
    let limit = limit.unwrap_or(usize::MAX);
    let mut text = format!("{}: {}\n", index.title(sought), plural(uses.len(), "reference"));
    let row = |one: &&Use| {
        let mut kind = one.kind.word().to_owned();
        let inside = index.at(one.file, one.target).map_or(0, |(_, offset)| offset);
        if sought.place.is_none() && one.kind != UseKind::Inlined && inside > 0 {
            kind.push_str(&format!(" +0x{inside:x}"));
            if let Some(field) = field(types, one, inside) {
                kind.push_str(&format!(" {field}"));
            }
        }
        let mut cells = vec![kind, index.place(one.file, one.address)];
        cells.extend(index.file(one.file));
        cells.push(shown_line(index.source(one)));
        cells
    };
    text.push_str(&table(&uses.iter().take(limit).map(row).collect::<Vec<_>>()));
    more(&mut text, uses.len().saturating_sub(limit));
    let hidden = index.hidden_calls(sought, &uses);
    if hidden > 0 {
        let calls = if hidden == 1 { "1 call has".to_owned() } else { format!("{hidden} calls have") };
        text.push_str(&format!("{calls} a target that is not known and may be to it\n"));
    }
    text
}

/// Everything that uses the field, at most `limit` lines.
#[must_use]
pub fn field_references(index: &Index<'_>, field: &FieldUses, limit: Option<usize>) -> String {
    let limit = limit.unwrap_or(usize::MAX);
    let mut text = format!("{}: {}\n", field.name, plural(field.uses.len(), "reference"));
    let row = |(one, name): &(Use, Option<String>)| {
        let mut cells = vec![one.kind.word().to_owned(), index.place(one.file, one.address)];
        cells.push(name.clone().unwrap_or_default());
        cells.extend(index.file(one.file));
        cells.push(shown_line(index.source(one)));
        cells
    };
    text.push_str(&table(&field.uses.iter().take(limit).map(row).collect::<Vec<_>>()));
    more(&mut text, field.uses.len().saturating_sub(limit));
    if field.unknown > 0 {
        let count = plural(field.unknown, "instruction");
        text.push_str(&format!("{count} may be more: the type of what they read or write is not known\n"));
    }
    text
}

/// The field of a variable that is used, by its offset.
fn field(types: &[Types], one: &Use, inside: u64) -> Option<String> {
    let types = types.get(one.file).filter(|_| inside > 0)?;
    let global = types.globals.get(&one.target.checked_sub(inside)?)?;
    types.field_from(global.of?, inside)
}

/// The type of a variable, and where it is declared. `types` are those of each file, or none.
fn described<'t>(types: &'t [Types], symbol: &Symbol, at: &Defined) -> Option<(String, Option<&'t (String, u32)>)> {
    let types = types.get(at.file).filter(|_| symbol.kind == Kind::Variable)?;
    let global = types.globals.get(&at.address)?;
    Some((types.name(global.of), global.source.as_ref()))
}

/// Where each of the symbols is defined, at most `limit` lines. `types` are those of each file, or none.
#[must_use]
pub fn definitions(index: &Index<'_>, symbols: &[usize], types: &[Types], limit: Option<usize>) -> String {
    let mut rows = Vec::new();
    for symbol in symbols.iter().filter_map(|&at| index.symbols.get(at)) {
        if symbol.at.is_empty() {
            let mut cells = vec![symbol.kind.word().to_owned(), String::new(), String::new(), symbol.name.clone()];
            cells.truncate(4);
            rows.push(cells);
        }
        for defined in &symbol.at {
            let size = defined.size.map(|size| plural(usize::try_from(size).unwrap_or(usize::MAX), "byte"));
            let mut cells = vec![
                symbol.kind.word().to_owned(),
                format!("0x{:x}", defined.address),
                size.unwrap_or_default(),
                symbol.name.clone(),
            ];
            let (of, source) = described(types, symbol, defined).unzip();
            cells.extend(of);
            cells.extend(index.file(defined.file));
            cells.push(shown_line(source.flatten().cloned().or_else(|| index.start(defined))));
            rows.push(cells);
        }
    }
    let limit = limit.unwrap_or(usize::MAX);
    let mut text = table(rows.get(..limit).unwrap_or(&rows));
    more(&mut text, rows.len().saturating_sub(limit));
    text
}

fn row_text(index: &Index<'_>, row: &Row) -> String {
    let indent = "  ".repeat(usize::try_from(row.depth).unwrap_or(1));
    let calls = |count: u32| plural(usize::try_from(count).unwrap_or(usize::MAX), "call");
    let Some(symbol) = row.symbol.and_then(|at| index.symbols.get(at)) else {
        return format!("{indent}{} to a target that is not known\n", calls(row.calls));
    };
    let mut words = Vec::new();
    if row.calls > 1 || (row.calls == 1 && row.inlined > 0) {
        words.push(calls(row.calls));
    }
    match row.inlined {
        0 => {}
        1 => words.push("inlined".to_owned()),
        count => words.push(format!("inlined {count} times")),
    }
    if symbol.kind == Kind::Outside {
        words.push("outside".to_owned());
    }
    if row.again {
        words.push(if row.symbol == Some(row.parent) { "itself" } else { "see above" }.to_owned());
    }
    let words = if words.is_empty() { String::new() } else { format!("  {}", words.join(", ")) };
    format!("{indent}{}{words}\n", symbol.name)
}

/// The callers and the callees, as far as `tree` has them.
#[must_use]
pub fn tree(index: &Index<'_>, trees: &[Tree]) -> String {
    let mut text = String::new();
    for tree in trees {
        let Some(root) = index.symbols.get(tree.root) else { continue };
        let address = root.at.first().filter(|_| trees.len() > 1);
        let address = address.map(|at| format!("  0x{:x}", at.address)).unwrap_or_default();
        text.push_str(&format!("{}{address}\n", root.name));
        for (title, branch) in [("called by", &tree.up), ("calls", &tree.down)] {
            let Some(branch) = branch else { continue };
            if branch.rows.is_empty() {
                text.push_str(&format!("{title} nothing known\n"));
                continue;
            }
            text.push_str(&format!("{title}\n"));
            for row in &branch.rows {
                text.push_str(&row_text(index, row));
            }
            if branch.cut {
                text.push_str("there is more; a smaller number of steps shows less\n");
            }
        }
    }
    text
}

/// The calls that lead from one function to another.
#[must_use]
pub fn path(index: &Index<'_>, path: &Path) -> String {
    let steps: Vec<&Use> = path.steps.iter().filter_map(|&at| index.uses.get(at)).collect();
    let Some(first) = steps.first().and_then(|one| one.from) else {
        let mut text = "no known calls lead there\n".to_owned();
        if path.unknown > 0 {
            let calls = plural(usize::try_from(path.unknown).unwrap_or(usize::MAX), "call");
            text.push_str(&format!("{calls} on the way to a target that is not known\n"));
        }
        return text;
    };
    let mut text = format!("{}\n", index.name(first));
    let row = |one: &&Use| {
        let callee = one.to.map(|to| index.name(to)).unwrap_or_default();
        let offset = index.at(one.file, one.address).map_or(0, |(_, offset)| offset);
        vec![format!("calls {callee}"), format!("at +0x{offset:x}"), shown_line(index.source(one))]
    };
    text.push_str(&table(&steps.iter().map(row).collect::<Vec<_>>()));
    text
}

/// Every call on a line of its own, `caller -> callee`, for a search. With debug information, only the calls of functions
/// that have code of the user.
#[must_use]
pub fn calls(index: &Index<'_>) -> String {
    let mut users = BTreeSet::new();
    let mut any_lines = false;
    for (number, file) in index.files.iter().enumerate() {
        any_lines |= !file.lines.ranges.is_empty();
        let own: Vec<bool> = file.lines.files.iter().map(|file| is_users(&normal(file))).collect();
        for range in file.lines.ranges.iter() {
            let is_own = |at: usize| own.get(at).copied().unwrap_or(false);
            if range.frames.iter().filter_map(|frame| frame.file).any(is_own) {
                users.extend(index.at(number, range.address).map(|(symbol, _)| symbol));
            }
        }
    }
    let wanted = |symbol: &usize| !any_lines || users.contains(symbol);
    let mut counts: BTreeMap<(&str, &str), u32> = BTreeMap::new();
    for one in index.uses.iter().filter(|one| one.kind == UseKind::Call) {
        if let (Some(from), Some(to)) = (one.from.filter(wanted), one.to) {
            *counts.entry((index.name(from), index.name(to))).or_default() += 1;
        }
    }
    for (from, &count) in index.unknown.iter().enumerate().filter(|&(from, &count)| count > 0 && wanted(&from)) {
        *counts.entry((index.name(from), "?")).or_default() += count;
    }
    let mut text = String::new();
    for ((from, to), count) in counts {
        let times = if count > 1 { format!("  {count} calls") } else { String::new() };
        text.push_str(&format!("{from} -> {to}{times}\n"));
    }
    text
}

/// A Mermaid flowchart. `starts` stand out.
fn flowchart(index: &Index<'_>, starts: &[usize], edges: &BTreeMap<(usize, Option<usize>), String>) -> String {
    let mut ids: BTreeMap<(Option<usize>, usize), usize> = BTreeMap::new();
    let mut nodes = String::new();
    // A target that is not known is another one for each caller.
    let mut id = |symbol: Option<usize>, caller: usize| {
        let next = ids.len();
        let key = (symbol, if symbol.is_none() { caller } else { 0 });
        *ids.entry(key).or_insert_with(|| {
            let known = symbol.and_then(|at| index.symbols.get(at));
            let label = escape(known.map_or("?", |symbol| symbol.name.as_str()));
            let (open, close) = match known.map(|symbol| symbol.kind) {
                _ if symbol.is_some_and(|at| starts.contains(&at)) => ("([", "])"),
                Some(Kind::Outside) => ("[[", "]]"),
                _ => ("[", "]"),
            };
            nodes.push_str(&format!("  n{next}{open}\"{label}\"{close}\n"));
            next
        })
    };
    let mut lines = String::new();
    for &start in starts {
        id(Some(start), 0);
    }
    for ((from, to), label) in edges {
        let (from, to) = (id(Some(*from), 0), id(*to, *from));
        let label = if label.is_empty() { String::new() } else { format!("|{label}|") };
        lines.push_str(&format!("  n{from} -->{label} n{to}\n"));
    }
    format!("flowchart LR\n{nodes}{lines}")
}

#[must_use]
pub fn tree_chart(index: &Index<'_>, trees: &[Tree]) -> String {
    let mut edges = BTreeMap::new();
    for tree in trees {
        for (up, branch) in [(true, &tree.up), (false, &tree.down)] {
            for row in branch.iter().flat_map(|branch| &branch.rows) {
                let edge = match (up, row.symbol) {
                    (true, Some(caller)) => (caller, Some(row.parent)),
                    (_, callee) => (row.parent, callee),
                };
                let label = match (row.calls, row.inlined) {
                    (0, _) => "inlined".to_owned(),
                    (1, _) => String::new(),
                    (calls, _) => calls.to_string(),
                };
                edges.insert(edge, label);
            }
        }
    }
    flowchart(index, &trees.iter().map(|tree| tree.root).collect::<Vec<_>>(), &edges)
}

#[must_use]
pub fn path_chart(index: &Index<'_>, path: &Path) -> String {
    let steps: Vec<&Use> = path.steps.iter().filter_map(|&at| index.uses.get(at)).collect();
    let start: Vec<usize> = steps.first().and_then(|one| one.from).into_iter().collect();
    let edges = steps.iter().filter_map(|one| Some(((one.from?, one.to), String::new()))).collect();
    flowchart(index, &start, &edges)
}

#[derive(Serialize)]
struct SymbolRow {
    name: String,
    /// Not demangled, for other tools.
    symbol: Option<String>,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<SourceRow>,
}

#[derive(Serialize)]
pub(super) struct SourceRow {
    file: String,
    line: u32,
}

#[derive(Serialize)]
struct UseRow {
    kind: &'static str,
    /// The function or variable that uses it.
    from: Option<String>,
    file: String,
    address: String,
    /// How far into what was asked for.
    offset: u64,
    /// What is there, such as `.name.len`.
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    source: Option<SourceRow>,
}

#[derive(Serialize)]
struct EdgeRow {
    from: String,
    /// `null`: the target is not known.
    to: Option<String>,
    calls: u32,
    inlined: u32,
}

#[derive(Serialize)]
struct StepRow {
    from: Option<String>,
    to: Option<String>,
    address: String,
    source: Option<SourceRow>,
}

#[derive(Serialize)]
struct Document<T> {
    format: u32,
    #[serde(flatten)]
    content: T,
}

pub(super) fn json(content: impl Serialize) -> String {
    // Texts and numbers only, which can always be written.
    serde_json::to_string_pretty(&Document { format: FORMAT, content }).unwrap_or_default() + "\n"
}

pub(super) fn source_row(line: Option<(String, u32)>) -> Option<SourceRow> {
    line.map(|(file, line)| SourceRow { file, line })
}

fn symbol_rows(index: &Index<'_>, symbol: &Symbol, types: &[Types]) -> Vec<SymbolRow> {
    let about = |defined: Option<&Defined>| described(types, symbol, defined?);
    let row = |defined: Option<&Defined>| SymbolRow {
        name: symbol.name.clone(),
        symbol: symbol.raw.clone(),
        kind: symbol.kind.word(),
        file: defined.and_then(|at| index.files.get(at.file)).map(|file| file.name.to_owned()),
        address: defined.map(|at| format!("0x{:x}", at.address)),
        size: defined.and_then(|at| at.size),
        of: about(defined).map(|(of, _)| of),
        source: about(defined)
            .and_then(|(_, source)| source_row(source.cloned()))
            .or_else(|| defined.and_then(|at| source_row(index.start(at)))),
    };
    if symbol.at.is_empty() { vec![row(None)] } else { symbol.at.iter().map(|at| row(Some(at))).collect() }
}

#[must_use]
pub fn definitions_json(index: &Index<'_>, symbols: &[usize], types: &[Types]) -> String {
    #[derive(Serialize)]
    struct Symbols {
        symbols: Vec<SymbolRow>,
    }
    let symbols = symbols.iter().filter_map(|&at| index.symbols.get(at));
    json(Symbols { symbols: symbols.flat_map(|symbol| symbol_rows(index, symbol, types)).collect() })
}

#[must_use]
pub fn references_json(index: &Index<'_>, sought: &Sought, types: &[Types]) -> String {
    #[derive(Serialize)]
    struct References {
        name: String,
        references: Vec<UseRow>,
        /// Calls to a target that is not known and may be this one.
        unknown_calls: u32,
    }
    let uses = index.uses_of(sought);
    let row = |one: &&Use| UseRow {
        kind: one.kind.word(),
        from: one.from.map(|from| index.name(from).to_owned()),
        file: index.files.get(one.file).map(|file| file.name.to_owned()).unwrap_or_default(),
        address: format!("0x{:x}", one.address),
        offset: match one.kind {
            UseKind::Inlined => 0,
            _ => index.at(one.file, one.target).map_or(0, |(_, offset)| offset),
        },
        field: index.at(one.file, one.target).and_then(|(_, inside)| field(types, one, inside)),
        source: source_row(index.source(one)),
    };
    json(References {
        name: index.title(sought),
        unknown_calls: index.hidden_calls(sought, &uses),
        references: uses.iter().map(row).collect(),
    })
}

#[must_use]
pub fn field_references_json(index: &Index<'_>, field: &FieldUses) -> String {
    #[derive(Serialize)]
    struct FieldRow {
        kind: &'static str,
        from: Option<String>,
        file: String,
        address: String,
        /// Such as `store.items.len`.
        used: Option<String>,
        source: Option<SourceRow>,
    }
    #[derive(Serialize)]
    struct References {
        name: String,
        references: Vec<FieldRow>,
        /// Instructions that read or write something whose type is not known.
        unknown_uses: usize,
    }
    let row = |(one, name): &(Use, Option<String>)| FieldRow {
        kind: one.kind.word(),
        from: one.from.map(|from| index.name(from).to_owned()),
        file: index.files.get(one.file).map(|file| file.name.to_owned()).unwrap_or_default(),
        address: format!("0x{:x}", one.address),
        used: name.clone(),
        source: source_row(index.source(one)),
    };
    let references = field.uses.iter().map(row).collect();
    json(References { name: field.name.clone(), references, unknown_uses: field.unknown })
}

#[must_use]
pub fn tree_json(index: &Index<'_>, trees: &[Tree]) -> String {
    #[derive(Serialize)]
    struct Way {
        name: String,
        called_by: Option<Vec<EdgeRow>>,
        calls: Option<Vec<EdgeRow>>,
        /// There are more edges than these.
        cut: bool,
    }
    #[derive(Serialize)]
    struct Trees {
        functions: Vec<Way>,
    }
    let edges = |branch: &Option<Branch>, up: bool| {
        branch.as_ref().map(|branch| {
            let edge = |row: &Row| {
                let other = row.symbol.map(|at| index.name(at).to_owned());
                let own = index.name(row.parent).to_owned();
                let (from, to) = if up { (other.unwrap_or_default(), Some(own)) } else { (own, other) };
                EdgeRow { from, to, calls: row.calls, inlined: row.inlined }
            };
            branch.rows.iter().map(edge).collect()
        })
    };
    let way = |tree: &Tree| Way {
        name: index.name(tree.root).to_owned(),
        called_by: edges(&tree.up, true),
        calls: edges(&tree.down, false),
        cut: [&tree.up, &tree.down].into_iter().flatten().any(|branch| branch.cut),
    };
    json(Trees { functions: trees.iter().map(way).collect() })
}

#[must_use]
pub fn path_json(index: &Index<'_>, path: &Path) -> String {
    #[derive(Serialize)]
    struct Steps {
        path: Vec<StepRow>,
        /// In what can be reached, when there is no path.
        unknown_calls: u32,
    }
    let step = |one: &Use| StepRow {
        from: one.from.map(|at| index.name(at).to_owned()),
        to: one.to.map(|at| index.name(at).to_owned()),
        address: format!("0x{:x}", one.address),
        source: source_row(index.source(one)),
    };
    json(Steps {
        path: path.steps.iter().filter_map(|&at| index.uses.get(at)).map(step).collect(),
        unknown_calls: path.unknown,
    })
}
