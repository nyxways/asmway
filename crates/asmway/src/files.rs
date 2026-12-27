//! Built files, with what stands beside them.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use asmway_core::given::{self, Left};
use asmway_core::load::{LoadError, Loaded, load, parts, types};
use asmway_core::model::{Function, Image, Lines};
use asmway_core::names;
use asmway_core::parallel;
use asmway_core::renames::Renames;
use asmway_core::types::Types;

use crate::args::Args;
use crate::symbols;

pub(crate) struct Build {
    pub(crate) image: Image,
    pub(crate) lines: Lines,
    renames: Renames,
    path: PathBuf,
    file: Vec<u8>,
    /// The PDB that belongs to it.
    debug: Option<Vec<u8>>,
    /// The file with what the user gave the places of the build.
    pub(crate) notes: PathBuf,
}

pub(crate) fn open(path: &str) -> Result<Build, String> {
    read(path)?.ok_or_else(|| format!("{path}: has no functions"))
}

pub(crate) fn open_with_types(path: &str) -> Result<(Build, Types), String> {
    read_parts(path, true)?.ok_or_else(|| format!("{path}: has no functions"))
}

/// `None`: an archive without functions.
pub(crate) fn read(path: &str) -> Result<Option<Build>, String> {
    Ok(read_parts(path, false)?.map(|(build, _)| build))
}

fn read_parts(path: &str, with_types: bool) -> Result<Option<(Build, Types)>, String> {
    let path = Path::new(path);
    let shown = path.display();
    let explain = |e| match e {
        LoadError::Format => format!("{shown}: not a built program, library or object file that asmway reads"),
        LoadError::NoCode => format!("{shown}: has no functions"),
        LoadError::Machine => format!("{shown}: not x86-64 or AArch64"),
        LoadError::Damaged(what) => format!("{shown}: damaged {what}"),
        LoadError::OtherBuild => format!("{shown}: is of another build"),
    };
    let file = fs::read(path).map_err(|e| unread(path, &e))?;
    if is_mach_o(&file) {
        return Err(format!("{shown}: a macOS file, which asmway does not read yet"));
    }
    let beside = path.with_extension("pdb");
    let debug = if beside == path { None } else { fs::read(&beside).ok() };
    let loaded = debug.map(|debug| (parts(&file, Some(&debug), with_types), debug));
    let (loaded, debug) = match loaded {
        Some((loaded, debug)) if !matches!(loaded, Err(LoadError::OtherBuild)) => (loaded, Some(debug)),
        other_build => {
            let mut found = symbols::candidates(&file).into_iter().filter_map(|path| {
                let debug = fs::read(path).ok()?;
                Some((Ok(parts(&file, Some(&debug), with_types).ok()?), Some(debug)))
            });
            found.next().unwrap_or_else(|| {
                if other_build.is_some() {
                    eprintln!("{}: is of another build, so names may be missing", beside.display());
                }
                (parts(&file, None, with_types), None)
            })
        }
    };
    let Loaded { mut image, lines, types } = match loaded {
        Err(LoadError::NoCode) => return Ok(None),
        other => other.map_err(explain)?,
    };
    // Without lines the rest is still true.
    let mut lines = lines.unwrap_or_else(|e| {
        eprintln!("{}, so source lines may be missing", explain(e));
        Lines::default()
    });
    let renames = renames(path, &file).unwrap_or_else(|other| {
        eprintln!("{}: is of another build, so names may be missing", other.display());
        Renames::default()
    });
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
    let types = types.map_or_else(Types::default, |types| types_or_none(types, path));
    Ok(Some((Build { image, lines, renames, path: path.to_owned(), file, debug, notes }, types)))
}

/// The functions of a file that the user did not name, for more detail: without them the rest is still true.
pub(crate) fn functions_of(path: &Path) -> Option<Image> {
    let file = fs::read(path).ok()?;
    let beside = std::iter::once_with(|| path.with_extension("pdb"));
    let mut debug = beside.chain(std::iter::once_with(|| symbols::candidates(&file)).flatten());
    let found = debug.find_map(|path| load(&file, Some(&fs::read(path).ok()?)).ok());
    let mut image = found.or_else(|| load(&file, None).ok())?;
    if let Ok(renames) = renames(path, &file) {
        renames.apply(&mut image, &mut Lines::default());
    }
    Some(image)
}

/// From the file beside a build, if there is one. The error is that file, when it is of another build.
fn renames(path: &Path, file: &[u8]) -> Result<Renames, PathBuf> {
    let beside = path.with_extension("names");
    let Ok(text) = fs::read(&beside) else { return Ok(Renames::default()) };
    let renames = Renames::parse(&String::from_utf8_lossy(&text));
    if renames.is_of(file) { Ok(renames) } else { Err(beside) }
}

/// Why a file cannot be read, and what could be meant.
pub(crate) fn unread(path: &Path, error: &io::Error) -> String {
    let shown = path.display();
    let program = path.with_extension("exe");
    match error.kind() {
        _ if path.is_dir() => format!("{shown}: a folder, give a file in it"),
        ErrorKind::NotFound if program != path && program.is_file() => {
            format!("{shown}: no such file, did you mean {}?", program.display())
        }
        ErrorKind::NotFound => format!("{shown}: no such file"),
        _ => format!("{shown}: {error}"),
    }
}

/// Of one or of several instruction sets.
fn is_mach_o(file: &[u8]) -> bool {
    // A class of Java starts as the second one does, with a version where this has a small count.
    file.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
        || file.starts_with(&[0xca, 0xfe, 0xba, 0xbe, 0, 0, 0]) && file.get(7).is_some_and(|&count| count < 20)
}

/// As it is written for a shell.
pub(crate) fn quoted(text: &str) -> String {
    if text.contains([' ', '*', '<', '>', '&', '(', '$', '\'', '|']) { format!("\"{text}\"") } else { text.to_owned() }
}

/// The error for a command that got no function: how to find one, when the file is there.
pub(crate) fn which(args: &Args, what: &str) -> String {
    match args.plain.as_slice() {
        [file] if Path::new(file).is_file() => {
            format!("which {what}?\nasmway find {} \"*\" lists them", quoted(file))
        }
        _ => args.needs(&format!("a file and a {what}")),
    }
}

/// The error for a name that nothing has, with what could be meant.
pub(crate) fn not_found<'a>(
    error: &str,
    text: &str,
    known: impl Iterator<Item = &'a str>,
    path: &str,
    images: impl IntoIterator<Item = &'a Image>,
) -> String {
    let close = names::similar(text, known);
    if !close.is_empty() {
        return format!("{error}, did you mean\n  {}", close.join("\n  "));
    }
    let functions: Vec<&Function> = images.into_iter().flat_map(|image| &image.functions).collect();
    let nameless = functions.iter().filter(|function| function.name.is_none()).count();
    if nameless * 2 > functions.len() {
        let how = if symbols::is_of_windows(Path::new(path)) {
            format!("asmway symbols {} gets them from Microsoft", quoted(path))
        } else {
            "build with debug information, and keep a .pdb beside its file".to_owned()
        };
        return format!("{error}\nmost functions here have no name: {how}");
    }
    format!("{error}\nasmway find {} \"*\" lists the names", quoted(path))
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

fn types_or_none(types: Result<Types, LoadError>, path: &Path) -> Types {
    types.unwrap_or_else(|_| {
        eprintln!("{}: damaged debug information, so types are missing", path.display());
        Types::default()
    })
}

impl Build {
    /// Read only when a command asks for them: they are most of the debug information.
    pub(crate) fn types(&self) -> Types {
        types_or_none(types(&self.file, self.debug.as_deref(), &self.image), &self.path)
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
    let found = parallel::map(image.functions.len(), |at| {
        let function = image.functions.get(at)?;
        let raw = function.name.as_deref()?;
        let shown = names::display(raw);
        (raw == text || shown.contains(text)).then_some((function, shown))
    });
    let part: Vec<(&Function, String)> = found.into_iter().flatten().collect();
    let is_whole = |(function, shown): &&(&Function, String)| shown == text || function.name.as_deref() == Some(text);
    let whole = part.iter().filter(is_whole).cloned().collect();
    for found in [whole, part] {
        match found.as_slice() {
            [] => {}
            [(function, _)] => return Ok(function),
            several => {
                let list: Vec<&str> = several.iter().take(10).map(|(_, shown)| shown.as_str()).collect();
                return Err(format!(
                    "{} functions have {text} in their name, give the whole name of one\n  {}",
                    several.len(),
                    list.join("\n  ")
                ));
            }
        }
    }
    let error = format!("no function has {text} in its name");
    let path = build.path.to_string_lossy();
    let named: Vec<String> = image.functions.iter().filter_map(|f| f.name.as_deref()).map(names::display).collect();
    Err(not_found(&error, text, named.iter().map(String::as_str), &path, [image]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_nothing_has() {
        let function = |name: Option<&str>| Function { address: 1, size: 1, name: name.map(str::to_owned) };
        let image = |functions| Image { functions, ..Image::default() };
        let named = image(vec![function(Some("app::parse")), function(None)]);
        let error = |text, image| not_found("none", text, ["app::parse"].into_iter(), "my app.exe", [image]);
        assert_eq!(error("prase", &named), "none, did you mean\n  app::parse");
        assert_eq!(error("zzz", &named), "none\nasmway find \"my app.exe\" \"*\" lists the names");
        assert!(error("zzz", &image(vec![function(None)])).contains("build with debug information"));
    }

    #[test]
    // WHY: asmway does not read the test program itself there.
    #[cfg(not(target_os = "macos"))]
    fn names_beside_a_file() {
        let folder = std::env::temp_dir().join(format!("asmway-names-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let copy = folder.join("module.exe");
        let own = std::env::current_exe().unwrap();
        fs::copy(&own, &copy).unwrap();
        if cfg!(windows) {
            fs::copy(own.with_extension("pdb"), copy.with_extension("pdb")).unwrap();
        }
        let has = |image: &Image| {
            image.functions.iter().any(|one| one.name.as_ref().is_some_and(|name| name.starts_with("app::renamed")))
        };
        // Read once with names that are true for any build, and once with those of another one.
        for (first, expected) in [("# made by a compiler", true), ("# file 0123456789abcdef", false)] {
            fs::write(copy.with_extension("names"), format!("{first}\nnames_beside_a_file app::renamed\n")).unwrap();
            assert_eq!(has(&functions_of(&copy).unwrap()), expected);
            assert_eq!(has(&open(copy.to_str().unwrap()).unwrap().image), expected);
        }
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn files_of_macos() {
        assert!(is_mach_o(b"\xcf\xfa\xed\xfe\x07"));
        assert!(is_mach_o(b"\xca\xfe\xba\xbe\0\0\0\x02"));
        assert!(!is_mach_o(b"\xca\xfe\xba\xbe\0\0\0\x41"));
        assert!(!is_mach_o(b"MZ"));
    }
}
