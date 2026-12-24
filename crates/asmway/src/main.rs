//! `asmway`: what a source change did to the machine code.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use asmway_core::load::{LoadError, load};
use asmway_core::model::{FunctionDiff, Image};
use asmway_core::{diff, names, report};

const USAGE: &str = "usage: asmway diff <old> <new> [--function <text>] [--json]
  exit code: 0 no findings, 1 findings, 2 failure
";

struct Options {
    old: PathBuf,
    new: PathBuf,
    function: Option<String>,
    json: bool,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return print(USAGE, ExitCode::SUCCESS);
    }
    let result = parse(&args).and_then(|options| {
        let diffs = compare(&options)?;
        Ok((options, diffs))
    });
    match result {
        Ok((options, diffs)) => {
            let found = diffs.iter().any(|d| !d.findings.is_empty());
            let out = if options.json { report::json(&diffs) + "\n" } else { report::text(&diffs) };
            print(&out, ExitCode::from(u8::from(found)))
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

/// A reader that stops early (`| head`) is no failure.
fn print(text: &str, code: ExitCode) -> ExitCode {
    match io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => ExitCode::from(2),
        _ => code,
    }
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut rest = args.iter();
    if rest.next().map(String::as_str) != Some("diff") {
        return Err(USAGE.trim_end().to_owned());
    }
    let (mut files, mut function, mut json) = (Vec::new(), None, false);
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--function" => function = Some(rest.next().ok_or("--function needs a part of a name")?.clone()),
            _ if arg.starts_with("--") => return Err(format!("unknown option {arg}")),
            _ => files.push(PathBuf::from(arg)),
        }
    }
    match <[PathBuf; 2]>::try_from(files) {
        Ok([old, new]) => Ok(Options { old, new, function, json }),
        Err(_) => Err("asmway diff needs two files".to_owned()),
    }
}

fn compare(options: &Options) -> Result<Vec<FunctionDiff>, String> {
    let mut diffs = diff::diff(&open(&options.old)?, &open(&options.new)?);
    if let Some(text) = &options.function {
        let named = |name: &Option<String>| name.as_ref().is_some_and(|n| names::display(n).contains(text.as_str()));
        diffs.retain(|d| named(&d.old_name) || named(&d.new_name));
        if diffs.is_empty() {
            return Err(format!("no function has {text} in its name"));
        }
    }
    Ok(diffs)
}

fn open(path: &Path) -> Result<Image, String> {
    let shown = path.display();
    let file = fs::read(path).map_err(|e| format!("{shown}: {e}"))?;
    let debug_path = path.with_extension("pdb");
    let debug = if debug_path == path { None } else { fs::read(&debug_path).ok() };
    let image = match load(&file, debug.as_deref()) {
        Err(LoadError::OtherBuild) => {
            eprintln!("{}: is of another build, so names may be missing", debug_path.display());
            load(&file, None)
        }
        other => other,
    };
    image.map_err(|e| match e {
        LoadError::Format => format!("{shown}: not a PE, COFF or ELF file"),
        LoadError::Machine => format!("{shown}: not x86-64"),
        LoadError::Damaged(what) => format!("{shown}: damaged {what}"),
        LoadError::OtherBuild => format!("{shown}: is of another build"),
    })
}
