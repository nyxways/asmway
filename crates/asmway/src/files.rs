//! Built files, with what stands beside them.

use std::fs;
use std::path::Path;

use asmway_core::load::{LoadError, lines, load};
use asmway_core::model::{Function, Image, Lines};
use asmway_core::names;
use asmway_core::renames::Renames;

pub(crate) struct Build {
    pub(crate) image: Image,
    pub(crate) lines: Lines,
    renames: Renames,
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
    Ok(Some(Build { image, lines, renames }))
}

impl Build {
    /// The name that the user gave a function of this name.
    pub(crate) fn renamed(&self, text: &str) -> Option<String> {
        self.renames.name(text)
    }
}

/// The one function that `text` names: its whole name, raw or for people, or else a part of only one name.
pub(crate) fn function<'a>(build: &'a Build, text: &str) -> Result<&'a Function, String> {
    let image = &build.image;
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
