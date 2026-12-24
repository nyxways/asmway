//! The commands that run a program.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use asmway_core::diff;
use asmway_core::model::Arch;
use asmway_core::run::cache::{Caches, Level};
use asmway_core::run::profile::Samples;
use asmway_core::run::trace::Moment;
use asmway_core::run::{cache as caches, cycles as counts, profile as places, trace as paths};
use asmway_watch::{CacheLevel, Program, WatchError};

use crate::args::{Args, parse};
use crate::files::{Build, function, open};

const INTERVAL: Duration = Duration::from_millis(1);
const FUNCTIONS: usize = 20;
const RUNS: usize = 15;
/// Instructions of one traced call.
const STEPS: usize = 200_000;
/// L1, L2 and L3 of a current desktop core, for what the system does not say.
const LINE: u64 = 64;
const LEVELS: [Level; 3] =
    [Level { bytes: 48 << 10, ways: 12 }, Level { bytes: 2 << 20, ways: 16 }, Level { bytes: 36 << 20, ways: 12 }];

fn program(path: &str, args: &Args) -> Program {
    // The system searches for a relative path with `/` in it and does not find it.
    let path = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    Program { path, args: args.after.iter().map(OsString::from).collect() }
}

fn explain(error: &WatchError) -> String {
    match error {
        WatchError::System => "programs can only be watched on Windows so far".to_owned(),
        WatchError::Failed(what, code) => format!("could not {what}: error {code}"),
        WatchError::NotReached => "the program ended without calling the function".to_owned(),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

pub(crate) fn profile(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[], &[])?;
    let [path] = args.plain.as_slice() else { return Err("asmway profile needs a program".to_owned()) };
    let Build { image, .. } = open(path)?;
    let run = asmway_watch::sample(&program(path, &args), INTERVAL).map_err(|e| explain(&e))?;
    let own = file_name(Path::new(path));
    let mut samples = Samples::default();
    for &hit in &run.hits {
        let module = run.modules.iter().find(|m| hit.checked_sub(m.base).is_some_and(|offset| offset < m.size));
        let count = match module {
            Some(m) if file_name(&m.path).eq_ignore_ascii_case(&own) => {
                samples.at.entry((hit - m.base).wrapping_add(image.base)).or_default()
            }
            Some(m) => samples.elsewhere.entry(file_name(&m.path)).or_default(),
            None => samples.elsewhere.entry("no module".to_owned()).or_default(),
        };
        *count += 1;
    }
    Ok(places::text(&image, &samples, FUNCTIONS))
}

pub(crate) fn cycles(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[], &["--runs"])?;
    let [old, new] = args.plain.as_slice() else { return Err("asmway cycles needs two programs".to_owned()) };
    let runs = match args.value("--runs") {
        Some(text) => text.parse().ok().filter(|&n| n > 0).ok_or("--runs needs a number above 0")?,
        None => RUNS,
    };
    let (old, new) = (program(old, &args), program(new, &args));
    let (mut old_cycles, mut new_cycles) = (Vec::new(), Vec::new());
    // In turn, so that a machine that gets warmer or busier does not favour one side.
    for _ in 0..runs {
        old_cycles.push(asmway_watch::cycles(&old).map_err(|e| explain(&e))?);
        new_cycles.push(asmway_watch::cycles(&new).map_err(|e| explain(&e))?);
    }
    counts::compare(&old_cycles, &new_cycles).map(|c| counts::text(&c)).ok_or_else(|| "no runs".to_owned())
}

/// The caches to simulate. All have the line size of L1.
fn model(found: &[CacheLevel]) -> Caches {
    let of = |number| found.iter().find(|cache| cache.level == number);
    let line = of(1).map_or(LINE, |cache| u64::from(cache.line));
    let levels = LEVELS
        .iter()
        .zip(1u8..)
        .map(|(&fixed, number)| of(number).map_or(fixed, |cache| Level { bytes: cache.bytes, ways: cache.ways }))
        .collect();
    Caches { line, levels }
}

fn call_number(text: Option<&str>) -> Result<u64, String> {
    let Some(text) = text else { return Ok(1) };
    text.parse().ok().filter(|&number| number > 0).ok_or_else(|| "--call needs a number above 0".to_owned())
}

fn not_traced(error: &WatchError, call: u64) -> String {
    match error {
        WatchError::NotReached if call > 1 => format!("the program ended before call {call} of the function"),
        _ => explain(error),
    }
}

pub(crate) fn cache(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[], &["--call"])?;
    let call = call_number(args.value("--call"))?;
    let [path, name] = args.plain.as_slice() else {
        return Err("asmway cache needs a program and a function".to_owned());
    };
    let Build { image, .. } = open(path)?;
    if image.arch != Arch::X86_64 {
        return Err(format!("{path}: asmway cache runs x86-64 programs only"));
    }
    let function = function(&image, name)?;
    let module = file_name(Path::new(path));
    let offset = function.address.wrapping_sub(image.base);
    let run =
        asmway_watch::trace(&program(path, &args), &module, offset, call, STEPS).map_err(|e| not_traced(&e, call))?;
    let moments: Vec<Moment> = run
        .steps
        .iter()
        .map(|s| Moment { address: s.address.wrapping_sub(run.base).wrapping_add(image.base), registers: s.registers })
        .collect();
    let body = diff::body(&image, function);
    let model = model(&asmway_watch::caches().unwrap_or_default());
    let cut = if run.cut { format!("only the first {} instructions\n", run.steps.len()) } else { String::new() };
    let accesses = paths::accesses(&body, &moments);
    Ok(cut + &paths::text(&image, function, &body, &moments) + "\n" + &caches::text(&model, &body, &accesses))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_system_says_replaces_the_fixed_caches() {
        let found = [
            CacheLevel { level: 1, bytes: 128 << 10, ways: 8, line: 128 },
            CacheLevel { level: 3, bytes: 8 << 20, ways: 16, line: 128 },
        ];
        let levels = vec![Level { bytes: 128 << 10, ways: 8 }, LEVELS[1], Level { bytes: 8 << 20, ways: 16 }];
        assert_eq!(model(&found), Caches { line: 128, levels });
        assert_eq!(model(&[]), Caches { line: 64, levels: LEVELS.to_vec() });
    }

    #[test]
    fn the_call_to_trace() {
        assert_eq!(call_number(None), Ok(1));
        assert_eq!(call_number(Some("7")), Ok(7));
        for text in ["0", "-1", "two", "99999999999999999999"] {
            assert_eq!(call_number(Some(text)), Err("--call needs a number above 0".to_owned()));
        }
        assert_eq!(not_traced(&WatchError::NotReached, 1), "the program ended without calling the function");
        assert_eq!(not_traced(&WatchError::NotReached, 3), "the program ended before call 3 of the function");
    }
}
