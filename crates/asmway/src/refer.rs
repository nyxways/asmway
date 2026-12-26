//! The commands that go from a name to where it is defined and used, in one or more files.

use std::fs;
use std::path::Path;

use asmway_core::index::{self, Index, Kind, Limits, Sought, Source};
use asmway_core::types::{Types, is_field, seek_field};

use crate::args::Args;
use crate::files::{Build, not_found, read, unread, which, with_legend};

/// Lines that are shown without `--all`.
const SHOWN: usize = 100;
/// The most callers or callees of a tree.
const ROWS: usize = 500;

/// The files of a command and the name after them.
struct Asked<'a> {
    args: &'a Args,
    paths: Vec<String>,
    builds: Vec<Build>,
    name: String,
}

impl<'a> Asked<'a> {
    fn read(args: &'a Args) -> Result<Self, String> {
        let Some((name, given)) = args.plain.split_last().filter(|(_, given)| !given.is_empty()) else {
            return Err(which(args, "name"));
        };
        let mut paths = Vec::new();
        let mut builds = Vec::new();
        for path in given.iter().map(|path| expand(path)).collect::<Result<Vec<_>, _>>()?.concat() {
            if let Some(build) = read(&path)? {
                paths.push(path);
                builds.push(build);
            }
        }
        if builds.is_empty() {
            return Err(format!("{}: no functions", given.join(", ")));
        }
        Ok(Self { paths, name: renamed(&builds, name), builds, args })
    }

    fn sources(&self) -> Vec<Source<'_>> {
        self.paths
            .iter()
            .zip(&self.builds)
            .map(|(name, build)| Source { name, image: &build.image, lines: &build.lines })
            .collect()
    }

    fn index(&self) -> Index<'_> {
        Index::new(self.sources())
    }

    /// The uses of a field, where the name is one and nothing else has it.
    fn field(&self) -> Result<Option<String>, String> {
        if !is_field(&self.name) {
            return Ok(None);
        }
        let index = Index::of_names(self.sources());
        if index.seek(&self.name).is_ok() {
            return Ok(None);
        }
        let types: Vec<Types> = self.builds.iter().map(Build::types).collect();
        let Some(found) = seek_field(&types, &self.name) else { return Ok(None) };
        let (name, wanted) = found?;
        let uses = index.field_uses(name, &types, &wanted);
        Ok(Some(if self.args.has("--json") {
            index::field_references_json(&index, &uses)
        } else {
            self.legend(index::field_references(&index, &uses, self.limit()))
        }))
    }

    fn seek(&self, index: &Index<'_>, name: &str) -> Result<Sought, String> {
        index.seek(name).map_err(|error| self.not_found(index, name, error))
    }

    /// The error with what could be meant, where nothing has the name.
    fn not_found(&self, index: &Index<'_>, name: &str, error: String) -> String {
        if name.starts_with("0x") || !index.find(name).is_empty() {
            return error;
        }
        let path = self.paths.first().map_or("", String::as_str);
        let names = index.symbols.iter().map(|symbol| symbol.name.as_str());
        not_found(&error, name, names, path, self.builds.iter().map(|build| &build.image))
    }

    /// The answer with what the user gave the places in it.
    fn legend(&self, text: String) -> String {
        with_legend(text, &self.builds)
    }

    /// Those of each file when one of the symbols is a variable, and else none.
    fn types(&self, index: &Index<'_>, symbols: &[usize]) -> Vec<Types> {
        let is_variable = |at: &usize| index.symbols.get(*at).is_some_and(|symbol| symbol.kind == Kind::Variable);
        if symbols.iter().any(is_variable) { self.builds.iter().map(Build::types).collect() } else { Vec::new() }
    }

    fn limit(&self) -> Option<usize> {
        (!self.args.has("--all")).then_some(SHOWN)
    }
}

/// The files that a path with a `*` in its last part means, by name. The shells of Windows leave this to the program.
fn expand(path: &str) -> Result<Vec<String>, String> {
    let (folder, pattern) = path.rfind(['/', '\\']).map_or(("", path), |at| path.split_at(at + 1));
    if !pattern.contains('*') {
        return Ok(vec![path.to_owned()]);
    }
    let entries =
        fs::read_dir(if folder.is_empty() { "." } else { folder }).map_err(|e| unread(Path::new(folder), &e))?;
    let names = entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    let mut found: Vec<String> =
        names.filter(|name| index::is_like(name, pattern)).map(|name| format!("{folder}{name}")).collect();
    found.sort_unstable();
    if found.is_empty() { Err(format!("{path}: no such file")) } else { Ok(found) }
}

fn renamed(builds: &[Build], name: &str) -> String {
    builds.iter().find_map(|build| build.renamed(name)).unwrap_or_else(|| name.to_owned())
}

pub(crate) fn find(args: &Args) -> Result<String, String> {
    let asked = Asked::read(args)?;
    let index = asked.index();
    let found = index.find(&asked.name);
    if asked.args.has("--json") {
        return Ok(index::definitions_json(&index, &found, &[]));
    }
    if found.is_empty() {
        return Err(asked.not_found(&index, &asked.name, format!("nothing has {} in its name", asked.name)));
    }
    Ok(asked.legend(index::definitions(&index, &found, &[], asked.limit())))
}

pub(crate) fn def(args: &Args) -> Result<String, String> {
    let asked = Asked::read(args)?;
    let index = asked.index();
    let symbols = asked.seek(&index, &asked.name)?.symbols;
    if symbols.is_empty() {
        return Err(format!("{} is in no function and no variable", asked.name));
    }
    let types = asked.types(&index, &symbols);
    if asked.args.has("--json") {
        return Ok(index::definitions_json(&index, &symbols, &types));
    }
    Ok(asked.legend(index::definitions(&index, &symbols, &types, None)))
}

pub(crate) fn refs(args: &Args) -> Result<String, String> {
    let asked = Asked::read(args)?;
    if let Some(answer) = asked.field()? {
        return Ok(answer);
    }
    let index = asked.index();
    let sought = asked.seek(&index, &asked.name)?;
    let types = asked.types(&index, &sought.symbols);
    if asked.args.has("--json") {
        return Ok(index::references_json(&index, &sought, &types));
    }
    Ok(asked.legend(index::references(&index, &sought, &types, asked.limit())))
}

pub(crate) fn calls(args: &Args) -> Result<String, String> {
    let steps = |option: &str| {
        let number = |text: &str| text.parse().map_err(|_| format!("{option} needs a number, not {text}"));
        args.value(option).map(number).transpose()
    };
    let (up, down) = (steps("--up")?, steps("--down")?);
    if args.value("--to").is_some() && (up.is_some() || down.is_some()) {
        return Err("--to goes without --up and --down".to_owned());
    }
    // Without a wish, one step each way.
    let (up, down) = if up.is_none() && down.is_none() { (Some(1), Some(1)) } else { (up, down) };
    let asked = Asked::read(args)?;
    let index = asked.index();
    let symbols = asked.seek(&index, &asked.name)?.symbols;
    let (chart, json) = (asked.args.has("--chart"), asked.args.has("--json"));
    if let Some(to) = asked.args.value("--to") {
        let path = index.path(&symbols, &asked.seek(&index, &renamed(&asked.builds, to))?.symbols);
        return Ok(match () {
            () if json => index::path_json(&index, &path),
            () if chart && !path.steps.is_empty() => asked.legend(index::path_chart(&index, &path)),
            () => asked.legend(index::path(&index, &path)),
        });
    }
    let trees = index.trees(&symbols, Limits { up, down, rows: ROWS });
    Ok(match () {
        () if json => index::tree_json(&index, &trees),
        () if chart => asked.legend(index::tree_chart(&index, &trees)),
        () => asked.legend(index::tree(&index, &trees)),
    })
}
