//! Profiles of programs that a runtime runs: the runtime takes the samples itself.

use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use asmway_core::model::Image;
use asmway_core::run::alloc::Allocation;
use asmway_core::run::calls::Paths;
use asmway_core::run::eventpipe::{self, Inlined, Stop};
use asmway_core::run::profile::Samples;
use asmway_core::run::unwind::{Table, Unwinder};
use asmway_core::run::{jvm, wasmtime};
use asmway_watch::{Module, Program, Sampled, Seen, WatchError};

use crate::diagnostics::Session;
use crate::watch::{ReadModules, name_functions};

/// Seldom, so that the run is not disturbed: only its processor time is wanted of the watcher.
const SELDOM: Duration = Duration::from_secs(1);
/// As for native programs.
const INTERVAL: Duration = Duration::from_millis(1);
/// How much of each stack is kept until the run is over.
const STACK: usize = 1 << 16;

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

/// What is kept from one run of a program to the next, for the report.
#[derive(Default)]
pub(crate) struct Kept {
    /// What the JIT of .NET inlined.
    pub inlined: Inlined,
    pub modules: ReadModules,
}

/// One run of `command`, which starts a .NET program that has the assembly `file`.
pub(crate) fn dotnet(
    command: &[String],
    image: &Image,
    file: &str,
    cores: Option<u64>,
    no_inline: bool,
    kept: &mut Kept,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Run, String> {
    let folder = folder()?;
    let recording = folder.join("run.nettrace");
    // Modules, the methods that the JIT makes, their offsets in the IL and what it inlined into them.
    let mut program = dotnet_program(command, "Microsoft-Windows-DotNETRuntime:0x21018:5", &recording, cores)?;
    if no_inline {
        // What was compiled ahead of time has its inlining in it, so the runtime is to compile that too.
        for (name, value) in [("DOTNET_JitNoInline", "1"), ("DOTNET_ReadyToRun", "0")] {
            program.env.push((name.into(), value.into()));
        }
    }
    let watched = watch(&program, explain);
    let read = watched.and_then(|watched| dotnet_read(&watched, &recording_of(&recording)?, image, file, kept));
    // What is left behind is in the folder for temporary files.
    let _ = fs::remove_dir_all(&folder);
    read
}

fn dotnet_read(watched: &Watched, trace: &[u8], image: &Image, file: &str, kept: &mut Kept) -> Result<Run, String> {
    let (run, unwinder, modules) = (&watched.run, watched.unwinder(), watched.modules());
    let copied = |address, size| watched.code(address, size);
    let (samples, mut paths, found) = eventpipe::read(trace, image, file, &watched.stops, unwinder, &modules, copied)
        .ok_or_else(|| "could not read what the runtime recorded".to_owned())?;
    name_functions(&mut paths, &run.modules, &mut kept.modules);
    for (method, methods) in found {
        kept.inlined.entry(method).or_default().extend(methods);
    }
    Ok((samples, paths, run.time))
}

/// As `dotnet`, of a process that already runs, for `duration`.
pub(crate) fn dotnet_running(
    process: u32,
    duration: Duration,
    image: &Image,
    file: &str,
    kept: &mut Kept,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Run, String> {
    let session = Session::start(process, "Microsoft-Windows-DotNETRuntime", 0x21018)?;
    let watched = watch_running(process, duration, explain);
    // Ended also when the watching failed, so that the runtime stops recording.
    let trace = session.stop();
    dotnet_read(&watched?, &trace?, image, file, kept)
}

/// One run of `command`, which has wasmtime run the module `file`.
pub(crate) fn wasm(
    command: &[String],
    image: &Image,
    file: &str,
    cores: Option<u64>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Run, String> {
    let example = "give the command that runs it after --, such as\n  asmway profile app.wasm -- wasmtime run app.wasm";
    let Some((first, rest)) = command.split_first() else { return Err(example.to_owned()) };
    if Path::new(first).file_stem().is_none_or(|stem| stem != "wasmtime") {
        return Err(format!("{first} is not wasmtime: {example}"));
    }
    let rest = rest.strip_prefix(&["run".to_owned()]).unwrap_or(rest);
    let is_module = |word: &String| Path::new(word).extension().is_some_and(|end| end.eq_ignore_ascii_case("wasm"));
    let at = rest.iter().position(is_module).ok_or_else(|| example.to_owned())?;
    let (options, module) = rest.split_at(at);
    let Some((module, arguments)) = module.split_first() else { return Err(example.to_owned()) };
    if fs::read(module).ok() != fs::read(file).ok() {
        return Err(format!("{module} is not the file {file} that is looked at"));
    }
    // Those that change the code are for the compiler too.
    let mut compiled = Vec::new();
    let mut words = options.iter();
    while let Some(word) = words.next() {
        if ["-W", "-C", "-O", "-D", "--wasm", "--codegen", "--optimize", "--debug"].iter().any(|f| word == f) {
            compiled.push(word);
            compiled.extend(words.next());
        } else if ["-W", "-C", "-O", "-D"].iter().any(|flag| word.starts_with(flag)) {
            compiled.push(word);
        }
    }
    let wasmtime = find(first)?;
    let folder = folder()?;
    let code = folder.join("run.cwasm");
    let tool = |command: &mut Command| {
        let out = command.output().map_err(|e| format!("{}: {e}", wasmtime.display()))?;
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        if out.status.success() { Ok(out.stdout) } else { Err(format!("wasmtime: {}", said.trim())) }
    };
    // Compiled beforehand, so that the code that runs is the one that is looked at.
    let read =
        tool(Command::new(&wasmtime).arg("compile").args(&compiled).arg(module).arg("-o").arg(&code)).and_then(|_| {
            let mut args: Vec<OsString> = ["run", "--allow-precompiled"].into_iter().map(OsString::from).collect();
            args.extend(options.iter().map(OsString::from));
            args.push(code.clone().into_os_string());
            args.extend(arguments.iter().map(OsString::from));
            let watched = watch(&Program { path: wasmtime.clone(), args, env: Vec::new(), cores }, explain)?;
            let map = tool(Command::new(&wasmtime).args(["objdump", "--addresses", "--addrmap"]).arg(&code))?;
            let file = fs::read(&code).map_err(|e| format!("{}: {e}", code.display()))?;
            let map = String::from_utf8_lossy(&map);
            let run = wasmtime::Run { compiled: &file, objdump: &map, stops: &watched.stops, code: &watched.code };
            let (samples, mut paths) = wasmtime::read(&run, image, watched.unwinder(), &watched.modules())
                .ok_or_else(|| "the code of the module was not seen to run".to_owned())?;
            name_functions(&mut paths, &watched.run.modules, &mut BTreeMap::new());
            Ok((samples, paths, watched.run.time))
        });
    let _ = fs::remove_dir_all(&folder);
    read
}

/// What the watcher saw of one run of a runtime.
struct Watched {
    run: Sampled,
    stops: Vec<Stop>,
    /// Code of no module by the address of each copied part.
    code: BTreeMap<u64, Vec<u8>>,
    loaded: Vec<Module>,
}

impl Watched {
    fn code(&self, address: u64, size: usize) -> Option<Vec<u8>> {
        let (base, bytes) = self.code.range(..=address).next_back()?;
        let at = usize::try_from(address - base).ok()?;
        Some(bytes.get(at..at.checked_add(size)?)?.to_vec())
    }

    /// Knows the modules of the files, by their place in `loaded`.
    fn unwinder(&self) -> Unwinder {
        let mut unwinder = Unwinder::default();
        for (number, module) in self.loaded.iter().enumerate() {
            let table = fs::read(&module.path).ok().and_then(|file| Table::read(&file));
            unwinder.add(number, module.base, module.size, table);
        }
        unwinder
    }

    fn modules(&self) -> Vec<(u64, String)> {
        let name = |module: &Module| module.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.loaded.iter().map(|module| (module.base, name(module))).collect()
    }
}

fn watch(program: &Program, explain: impl Fn(&WatchError) -> String) -> Result<Watched, String> {
    keep(|seen| asmway_watch::sample(program, INTERVAL, seen), explain)
}

fn watch_running(process: u32, duration: Duration, explain: impl Fn(&WatchError) -> String) -> Result<Watched, String> {
    keep(|seen| asmway_watch::sample_running(process, duration, INTERVAL, seen), explain)
}

/// What `sampled` shows, kept until the run is over.
fn keep(
    sampled: impl FnOnce(&mut dyn FnMut(Seen<'_>)) -> Result<Sampled, WatchError>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Watched, String> {
    let (mut stops, mut code, mut loaded) = (Vec::new(), BTreeMap::new(), Vec::new());
    let mut keep = |seen: Seen<'_>| match seen {
        Seen::Module(module) => loaded.push(module.clone()),
        Seen::Code { base, bytes } => {
            code.insert(base, bytes.to_vec());
        }
        Seen::Stopped(stopped) => {
            let used = stopped.stack.len().min(STACK);
            let stack = stopped.stack.get(..used).unwrap_or_default().to_vec();
            stops.push(Stop { address: stopped.address, registers: stopped.registers, stack });
        }
    };
    let run = sampled(&mut keep).map_err(|e| explain(&e))?;
    Ok(Watched { run, stops, code, loaded })
}

/// Runs `command`, which starts a JVM, with the agent that writes `what`, and gives what it wrote to `then`.
fn with_agent<T>(
    command: &[String],
    what: &str,
    cores: Option<u64>,
    then: impl FnOnce(&Program) -> Result<Box<dyn FnOnce(&str) -> Option<T>>, String>,
) -> Result<T, String> {
    let example = "give the command that runs it after --, such as\n  asmway profile app.jar -- java -jar app.jar";
    let Some((first, rest)) = command.split_first() else { return Err(example.to_owned()) };
    if Path::new(first).file_stem().is_none_or(|stem| stem != "java" && stem != "javaw") {
        return Err(format!("{first} is not java: {example}"));
    }
    if asmway_watch::JVM_AGENT.is_empty() {
        return Err("this asmway was built without the agent of the JVM".to_owned());
    }
    let folder = folder()?;
    let agent = folder.join(if cfg!(windows) { "agent.dll" } else { "agent.so" });
    let report = folder.join("jvm.txt");
    let read =
        fs::write(&agent, asmway_watch::JVM_AGENT).map_err(|e| format!("{}: {e}", agent.display())).and_then(|()| {
            let mut option = OsString::from("-agentpath:");
            option.push(&agent);
            option.push(format!("={what},"));
            option.push(&report);
            // Where the code that the JIT made is, also between its stops.
            let mut args: Vec<OsString> =
                vec!["-XX:+UnlockDiagnosticVMOptions".into(), "-XX:+DebugNonSafepoints".into(), option];
            args.extend(rest.iter().map(OsString::from));
            let read = then(&Program { path: find(first)?, args, env: Vec::new(), cores })?;
            let text = fs::read(&report).map_err(|_| {
                let needs = if what == "alloc" { "allocations need JDK 11 or newer" } else { "it needs a HotSpot JVM" };
                format!("java did not load the agent: {needs}")
            })?;
            read(&String::from_utf8_lossy(&text)).ok_or_else(|| "could not read what the agent wrote".to_owned())
        });
    // What is left behind is in the folder for temporary files. The JVM has the library no longer.
    let _ = fs::remove_dir_all(&folder);
    read
}

/// The agent as a file for a JVM that already runs. Windows keeps a library that is loaded, so there it has one file that
/// stays in the folder of this user.
#[cfg(windows)]
fn agent_for(_process: u32, _folder: &Path) -> Result<PathBuf, String> {
    let bytes = asmway_watch::JVM_AGENT;
    let sum = bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |sum, &byte| (sum ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    let agent = env::temp_dir().join(format!("asmway-agent-{sum:016x}.dll"));
    if fs::read(&agent).is_ok_and(|there| there == bytes) {
        return Ok(agent);
    }
    fs::write(&agent, bytes).map_err(|e| format!("{}: {e}", agent.display()))?;
    Ok(agent)
}

/// The agent as a file for a JVM that already runs. With `sudo` the JVM is of another user than we are, so the folder is
/// made that user's: the agent writes there.
#[cfg(unix)]
fn agent_for(process: u32, folder: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{MetadataExt, chown};

    let agent = folder.join("agent.so");
    fs::write(&agent, asmway_watch::JVM_AGENT).map_err(|e| format!("{}: {e}", agent.display()))?;
    let user = fs::metadata(format!("/proc/{process}")).map_err(|_| "there is no such process".to_owned())?.uid();
    for path in [folder, &agent] {
        chown(path, Some(user), None).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(agent)
}

/// A folder that was not there before, as its owner may be changed.
fn new_folder() -> Result<PathBuf, String> {
    let unique = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let folder = env::temp_dir().join(format!("asmway-{}-{unique}", std::process::id()));
    fs::create_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    Ok(folder)
}

/// Has the running JVM `process` load the agent with `options`, and gives what `jcmd` said.
fn load_agent(process: u32, agent: &Path, options: &str) -> Result<String, String> {
    let jcmd = env::var_os("JAVA_HOME")
        .map(|home| Path::new(&home).join("bin").join(if cfg!(windows) { "jcmd.exe" } else { "jcmd" }))
        .filter(|jcmd| jcmd.is_file())
        .map_or_else(|| find("jcmd"), Ok)?;
    let mut command = Command::new(&jcmd);
    command.arg(process.to_string()).arg("JVMTI.agent_load");
    // Quoted for jcmd, which splits at spaces.
    command.arg(format!("\"{}\"", agent.display())).arg(format!("\"{options}\""));
    let out = command.output().map_err(|e| format!("{}: {e}", jcmd.display()))?;
    let said = [out.stdout, out.stderr].concat();
    Ok(String::from_utf8_lossy(&said).trim().to_owned())
}

/// As `java`, of a JVM that already runs, for `duration`.
pub(crate) fn java_running(
    process: u32,
    duration: Duration,
    image: &Image,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Run, String> {
    if asmway_watch::JVM_AGENT.is_empty() {
        return Err("this asmway was built without the agent of the JVM".to_owned());
    }
    let folder = new_folder()?;
    let report = folder.join("jvm.txt");
    let agent = agent_for(process, &folder)?;
    let said = load_agent(process, &agent, &format!("code,{}", report.display()))?;
    let read = if report.is_file() {
        let watched = watch_running(process, duration, explain);
        // Ended also when the watching failed, so that the agent stops writing.
        let stopped = load_agent(process, &agent, "stop");
        watched.and_then(|watched| {
            stopped?;
            let text = fs::read(&report).map_err(|e| format!("{}: {e}", report.display()))?;
            let copied = |address, size| watched.code(address, size);
            let text = String::from_utf8_lossy(&text);
            let (samples, mut paths) =
                jvm::read(&text, image, &watched.stops, watched.unwinder(), &watched.modules(), copied)
                    .ok_or_else(|| "could not read what the agent wrote".to_owned())?;
            name_functions(&mut paths, &watched.run.modules, &mut BTreeMap::new());
            Ok((samples, paths, watched.run.time))
        })
    } else {
        // Its stack of calls says nothing to the one who reads.
        let said = said.lines().filter(|line| !line.trim_start().starts_with("at ")).collect::<Vec<_>>().join("\n");
        Err(format!("the JVM did not load the agent; it has to be Java 9 or newer. jcmd said:\n{said}"))
    };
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
    let image = image.clone();
    with_agent(command, "alloc", cores, |program| {
        asmway_watch::sample(program, SELDOM, &mut |_| {}).map_err(|e| explain(&e))?;
        Ok(Box::new(move |text: &str| jvm::allocations(text, &image)))
    })
}

/// One run of `command`, which starts a JVM, and where it was.
pub(crate) fn java(
    command: &[String],
    image: &Image,
    cores: Option<u64>,
    explain: impl Fn(&WatchError) -> String,
) -> Result<Run, String> {
    let image = image.clone();
    with_agent(command, "code", cores, |program| {
        let watched = watch(program, explain)?;
        Ok(Box::new(move |text: &str| {
            let copied = |address, size| watched.code(address, size);
            let (samples, mut paths) =
                jvm::read(text, &image, &watched.stops, watched.unwinder(), &watched.modules(), copied)?;
            name_functions(&mut paths, &watched.run.modules, &mut BTreeMap::new());
            Some((samples, paths, watched.run.time))
        }))
    })
}
