//! Profiles of programs that a runtime runs: the runtime takes the samples itself.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use asmway_core::model::Image;
use asmway_core::run::calls::Paths;
use asmway_core::run::jfr;
use asmway_core::run::profile::Samples;
use asmway_watch::{Program, WatchError};

/// Seldom, so that the run is not disturbed: only its processor time is wanted of the watcher.
const SELDOM: Duration = Duration::from_secs(1);

/// The path of a program of this name, as a shell would find it.
fn find(name: &str) -> Result<PathBuf, String> {
    let named = Path::new(name);
    let named = if cfg!(windows) && named.extension().is_none() { named.with_extension("exe") } else { named.into() };
    if named.components().count() > 1 {
        return std::path::absolute(&named).map_err(|e| format!("{name}: {e}"));
    }
    let folders = env::var_os("PATH").unwrap_or_default();
    let found = env::split_paths(&folders).map(|folder| folder.join(&named)).find(|path| path.is_file());
    found.ok_or_else(|| format!("{name}: not found on PATH"))
}

/// One run of `command`, which starts a JVM, and where it was: the samples, the calls and the processor time.
pub(crate) fn java(
    command: &[String],
    image: &Image,
    cores: Option<u64>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<(Samples, Paths, Duration), String> {
    let example = "give the command that runs it after --, such as\n  asmway profile app.jar -- java -jar app.jar";
    let Some((first, rest)) = command.split_first() else { return Err(example.to_owned()) };
    let is_java = Path::new(first).file_stem().is_some_and(|stem| stem == "java" || stem == "javaw");
    if !is_java {
        return Err(format!("{first} is not java: {example}"));
    }
    let java = find(first)?;
    let folder = env::temp_dir().join(format!("asmway-jfr-{}", std::process::id()));
    fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let recording = folder.join("run.jfr");
    let mut args: Vec<OsString> = [
        "-XX:+UnlockDiagnosticVMOptions".to_owned(),
        // Where the code that the JIT made is, also between its stops.
        "-XX:+DebugNonSafepoints".to_owned(),
        "-Xlog:jfr*=off".to_owned(),
        format!(
            "-XX:StartFlightRecording=filename={},settings=profile,jdk.ExecutionSample#period=1ms,dumponexit=true",
            recording.display()
        ),
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.extend(rest.iter().map(OsString::from));
    let program = Program { path: java.clone(), args, cores };
    let run = asmway_watch::sample(&program, SELDOM, &mut |_| {}).map_err(|e| explain(&e));
    let read = run.and_then(|run| {
        if !recording.is_file() {
            return Err("java recorded nothing: it needs JDK 17 or newer, and has to end by itself".to_owned());
        }
        let beside = java.with_file_name(if cfg!(windows) { "jfr.exe" } else { "jfr" });
        let jfr = if beside.is_file() { beside } else { find("jfr")? };
        let printed = Command::new(&jfr)
            .args(["print", "--json", "--events", "jdk.ExecutionSample"])
            .arg(&recording)
            .output()
            .map_err(|e| format!("{}: {e}", jfr.display()))?;
        let (samples, paths) = jfr::read(&printed.stdout, image)
            .ok_or_else(|| format!("{}: could not read what it printed", jfr.display()))?;
        Ok((samples, paths, run.time))
    });
    // What is left behind is in the folder for temporary files.
    let _ = fs::remove_dir_all(&folder);
    read
}
