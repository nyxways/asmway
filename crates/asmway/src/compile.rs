//! Runs a compiler and reads what its passes did.

use std::fs;
use std::path::Path;
use std::process::Command;

use asmway_core::passes::{dump, history};

use crate::args::parse;
use crate::read::text_of;

pub(crate) fn passes(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[], &["--save", "--old"])?;
    let ([symbol], Some((compiler, rest))) = (args.plain.as_slice(), args.after.split_first()) else {
        return Err("asmway passes needs a raw symbol name, then -- and the compile command".to_owned());
    };
    let mut all = rest.to_vec();
    all.extend(flags(compiler, rest, symbol)?);
    let run = Command::new(compiler).args(&all).output().map_err(|e| format!("{compiler}: {e}"))?;
    let said = String::from_utf8_lossy(&run.stderr).into_owned();
    if !run.status.success() {
        let lines: Vec<&str> = said.lines().filter(|l| l.starts_with("error")).take(5).collect();
        return Err(format!("{compiler} failed\n{}", lines.join("\n")).trim_end().to_owned());
    }
    let steps = dump::steps(&said, symbol);
    if steps.is_empty() {
        return Err(format!("no pass changed {symbol}: is it the raw name, and was the file compiled again?"));
    }
    if let Some(path) = args.value("--save") {
        fs::write(path, &said).map_err(|e| format!("{path}: {e}"))?;
    }
    match args.value("--old") {
        Some(path) => Ok(history::compare(&dump::steps(&text_of(path)?, symbol), &steps)),
        None => Ok(history::history(&steps)),
    }
}

/// What makes this compiler print each pass that changes the function.
fn flags(compiler: &str, args: &[String], symbol: &str) -> Result<Vec<String>, String> {
    let print = "-print-changed=quiet".to_owned();
    let only = format!("-filter-print-funcs={symbol}");
    let name = Path::new(compiler).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let rustc = vec!["-C".to_owned(), format!("llvm-args={print} {only}")];
    if name == "rustc" {
        return Ok(rustc);
    }
    if name == "cargo" {
        if args.first().map(String::as_str) != Some("rustc") {
            return Err("with cargo, the compile command is cargo rustc".to_owned());
        }
        let divider = (!args.iter().any(|a| a == "--")).then(|| "--".to_owned());
        return Ok(divider.into_iter().chain(rustc).collect());
    }
    if name.starts_with("clang") {
        return Ok(vec!["-mllvm".to_owned(), print, "-mllvm".to_owned(), only]);
    }
    Err(format!("{compiler}: only rustc, cargo rustc and clang can be asked for their passes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_compiler_is_asked_in_its_way() {
        let args = |list: &[&str]| list.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
        let rustc = ["-C", "llvm-args=-print-changed=quiet -filter-print-funcs=f"];
        assert_eq!(flags("rustc", &[], "f").unwrap(), rustc);
        assert_eq!(flags("cargo", &args(&["rustc", "--release"]), "f").unwrap(), ["--", rustc[0], rustc[1]]);
        assert_eq!(flags("cargo", &args(&["rustc", "--", "-g"]), "f").unwrap(), rustc);
        assert!(flags("cargo", &args(&["build"]), "f").is_err());
        assert_eq!(
            flags("C:/llvm/bin/clang++.exe", &[], "f").unwrap(),
            ["-mllvm", "-print-changed=quiet", "-mllvm", "-filter-print-funcs=f"]
        );
        assert!(flags("gcc", &[], "f").is_err());
    }
}
