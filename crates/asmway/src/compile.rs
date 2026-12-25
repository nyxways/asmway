//! Runs a compiler and reads what its passes did.

use std::fs;
use std::path::Path;
use std::process::Command;

use asmway_core::passes::dump::{self, Step};
use asmway_core::passes::{history, named};

use crate::args::parse;
use crate::read::text_of;

pub(crate) fn passes(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[], &["--save", "--old"])?;
    let ([symbol], Some((compiler, rest))) = (args.plain.as_slice(), args.after.split_first()) else {
        return Err("asmway passes needs a function name, then -- and the compile command".to_owned());
    };
    // Read before the compiler runs: `--save` may name the same file.
    let old = match args.value("--old") {
        Some(path) => {
            let steps = steps_of(&text_of(path)?, symbol)?;
            if steps.is_empty() {
                return Err(format!("{path}: no pass changed {symbol}"));
            }
            Some(steps)
        }
        None => None,
    };
    let mut all = rest.to_vec();
    // A name as people read it cannot be given to the compiler, so then every function is printed.
    let raw = !symbol.contains("::") && !symbol.contains(' ');
    all.extend(flags(compiler, rest, raw.then_some(symbol.as_str()))?);
    let mut command = Command::new(compiler);
    // WHY: codegen units that print at the same time mix their lines. One job gives rustc one unit at a time and leaves
    // the code as it is.
    if !raw && name_of(compiler) == "cargo" {
        command.env("CARGO_BUILD_JOBS", "1");
    }
    let run = command.args(&all).output().map_err(|e| format!("{compiler}: {e}"))?;
    let said = String::from_utf8_lossy(&run.stderr).into_owned();
    if !run.status.success() {
        return Err(format!("{compiler} failed\n{}", errors(&said)).trim_end().to_owned());
    }
    let steps = steps_of(&said, symbol)?;
    if steps.is_empty() {
        return Err(format!("no pass changed {symbol}: is the name right, and was the file compiled again?"));
    }
    if let Some(path) = args.value("--save") {
        fs::write(path, &said).map_err(|e| format!("{path}: {e}"))?;
    }
    match old {
        Some(old) => Ok(history::compare(&old, &steps)),
        None => Ok(history::history(&steps)),
    }
}

/// The first errors of a compiler. rustc and cargo start a line with them, clang puts the place before. The LLVM tools
/// do not call each of theirs an error, and then its first lines are given.
fn errors(said: &str) -> String {
    let error = |l: &&str| l.starts_with("error") || l.contains(": error: ") || l.contains("fatal error: ");
    let errors: Vec<&str> = said.lines().filter(error).take(5).collect();
    if errors.is_empty() { said.lines().take(5).collect::<Vec<_>>().join("\n") } else { errors.join("\n") }
}

fn name_of(compiler: &str) -> String {
    Path::new(compiler).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// The steps of the function with this raw name, or else of the one that reads so.
fn steps_of(text: &str, symbol: &str) -> Result<Vec<Step>, String> {
    let steps = dump::steps(text, symbol);
    if !steps.is_empty() {
        return Ok(steps);
    }
    match named(text, symbol).as_slice() {
        [] => Ok(steps),
        [raw] => Ok(dump::steps(text, raw)),
        many => {
            let list: Vec<&str> = many.iter().take(10).map(String::as_str).collect();
            Err(format!("{} functions are {symbol}, give one of these\n{}", many.len(), list.join("\n")))
        }
    }
}

/// What makes this compiler print each pass that changes the function, or every function for `None`.
fn flags(compiler: &str, args: &[String], symbol: Option<&str>) -> Result<Vec<String>, String> {
    let print = "-print-changed=quiet".to_owned();
    // WHY: LLVM takes `*` here for a function of that name, so for every function there is no filter at all.
    let only = symbol.map(|symbol| format!("-filter-print-funcs={symbol}"));
    let name = name_of(compiler);
    let llvm = only.as_ref().map_or_else(|| print.clone(), |only| format!("{print} {only}"));
    let rustc = vec!["-C".to_owned(), format!("llvm-args={llvm}")];
    if name == "rustc" {
        return Ok(rustc);
    }
    if name == "cargo" {
        // `cargo +nightly rustc` picks a toolchain before the command.
        if args.iter().find(|a| !a.starts_with('+')).map(String::as_str) != Some("rustc") {
            return Err("with cargo, the compile command is cargo rustc".to_owned());
        }
        let divider = (!args.iter().any(|a| a == "--")).then(|| "--".to_owned());
        return Ok(divider.into_iter().chain(rustc).collect());
    }
    // Installed beside other versions, they are called `opt-22`.
    if matches!(name.split_once('-').map_or(name.as_str(), |(tool, _)| tool), "opt" | "llc") {
        return Ok([Some(print), only].into_iter().flatten().collect());
    }
    if name.starts_with("clang") {
        return Ok([Some(print), only].into_iter().flatten().flat_map(|flag| ["-mllvm".to_owned(), flag]).collect());
    }
    Err(format!("{compiler}: only rustc, cargo rustc, clang, opt and llc can be asked for their passes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_compiler_is_asked_in_its_way() {
        let args = |list: &[&str]| list.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        let rustc = ["-C", "llvm-args=-print-changed=quiet -filter-print-funcs=f"];
        assert_eq!(flags("rustc", &[], Some("f")).unwrap(), rustc);
        assert_eq!(flags("cargo", &args(&["rustc", "--release"]), Some("f")).unwrap(), ["--", rustc[0], rustc[1]]);
        assert_eq!(flags("cargo", &args(&["rustc", "--", "-g"]), Some("f")).unwrap(), rustc);
        assert!(flags("cargo", &args(&["build"]), Some("f")).is_err());
        assert_eq!(flags("cargo", &args(&["+nightly", "rustc"]), Some("f")).unwrap(), ["--", rustc[0], rustc[1]]);
        assert!(flags("cargo", &args(&["+nightly"]), Some("f")).is_err());
        assert_eq!(
            flags("C:/llvm/bin/clang++.exe", &[], Some("f")).unwrap(),
            ["-mllvm", "-print-changed=quiet", "-mllvm", "-filter-print-funcs=f"]
        );
        for tool in ["opt", "opt-22", "C:/llvm/bin/llc.exe"] {
            assert_eq!(flags(tool, &[], Some("f")).unwrap(), ["-print-changed=quiet", "-filter-print-funcs=f"]);
        }
        assert!(flags("optimize", &[], Some("f")).is_err());
        assert!(flags("gcc", &[], Some("f")).is_err());
        assert_eq!(flags("rustc", &[], None).unwrap(), ["-C", "llvm-args=-print-changed=quiet"]);
        assert_eq!(flags("clang", &[], None).unwrap(), ["-mllvm", "-print-changed=quiet"]);
    }

    #[test]
    fn errors_of_each_compiler() {
        let said = "warning: x\nerror[E0425]: no y\n  --> a.rs:1\na.c:1:2: error: no z\n1 error generated.\n";
        assert_eq!(errors(said), "error[E0425]: no y\na.c:1:2: error: no z");
        assert_eq!(errors("opt: unknown pass name 'x'\n"), "opt: unknown pass name 'x'");
    }

    #[test]
    fn a_function_by_the_name_people_read() {
        let one = "_RNvCs1F21stXub8a_6kernel3mix";
        let other = "_RNvCsdbz2WYz3TuL_6kernel3mix";
        let printed = |name: &str| format!("*** IR Dump After X on {name} ***\ndefine void @{name}() {{\n}}\n");
        let found = steps_of(&printed(one), "kernel::mix").unwrap();
        assert_eq!(found, dump::steps(&printed(one), one));
        assert_eq!(found.len(), 1);
        let said = steps_of(&(printed(one) + &printed(other)), "kernel::mix").unwrap_err();
        assert_eq!(said, format!("2 functions are kernel::mix, give one of these\n{one}\n{other}"));
        assert!(steps_of(&printed(one), "kernel::other").unwrap().is_empty());
    }
}
