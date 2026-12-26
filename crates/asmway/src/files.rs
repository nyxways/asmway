//! Built files, with what stands beside them.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use asmway_core::given::{self, Left};
use asmway_core::load::{LoadError, lines, load, types};
use asmway_core::model::{Function, Image, Lines};
use asmway_core::names;
use asmway_core::renames::Renames;
use asmway_core::types::Types;

pub(crate) struct Build {
    pub(crate) image: Image,
    pub(crate) lines: Lines,
    renames: Renames,
    path: PathBuf,
    /// The PDB that belongs to it.
    debug: Option<PathBuf>,
    /// The file with what the user gave the places of the build.
    pub(crate) notes: PathBuf,
}

pub(crate) fn open(path: &str) -> Result<Build, String> {
    read(path)?.ok_or_else(|| format!("{path}: has no functions"))
}

/// `None`: an archive without functions.
pub(crate) fn read(path: &str) -> Result<Option<Build>, String> {
    let path = Path::new(path);
    let shown = path.display();
    let explain = |e| match e {
        LoadError::Format => format!("{shown}: not a PE, COFF, ELF or WebAssembly file, nor an archive of objects"),
        LoadError::NoCode => format!("{shown}: has no functions"),
        LoadError::Machine => format!("{shown}: not x86-64 or AArch64"),
        LoadError::Damaged(what) => format!("{shown}: damaged {what}"),
        LoadError::OtherBuild => format!("{shown}: is of another build"),
    };
    let file = fs::read(path).map_err(|e| format!("{shown}: {e}"))?;
    let debug_path = path.with_extension("pdb");
    let mut debug = if debug_path == path { None } else { fs::read(&debug_path).ok() };
    let mut image = match load(&file, debug.as_deref()) {
        Err(LoadError::OtherBuild) => {
            eprintln!("{}: is of another build, so names may be missing", debug_path.display());
            debug = None;
            load(&file, None)
        }
        Err(LoadError::NoCode) => return Ok(None),
        other => other,
    }
    .map_err(explain)?;
    // Without lines the rest is still true.
    let mut lines = lines(&file, debug.as_deref(), &image).unwrap_or_else(|e| {
        eprintln!("{}, so source lines may be missing", explain(e));
        Lines::default()
    });
    let renames = fs::read(path.with_extension("names")).ok();
    let renames = renames.map(|text| Renames::parse(&String::from_utf8_lossy(&text))).unwrap_or_default();
    renames.apply(&mut image, &mut lines);
    let notes = notes_path(path);
    match fs::read_to_string(&notes) {
        Ok(text) => {
            let left = given::apply(&mut image, &text);
            left_out(&notes, &left);
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => eprintln!("{}: {e}", notes.display()),
    }
    let debug = debug.map(|_| debug_path);
    Ok(Some(Build { image, lines, renames, path: path.to_owned(), debug, notes }))
}

fn notes_path(path: &Path) -> PathBuf {
    path.with_extension("notes")
}

fn left_out(notes: &Path, left: &Left) {
    let notes = notes.display();
    match left.other_build {
        0 => {}
        1 => eprintln!("{notes}: 1 line is of another build and left out"),
        count => eprintln!("{notes}: {count} lines are of another build and left out"),
    }
    if let Some(first) = left.unknown.first() {
        let more = left.unknown.len() - 1;
        let more = if more > 0 { format!(" and {more} more") } else { String::new() };
        eprintln!("{notes}: nothing in the build is called {first}{more}");
    }
}

/// The text of a command, and under it which names in it are the user's.
pub(crate) fn with_legend<'a>(mut text: String, builds: impl IntoIterator<Item = &'a Build>) -> String {
    for build in builds {
        let lines = given::legend(&build.image, &text);
        if !lines.is_empty() {
            let name = build.notes.file_name().unwrap_or_default().to_string_lossy();
            // Mermaid reads a line with `%%` as a comment.
            let (before, mark) = if text.starts_with("flowchart ") { ("", "%% ") } else { ("\n", "") };
            text.push_str(&format!("{before}{mark}from {name}:\n"));
            lines.iter().for_each(|line| text.push_str(&format!("{mark}  {line}\n")));
        }
    }
    text
}

impl Build {
    /// Read only when a command asks for them: they are most of the debug information.
    pub(crate) fn types(&self) -> Types {
        let read = |path: &Path| fs::read(path).map_err(|e| e.to_string());
        let types = read(&self.path).and_then(|file| {
            let debug = self.debug.as_deref().map(read).transpose()?;
            types(&file, debug.as_deref(), &self.image).map_err(|_| "damaged debug information".to_owned())
        });
        types.unwrap_or_else(|e| {
            eprintln!("{}: {e}, so types are missing", self.path.display());
            Types::default()
        })
    }

    /// The name that the user gave a function of this name.
    pub(crate) fn renamed(&self, text: &str) -> Option<String> {
        self.renames.name(text)
    }
}

/// The one function that `text` names: its address, its whole name, raw or for people, or else a part of only one name.
pub(crate) fn function<'a>(build: &'a Build, text: &str) -> Result<&'a Function, String> {
    let image = &build.image;
    if let Some(address) = text.strip_prefix("0x").and_then(|digits| u64::from_str_radix(digits, 16).ok()) {
        let at = image.functions.binary_search_by_key(&address, |f| f.address).ok();
        return at.and_then(|at| image.functions.get(at)).ok_or_else(|| format!("no function starts at {text}"));
    }
    if let Some(function) = image
        .functions
        .iter()
        .find(|f| image.given.places.get(&f.address).is_some_and(|label| label.name.as_deref() == Some(text)))
    {
        return Ok(function);
    }
    let renamed = build.renames.name(text);
    let text = renamed.as_deref().unwrap_or(text);
    let named: Vec<(&Function, String)> =
        image.functions.iter().filter_map(|f| Some((f, names::display(f.name.as_deref()?)))).collect();
    let whole = named.iter().filter(|(f, shown)| shown == text || f.name.as_deref() == Some(text));
    let part = named.iter().filter(|(_, shown)| shown.contains(text));
    for found in [whole.collect::<Vec<_>>(), part.collect()] {
        match found.as_slice() {
            [] => {}
            [(function, _)] => return Ok(function),
            several => {
                let list: Vec<&str> = several.iter().take(10).map(|(_, shown)| shown.as_str()).collect();
                return Err(format!(
                    "{} functions have {text} in their name, such as\n  {}",
                    several.len(),
                    list.join("\n  ")
                ));
            }
        }
    }
    Err(format!("no function has {text} in its name"))
}
