//! Profiles of programs that a runtime runs: the runtime takes the samples itself.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use asmway_core::model::Image;
use asmway_core::run::alloc::Allocation;
use asmway_core::run::calls::Paths;
use asmway_core::run::eventpipe::{self, Loaded, Stop};
use asmway_core::run::jfr;
use asmway_core::run::profile::Samples;
use asmway_core::run::unwind::Path as Unwound;
use asmway_watch::{Program, WatchError};

use crate::watch::{name_functions, unwound};

/// Seldom, so that the run is not disturbed: only its processor time is wanted of the watcher.
const SELDOM: Duration = Duration::from_secs(1);
/// As for native programs.
const INTERVAL: Duration = Duration::from_millis(1);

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

/// A folder for what a run records.
fn folder() -> Result<PathBuf, String> {
    let folder = env::temp_dir().join(format!("asmway-{}", std::process::id()));
    fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    Ok(folder)
}

/// What one run of a program of a runtime showed: the samples, the calls and the processor time.
pub(crate) type Run = (Samples, Paths, Duration);

/// The variables that make the runtime write `providers` to `recording`.
fn recorded(providers: &str, recording: &Path) -> Vec<(OsString, OsString)> {
    let env = [
        ("DOTNET_EnableEventPipe", OsString::from("1")),
        ("DOTNET_EventPipeConfig", OsString::from(providers)),
        ("DOTNET_EventPipeOutputPath", recording.as_os_str().to_owned()),
        ("DOTNET_EventPipeCircularMB", OsString::from("400")),
    ];
    env.into_iter().map(|(name, value)| (OsString::from(name), value)).collect()
}

fn dotnet_program(
    command: &[String],
    providers: &str,
    recording: &Path,
    cores: Option<u64>,
) -> Result<Program, String> {
    let example = "give the command that runs it after --, such as\n  asmway profile App.dll -- dotnet App.dll";
    let Some((first, rest)) = command.split_first() else { return Err(example.to_owned()) };
    // The variables reach every .NET program that is started, and these start others first.
    if rest.first().is_some_and(|word| ["run", "test", "watch", "build"].contains(&word.as_str())) {
        return Err(format!("build the program first and {example}"));
    }
    let args = rest.iter().map(OsString::from).collect();
    Ok(Program { path: find(first)?, args, env: recorded(providers, recording), cores })
}

fn recording_of(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|_| "the program recorded nothing: it needs .NET 5 or newer".to_owned())
}

/// What one run of `command`, which starts a .NET program that has the assembly `file`, allocated.
pub(crate) fn dotnet_allocations(
    command: &[String],
    image: &Image,
    file: &str,
    cores: Option<u64>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Vec<Allocation>, String> {
    let folder = folder()?;
    let recording = folder.join("run.nettrace");
    // The collector too.
    let providers = "Microsoft-Windows-DotNETRuntime:0x20019:5";
    let run = dotnet_program(command, providers, &recording, cores)
        .and_then(|program| asmway_watch::sample(&program, SELDOM, &mut |_| {}).map_err(|e| explain(&e)));
    let read = run.and_then(|_| {
        eventpipe::allocations(&recording_of(&recording)?, image, file)
            .ok_or_else(|| "could not read what the runtime recorded".to_owned())
    });
    let _ = fs::remove_dir_all(&folder);
    read
}

/// One run of `command`, which starts a .NET program that has the assembly `file`.
pub(crate) fn dotnet(
    command: &[String],
    image: &Image,
    file: &str,
    cores: Option<u64>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Run, String> {
    let folder = folder()?;
    let recording = folder.join("run.nettrace");
    // Modules, the methods that the JIT makes, and their offsets in the IL.
    let program = dotnet_program(command, "Microsoft-Windows-DotNETRuntime:0x20018:5", &recording, cores)?;
    let mut stops = Vec::new();
    let each = |address, path: &Unwound, _, _: &[String]| stops.push(Stop { address, caller: path.beyond });
    let own = program.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let run = unwound(&own, each, |seen| asmway_watch::sample(&program, INTERVAL, seen)).map_err(|e| explain(&e));
    let read = run.and_then(|run| {
        let names: Vec<String> =
            run.modules.iter().map(|m| m.path.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
        let modules: Vec<Loaded<'_>> = run
            .modules
            .iter()
            .zip(&names)
            .map(|(module, name)| Loaded { base: module.base, size: module.size, name })
            .collect();
        let trace =
            fs::read(&recording).map_err(|_| "the program recorded nothing: it needs .NET 5 or newer".to_owned())?;
        let (samples, mut paths) = eventpipe::read(&trace, image, file, &stops, &modules)
            .ok_or_else(|| "could not read what the runtime recorded".to_owned())?;
        name_functions(&mut paths, &run.modules, &mut BTreeMap::new());
        Ok((samples, paths, run.time))
    });
    // What is left behind is in the folder for temporary files.
    let _ = fs::remove_dir_all(&folder);
    read
}

/// What one run of `command`, which starts a JVM, allocated.
pub(crate) fn java_allocations(
    command: &[String],
    image: &Image,
    cores: Option<u64>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Vec<Allocation>, String> {
    let event = "jdk.ObjectAllocationSample";
    let (printed, _) = recorded_by_java(command, &format!("{event}#throttle=1000/s"), event, cores, explain)?;
    jfr::allocations(&printed, image).ok_or_else(|| "jfr: could not read what it printed".to_owned())
}

/// One run of `command`, which starts a JVM, and where it was: the samples, the calls and the processor time.
pub(crate) fn java(
    command: &[String],
    image: &Image,
    cores: Option<u64>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Run, String> {
    let event = "jdk.ExecutionSample";
    let (printed, time) = recorded_by_java(command, &format!("{event}#period=1ms"), event, cores, explain)?;
    let (samples, paths) =
        jfr::read(&printed, image).ok_or_else(|| "jfr: could not read what it printed".to_owned())?;
    Ok((samples, paths, time))
}

/// Runs `command`, which starts a JVM, with a recording that `setting` adds to, and gives its events of the kind `event`
/// as JSON, with the processor time.
fn recorded_by_java(
    command: &[String],
    setting: &str,
    event: &str,
    cores: Option<u64>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<(Vec<u8>, Duration), String> {
    let example = "give the command that runs it after --, such as\n  asmway profile app.jar -- java -jar app.jar";
    let Some((first, rest)) = command.split_first() else { return Err(example.to_owned()) };
    let is_java = Path::new(first).file_stem().is_some_and(|stem| stem == "java" || stem == "javaw");
    if !is_java {
        return Err(format!("{first} is not java: {example}"));
    }
    let java = find(first)?;
    let folder = folder()?;
    let recording = folder.join("run.jfr");
    let mut args: Vec<OsString> = [
        "-XX:+UnlockDiagnosticVMOptions".to_owned(),
        // Where the code that the JIT made is, also between its stops.
        "-XX:+DebugNonSafepoints".to_owned(),
        "-Xlog:jfr*=off".to_owned(),
        format!("-XX:StartFlightRecording=filename={},settings=profile,{setting},dumponexit=true", recording.display()),
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.extend(rest.iter().map(OsString::from));
    let program = Program { path: java.clone(), args, env: Vec::new(), cores };
    let run = asmway_watch::sample(&program, SELDOM, &mut |_| {}).map_err(|e| explain(&e));
    let read = run.and_then(|run| {
        if !recording.is_file() {
            return Err("java recorded nothing: it needs JDK 17 or newer, and has to end by itself".to_owned());
        }
        let beside = java.with_file_name(if cfg!(windows) { "jfr.exe" } else { "jfr" });
        let jfr = if beside.is_file() { beside } else { find("jfr")? };
        let printed = Command::new(&jfr)
            .args(["print", "--json", "--events", event])
            .arg(&recording)
            .output()
            .map_err(|e| format!("{}: {e}", jfr.display()))?;
        Ok((printed.stdout, run.time))
    });
    // What is left behind is in the folder for temporary files.
    let _ = fs::remove_dir_all(&folder);
    read
}
