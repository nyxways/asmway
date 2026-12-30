//! The commands that run a program.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use asmway_core::given::{Given, build_id};
use asmway_core::load::debug_id;
use asmway_core::model::{Arch, Image};
use asmway_core::run::alloc as heap_samples;
use asmway_core::run::cache::{Caches, Level};
use asmway_core::run::calls::{Paths, Times, stacks, times};
use asmway_core::run::counters::{Counted, Event};
use asmway_core::run::eventpipe::Inlined;
use asmway_core::run::heap::{Allocator, Heap};
use asmway_core::run::profile::Samples;
use asmway_core::run::saved::{Saved, compare};
use asmway_core::run::shares::Profile;
use asmway_core::run::stacks::Stacks;
use asmway_core::run::trace::Moment;
use asmway_core::run::unwind::{Path as Unwound, Table, Thread, Unwinder};
use asmway_core::run::{
    cache as caches, counters as events, cycles as counts, heap as heaps, profile as places, trace as paths,
};
use asmway_core::{diff, names};
use asmway_watch::{CacheLevel, Go, Module, Program, Seen, Step, Stopped, WatchError};

use crate::Answer;
use crate::args::Args;
use crate::files::{Build, function, functions_of, open, quoted, unread, which, with_legend};
use crate::{runtime, symbols};

const INTERVAL: Duration = Duration::from_millis(1);
const FUNCTIONS: usize = 20;
const RUNS: usize = 15;
const WATCHED: u64 = 10;
/// Instructions of one traced call.
const STEPS: usize = 200_000;
/// Instructions of one call with all that it calls, for `waste`.
const FOLLOWED: u64 = 5_000_000;
/// L1, L2 and L3 of a current desktop core, for what the system does not say.
const LINE: u64 = 64;
const LEVELS: [Level; 3] =
    [Level { bytes: 48 << 10, ways: 12 }, Level { bytes: 2 << 20, ways: 16 }, Level { bytes: 36 << 20, ways: 12 }];

/// The numbers in a text like `4-7,12`, bit N for number N.
fn cores(text: &str) -> Result<u64, String> {
    let mut cores = 0;
    for part in text.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (Ok(first), Ok(last)) = (first.parse::<u32>(), last.parse::<u32>()) else {
            return Err("--cores needs numbers, like 4 or 4-7,12".to_owned());
        };
        if first > last {
            return Err(format!("--cores: write {last}-{first}, not {part}"));
        }
        if last > 63 {
            return Err("--cores goes up to 63".to_owned());
        }
        cores |= (first..=last).fold(0, |cores, core| cores | 1 << core);
    }
    Ok(cores)
}

fn program(path: &str, args: &Args) -> Result<Program, String> {
    // The system searches for a relative path with `/` in it and does not find it.
    let path = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    fs::metadata(&path).map_err(|e| unread(&path, &e))?;
    let cores = args.value("--cores").map(cores).transpose()?;
    Ok(Program { path, args: args.after.iter().map(OsString::from).collect(), env: Vec::new(), cores })
}

fn explain(error: &WatchError) -> String {
    match error {
        WatchError::System => "programs can only be watched on x86-64 Windows and Linux so far".to_owned(),
        WatchError::Failed(what, code) if what.starts_with("attach") => format!("could not {what}: {}", refused(*code)),
        WatchError::Failed(what, code) => format!("could not {what}: error {code}"),
        WatchError::NoCore(core) => format!("this machine has no core {core}"),
        WatchError::NotReached => "the program ended without calling the function".to_owned(),
        WatchError::NotAllowed if cfg!(target_os = "linux") => {
            "the system does not allow it; kernel.perf_event_paranoid has to be 2 or less".to_owned()
        }
        WatchError::NotAllowed => "this account may not profile the system".to_owned(),
        WatchError::NoCounters => "this machine does not count them".to_owned(),
    }
}

/// Why the system does not let a process be watched.
fn refused(code: u32) -> String {
    // ERROR_ACCESS_DENIED and ERROR_INVALID_PARAMETER of Windows, EPERM and ESRCH of Linux.
    match (cfg!(windows), code) {
        (true, 5) => "this account may not; run asmway as an administrator".to_owned(),
        (true, 87) | (false, 3) => "there is no such process".to_owned(),
        (false, 1) => {
            "the system does not allow it; run asmway with sudo, or set kernel.yama.ptrace_scope to 0".to_owned()
        }
        _ => format!("error {code}"),
    }
}

/// The name under which the running program is listed. Linux lists the file that a link leads to.
fn own_name(path: &str) -> String {
    let real = if cfg!(windows) { None } else { fs::canonicalize(path).ok() };
    file_name(real.as_deref().unwrap_or(Path::new(path)))
}

/// Whether `module` is a file of the name `own` whose bytes are not those of `given`.
fn another_build(module: &Path, given: &Path, own: &str) -> bool {
    file_name(module).eq_ignore_ascii_case(own)
        && matches!((fs::read(module), fs::read(given)), (Ok(there), Ok(here)) if there != here)
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// The hits by address of the image where they are in the module `own`, and by module elsewhere.
fn placed(hits: &[u64], modules: &[Module], own: &str, image_base: u64) -> Samples {
    let mut samples = Samples::default();
    for &hit in hits {
        let module = modules.iter().find(|m| hit.checked_sub(m.base).is_some_and(|offset| offset < m.size));
        let count = match module {
            Some(m) if file_name(&m.path).eq_ignore_ascii_case(own) => {
                samples.at.entry((hit - m.base).wrapping_add(image_base)).or_default()
            }
            Some(m) => samples.elsewhere.entry(file_name(&m.path)).or_default(),
            None => samples.elsewhere.entry("no module".to_owned()).or_default(),
        };
        *count += 1;
    }
    samples
}

/// The process of `--pid` and how long to watch it.
fn running(args: &Args) -> Result<Option<(u32, Duration)>, String> {
    let number = |name: &str| {
        let text = args.value(name)?;
        Some(text.parse::<u32>().ok().filter(|&n| n > 0).ok_or_else(|| format!("{name} needs a number above 0")))
    };
    let Some(process) = number("--pid").transpose()? else {
        return match args.value("--seconds") {
            Some(_) => Err("--seconds goes with --pid".to_owned()),
            None => Ok(None),
        };
    };
    // What says how a program is started says nothing of one that runs.
    if let Some(other) =
        ["--runs", "--cores", "--counters", "--allocations", "--no-inline"].iter().find(|o| args.has(o))
    {
        return Err(format!("{other} does not go with --pid"));
    }
    if !args.after.is_empty() {
        return Err("--pid watches a program that already runs, so it takes no command after --".to_owned());
    }
    let seconds = number("--seconds").transpose()?.map_or(WATCHED, u64::from);
    Ok(Some((process, Duration::from_secs(seconds))))
}

fn counters_left_out(error: &WatchError) -> String {
    format!("cache and branch misses left out: {}\n", explain(error))
}

/// What the sampler hands to the thread that follows the calls, so that it is not late for the next tick.
enum Message {
    Module(Module),
    Stopped { address: u64, registers: [u64; 16], stack: Vec<u8> },
}

/// Follows the calls of each stopped thread until the sampler is done.
fn follow(messages: &Receiver<Message>, own: &str, mut each: impl FnMut(u64, &Unwound, Option<usize>, &[String])) {
    let mut unwinder = Unwinder::default();
    let (mut names, mut own_module) = (Vec::new(), None);
    for message in messages {
        match message {
            Message::Module(module) => {
                let name = file_name(&module.path);
                if name.eq_ignore_ascii_case(own) {
                    own_module = Some(names.len());
                }
                let table = fs::read(&module.path).ok().and_then(|file| Table::read(&file));
                unwinder.add(names.len(), module.base, module.size, table);
                names.push(name);
            }
            Message::Stopped { address, registers, stack } => {
                let path = unwinder.path(&Thread { address, registers, stack: &stack });
                each(address, &path, own_module, &names);
            }
        }
    }
}

/// Runs the program once and gives what `watch` gives, with the calls.
fn with_paths<T>(own: &str, base: u64, watch: impl FnOnce(&mut dyn FnMut(Seen<'_>)) -> T) -> (T, Paths) {
    let mut paths = Paths::default();
    let watched = unwound(own, |_, path, module, names| paths.add(path, module, base, names), watch);
    (watched, paths)
}

/// Runs the program once and gives `each` the address and the calls of every stop.
fn unwound<T>(
    own: &str,
    each: impl FnMut(u64, &Unwound, Option<usize>, &[String]) + Send,
    watch: impl FnOnce(&mut dyn FnMut(Seen<'_>)) -> T,
) -> T {
    let (sender, receiver) = mpsc::channel();
    thread::scope(|scope| {
        let followed = scope.spawn(move || follow(&receiver, own, each));
        let watched = watch(&mut |seen| {
            let message = match seen {
                Seen::Module(module) => Message::Module(module.clone()),
                Seen::Code { .. } => return,
                Seen::Stopped(Stopped { address, registers, stack }) => {
                    Message::Stopped { address, registers, stack: stack.to_vec() }
                }
            };
            // It can only fail when the other thread has panicked, which the join says.
            let _ = sender.send(message);
        });
        drop(sender);
        followed.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        watched
    })
}

/// Names the functions of the other modules that the program was stopped in. `read` has the files of earlier runs.
pub(crate) fn name_functions(paths: &mut Paths, modules: &[Module], read: &mut ReadModules) {
    for name in paths.stopped_in() {
        let found = read.entry(name.clone()).or_insert_with(|| {
            let module = modules.iter().find(|module| file_name(&module.path) == name)?;
            Some((module.path.clone(), functions_of(&module.path)?))
        });
        if let Some((_, image)) = found {
            paths.name_functions(&name, image);
        }
    }
}

/// The files of the other modules that were read, by their names.
pub(crate) type ReadModules = BTreeMap<String, Option<(PathBuf, Image)>>;

/// The commands that may name the functions that the report shows by address, for the modules that `symbols` can
/// ask about: those with a build id on Linux, and those of Windows and .NET.
fn names_to_get(times: &Times, read: &ReadModules) -> String {
    let mut commands = String::new();
    for (name, entered) in &times.entered {
        let shown = |(function, &count): (&String, &u64)| function.starts_with("0x") && count * 100 >= times.samples;
        let Some(Some((path, _))) = read.get(name) else { continue };
        let askable = !cfg!(windows) || symbols::is_of_windows(path) || symbols::is_of_dotnet(path);
        // With a debug file here, asking again gives the same names.
        let missing =
            || fs::read(path).is_ok_and(|file| debug_id(&file).is_some() && symbols::candidates(&file).is_empty());
        if entered.iter().any(shown) && askable && missing() {
            let _ = writeln!(commands, "  asmway symbols {}", quoted(&path.to_string_lossy()));
        }
    }
    if commands.is_empty() {
        return commands;
    }
    format!(
        "\nSome functions are shown by address. To download their names from the internet, run once for each file:\n{commands}"
    )
}

fn runs(args: &Args, without: usize) -> Result<usize, String> {
    match args.value("--runs") {
        Some(text) => text.parse().ok().filter(|&n| n > 0).ok_or_else(|| "--runs needs a number above 0".to_owned()),
        None => Ok(without),
    }
}

fn saved(path: &str) -> Result<Saved, String> {
    let text = fs::read(path).map_err(|e| unread(Path::new(path), &e))?;
    Saved::read(&String::from_utf8_lossy(&text)).ok_or_else(|| format!("{path}: not a file of asmway profile --save"))
}

/// The samples of a file of `--save` for the build `image`, which says whether the file was saved from that build.
pub(crate) fn profile_of(path: &str, image: &Image) -> Result<Profile, String> {
    let saved = saved(path)?;
    let (Some(build), Some(samples)) = (saved.build(), saved.samples()) else {
        return Err(format!("{path}: has no samples by address, save it again with this asmway"));
    };
    Ok(Profile::new(&samples, image.base, saved.time(), build == build_id(image)))
}

/// Whether it is a file of `--save` and not a program.
fn is_saved(path: &str) -> bool {
    let mut first = [0];
    fs::File::open(path).and_then(|mut file| file.read_exact(&mut first)).is_ok() && first == *b"{"
}

fn nothing_named(stacks: &Stacks, name: &str) -> String {
    let error = format!("no time in a function with {name} in its name");
    let close = names::similar(name, stacks.names());
    if close.is_empty() { error } else { format!("{error}, did you mean\n  {}", close.join("\n  ")) }
}

/// The callers of a function in a file of `--save`.
fn saved_callers(path: &str, args: &Args) -> Result<String, String> {
    let saved = saved(path)?;
    let name = args
        .value("--callers")
        .ok_or_else(|| format!("{path}: give --callers <function>, or a second saved file to compare with"))?;
    let stacks = saved.stacks().ok_or_else(|| format!("{path}: has no callers, save it again with this asmway"))?;
    saved.callers(name).ok_or_else(|| nothing_named(stacks, name))
}

pub(crate) fn profile(args: &Args) -> Result<Answer, String> {
    let runs = runs(args, 1)?;
    let path = match args.plain.as_slice() {
        [path] if is_saved(path) => return saved_callers(path, args).map(Answer::from),
        [path] => path,
        [old, new] => {
            let verdict = compare(&saved(old)?, &saved(new)?);
            let code = verdict.slower.map_or(3, u8::from);
            return Ok(Answer { text: verdict.text, code });
        }
        _ => return Err(args.needs("a program, or two saved files")),
    };
    if args.has("--counters") && runs > 1 {
        return Err("--counters goes with one run".to_owned());
    }
    if args.has("--counters") && args.has("--callers") {
        return Err("--counters goes without --callers".to_owned());
    }
    let build = open(path)?;
    let Build { image, lines, .. } = &build;
    if image.arch.is_shader() {
        return Err(format!("{path}: a shader is run by the program that draws with it, so profile cannot time it"));
    }
    if args.has("--allocations") {
        return allocations(args, path, &build, runs).map(Answer::from);
    }
    // Two saved profiles are compared by the names of the file, which both have.
    let plain = Image { given: Given::default(), ..image.clone() };
    if args.has("--no-inline") && image.arch != Arch::Cil {
        return Err("--no-inline goes with .NET programs".to_owned());
    }
    let in_runtime = !image.arch.is_native();
    let attached = running(args)?;
    if image.arch == Arch::Wasm && attached.is_some() {
        return Err("--pid does not go with WebAssembly modules".to_owned());
    }
    if in_runtime && args.has("--counters") {
        return Err("--counters goes with native programs".to_owned());
    }
    let program = if in_runtime { None } else { Some(program(path, args)?) };
    let own = own_name(path);
    let (mut samples, mut each, mut time, mut counted) = (Samples::default(), Vec::new(), Duration::ZERO, None);
    let (mut all, mut kept) = (Paths::default(), runtime::Kept::default());
    for _ in 0..runs {
        let Some(program) = &program else {
            let cores = args.value("--cores").map(cores).transpose()?;
            let (hits, paths, run_time) = match (image.arch, attached) {
                (Arch::Jvm, Some((process, duration))) => runtime::java_running(process, duration, image, explain)?,
                (Arch::Jvm, None) => runtime::java(&args.after, image, cores, explain)?,
                (Arch::Wasm, _) => runtime::wasm(&args.after, image, path, cores, explain)?,
                (_, Some((process, duration))) => {
                    runtime::dotnet_running(process, duration, image, &own, &mut kept, explain)?
                }
                (_, None) => {
                    let no_inline = args.has("--no-inline");
                    runtime::dotnet(&args.after, image, &own, cores, no_inline, &mut kept, explain)?
                }
            };
            samples.add(&hits);
            if args.has("--save") {
                each.push((times(&plain, lines, &paths), stacks(&plain, lines, &paths), run_time, hits));
            }
            all.merge(&paths);
            time += run_time;
            continue;
        };
        let (run, mut paths) = if args.has("--counters") {
            let watch = |seen: &mut dyn FnMut(Seen<'_>)| asmway_watch::sample_counted(program, INTERVAL, seen);
            let (watched, paths) = with_paths(&own, image.base, watch);
            let (run, counters) = watched.map_err(|e| explain(&e))?;
            counted = Some((counters, run.modules.clone()));
            (run, paths)
        } else {
            let watch = |seen: &mut dyn FnMut(Seen<'_>)| match attached {
                Some((process, duration)) => asmway_watch::sample_running(process, duration, INTERVAL, seen),
                None => asmway_watch::sample(program, INTERVAL, seen),
            };
            let (watched, paths) = with_paths(&own, image.base, watch);
            (watched.map_err(|e| explain(&e))?, paths)
        };
        if let Some((process, _)) = attached
            && !run.modules.iter().any(|module| file_name(&module.path).eq_ignore_ascii_case(&own))
        {
            return Err(format!("process {process} has not loaded {own}"));
        }
        // The addresses of another build would name the wrong functions.
        if attached.is_some() && run.modules.iter().any(|module| another_build(&module.path, &program.path, &own)) {
            return Err(format!("the {own} of the process is another build than the file that was given"));
        }
        name_functions(&mut paths, &run.modules, &mut kept.modules);
        let hits = placed(&run.hits, &run.modules, &own, image.base);
        samples.add(&hits);
        if args.has("--save") {
            each.push((times(&plain, lines, &paths), stacks(&plain, lines, &paths), run.time, hits));
        }
        all.merge(&paths);
        time += run.time;
    }
    if let Some(file) = args.value("--save") {
        fs::write(file, Saved::new(&build_id(image), image.base, &each).json()).map_err(|e| format!("{file}: {e}"))?;
    }
    if let Some(name) = args.value("--callers") {
        let micros = u64::try_from(time.as_micros()).unwrap_or(u64::MAX);
        let stacks = stacks(image, lines, &all);
        let text = stacks.callers(name, micros).ok_or_else(|| nothing_named(&stacks, name))?;
        return Ok(with_legend(places::measured(&samples, time) + &text, [&build]).into());
    }
    let found = times(image, lines, &all);
    let mut out = places::text(image, lines, &samples, &found, time, FUNCTIONS);
    out.push_str(&inlined_text(&kept.inlined, args.has("--no-inline")));
    out.push_str(&names_to_get(&found, &kept.modules));
    match counted {
        None => {}
        Some((Err(error), _)) => out.push_str(&counters_left_out(&error)),
        Some((Ok(counts), modules)) => {
            let counted: Vec<Counted> = counts
                .counters
                .into_iter()
                .map(|counter| Counted {
                    event: match counter.event {
                        asmway_watch::Event::CacheMisses => Event::CacheMisses,
                        asmway_watch::Event::BranchMispredictions => Event::BranchMispredictions,
                    },
                    interval: counter.interval,
                    hits: placed(&counter.hits, &modules, &own, image.base),
                    lost: counter.lost,
                })
                .collect();
            out.push('\n');
            out.push_str(&events::text(image, lines, &counted, counts.share, FUNCTIONS));
        }
    }
    Ok(with_legend(out, [&build]).into())
}

/// The time of a method that the JIT inlined is in that of the method that has its code, which this says of.
fn inlined_text(inlined: &Inlined, asked_not_to: bool) -> String {
    const MOST: usize = 8;
    if inlined.is_empty() {
        return String::new();
    }
    let head = if asked_not_to {
        "This runtime inlined these although --no-inline asked it not to, as .NET 8 does; .NET 9 and newer do not"
    } else {
        "The JIT inlined these, so their time is in that of the method that has them (--no-inline splits it)"
    };
    let mut out = format!("\n{head}:\n");
    for (method, methods) in inlined {
        // A String takes all that is written to it.
        let _ = writeln!(out, "  {method}");
        for one in methods.iter().take(MOST) {
            let _ = writeln!(out, "    {one}");
        }
        if let Some(more) = methods.len().checked_sub(MOST).filter(|&more| more > 0) {
            let _ = writeln!(out, "    and {more} more");
        }
    }
    out
}

/// `profile --allocations`.
fn allocations(args: &Args, path: &str, build: &Build, runs: usize) -> Result<String, String> {
    let image = &build.image;
    if !image.arch.is_bytecode() {
        return Err("--allocations goes with Java and .NET programs, for native ones there is waste".to_owned());
    }
    if let Some(other) = ["--save", "--callers", "--counters", "--no-inline"].iter().find(|option| args.has(option)) {
        return Err(format!("{other} goes without --allocations"));
    }
    let cores = args.value("--cores").map(cores).transpose()?;
    let own = own_name(path);
    let mut all = Vec::new();
    for _ in 0..runs {
        all.extend(match image.arch {
            Arch::Jvm => runtime::java_allocations(&args.after, image, cores, explain)?,
            _ => runtime::dotnet_allocations(&args.after, image, &own, cores, explain)?,
        });
    }
    Ok(with_legend(heap_samples::text(image, &build.lines, &all, FUNCTIONS), [build]))
}

pub(crate) fn cycles(args: &Args) -> Result<String, String> {
    let [old, new] = args.plain.as_slice() else { return Err(args.needs("two programs")) };
    let runs = runs(args, RUNS)?;
    let (old, new) = (program(old, args)?, program(new, args)?);
    let (mut old_cycles, mut new_cycles) = (Vec::new(), Vec::new());
    // The two runs of a turn follow each other, so that a slowdown of the machine hits both. The build that runs first
    // changes from turn to turn, so that a cost that only the first run pays falls on both builds alike.
    for turn in 0..runs {
        let old_first = turn.is_multiple_of(2);
        let (first, second) = if old_first { (&old, &new) } else { (&new, &old) };
        let first_cycles = asmway_watch::cycles(first).map_err(|e| explain(&e))?;
        let second_cycles = asmway_watch::cycles(second).map_err(|e| explain(&e))?;
        let (old_run, new_run) = if old_first { (first_cycles, second_cycles) } else { (second_cycles, first_cycles) };
        old_cycles.push(old_run);
        new_cycles.push(new_run);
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

pub(crate) fn cache(args: &Args) -> Result<String, String> {
    let call = call_number(args.value("--call"))?;
    let [path, name] = args.plain.as_slice() else {
        return Err(which(args, "function"));
    };
    let build = open(path)?;
    let image = &build.image;
    if image.arch != Arch::X86_64 {
        return Err(format!("{path}: asmway cache runs x86-64 programs only"));
    }
    let function = function(&build, name)?;
    let module = own_name(path);
    let offset = function.address.wrapping_sub(image.base);
    let run =
        asmway_watch::trace(&program(path, args)?, &module, offset, call, STEPS).map_err(|e| not_traced(&e, call))?;
    let moments: Vec<Moment> = run
        .steps
        .iter()
        .map(|s| Moment { address: s.address.wrapping_sub(run.base).wrapping_add(image.base), registers: s.registers })
        .collect();
    let mut body = diff::body(image, function);
    image.label_body(&mut body);
    let model = model(&asmway_watch::caches().unwrap_or_default());
    let cut = if run.cut { format!("only the first {} instructions\n", run.steps.len()) } else { String::new() };
    let accesses = paths::accesses(&body, &moments);
    let text = cut + &paths::text(image, function, &body, &moments) + "\n" + &caches::text(&model, &body, &accesses);
    Ok(with_legend(text, [&build]))
}

/// The functions that hand out heap memory, by their address in the run.
fn allocators(modules: &[Module], own: &Module, image: &Image, others: &[(u64, Allocator)]) -> HashMap<u64, Allocator> {
    let mut found = HashMap::new();
    let mut add = |image: &Image, base: u64| {
        for (&address, name) in &image.names {
            // The names of an import are at its slot, and only functions are called.
            let is_function = image.functions.binary_search_by_key(&address, |function| function.address).is_ok();
            if let Some(how) = Allocator::named(name, image.windows).filter(|_| is_function) {
                found.insert(address.wrapping_sub(image.base).wrapping_add(base), how);
            }
        }
    };
    add(image, own.base);
    for module in modules.iter().filter(|module| module.base != own.base) {
        let name = file_name(&module.path);
        let is_system = ["ntdll.dll", "libc.", "libc-", "ld-musl"].iter().any(|start| name.starts_with(start));
        if is_system || ["mimalloc", "jemalloc"].iter().any(|part| name.contains(part)) {
            functions_of(&module.path).iter().for_each(|image| add(image, module.base));
        }
    }
    found.extend(others.iter().map(|&(offset, how)| (own.base.wrapping_add(offset), how)));
    found
}

/// The functions of an option, each a name and the number of an argument from 1, as in `app::take:2`.
fn with_argument(build: &Build, text: Option<&str>) -> Result<Vec<(u64, usize)>, String> {
    let names = text.into_iter().flat_map(|text| text.split(',')).filter(|name| !name.is_empty());
    let one = |name: &str| {
        let number = name.rsplit_once(':').and_then(|(name, number)| Some((name, number.parse::<usize>().ok()?)));
        let (name, number) = number.unwrap_or((name, 1));
        if !(1..=4).contains(&number) {
            return Err(format!("{name}:{number}: the argument is a number from 1 to 4"));
        }
        Ok((function(build, name)?.address.wrapping_sub(build.image.base), number - 1))
    };
    names.map(one).collect()
}

pub(crate) fn waste(args: &Args) -> Result<String, String> {
    let call = call_number(args.value("--call"))?;
    let steps = args.value("--steps").map(|text| {
        text.parse().ok().filter(|&number| number > 0).ok_or_else(|| "--steps needs a number above 0".to_owned())
    });
    let steps = steps.transpose()?.unwrap_or(FOLLOWED);
    let [path, name] = args.plain.as_slice() else {
        return Err(which(args, "function"));
    };
    let build = open(path)?;
    let image = &build.image;
    if image.arch != Arch::X86_64 {
        return Err(format!("{path}: asmway waste runs x86-64 programs only"));
    }
    let offset = function(&build, name)?.address.wrapping_sub(image.base);
    let takes = with_argument(&build, args.value("--alloc"))?;
    let gives = with_argument(&build, args.value("--free"))?;
    let takes = takes.into_iter().map(|(offset, size)| (offset, Allocator::Alloc { size }));
    let gives = gives.into_iter().map(|(offset, block)| (offset, Allocator::Free { block }));
    let others: Vec<(u64, Allocator)> = takes.chain(gives).collect();
    let all = args.has("--threads");
    let mut heap = None;
    let mut found = true;
    asmway_watch::follow(&program(path, args)?, &own_name(path), offset, call, all, &mut |halt| {
        let heap = heap.get_or_insert_with(|| {
            let own = Module { path: PathBuf::from(path), base: halt.base, size: 0 };
            let allocators = allocators(halt.modules, &own, image, &others);
            found = !allocators.is_empty();
            let heap = Heap::new(image, &build.lines, halt.base, allocators, steps);
            if all { heap.of_all_threads() } else { heap }
        });
        if !halt.alone {
            heap.not_alone();
        }
        if !found {
            return Go::End;
        }
        let Step { address, registers } = halt.step;
        match heap.step(&heaps::Moment { thread: halt.thread, address, registers, again: halt.again, read: halt.read })
        {
            heaps::Go::Step => Go::Step,
            heaps::Go::To { address, rsp } => Go::To { address, rsp },
            heaps::Go::End => Go::End,
        }
    })
    .map_err(|e| not_traced(&e, call))?;
    let Some(heap) = heap.filter(|_| found) else {
        return Err(format!("{path}: found no function that allocates, name yours with --alloc and --free"));
    };
    let limit = (!args.has("--all")).then_some(FUNCTIONS);
    Ok(with_legend(heaps::text(&heap.end(), limit), [&build]))
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use asmway_core::model::Lines;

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
    fn a_shader_is_not_profiled() {
        let file = std::env::temp_dir().join(format!("asmway-shader-{}.ll", std::process::id()));
        let shader = "target triple = \"dxil-ms-dx\"\n\ndefine void @main() {\n  ret void\n}\n";
        assert!(fs::write(&file, shader).is_ok());
        let words = [file.to_string_lossy().into_owned(), "--allocations".to_owned()];
        let args = crate::commands::command("profile").and_then(|command| crate::args::parse(&words, command));
        let said = args.and_then(|args| profile(&args).map(|answer| answer.text));
        let _ = fs::remove_file(&file);
        assert!(said.is_err_and(|error| error.contains("shader")));
    }

    #[test]
    fn what_goes_with_a_process_that_runs() {
        let asked = |text: &str| {
            let words: Vec<String> = text.split(' ').map(str::to_owned).collect();
            running(&crate::args::parse(&words, crate::commands::command("profile")?)?)
        };
        assert_eq!(asked("a"), Ok(None));
        assert_eq!(asked("a --pid 7"), Ok(Some((7, Duration::from_secs(10)))));
        assert_eq!(asked("a --pid 7 --seconds 2"), Ok(Some((7, Duration::from_secs(2)))));
        assert_eq!(asked("a --seconds 2"), Err("--seconds goes with --pid".to_owned()));
        assert_eq!(asked("a --pid x"), Err("--pid needs a number above 0".to_owned()));
        assert_eq!(asked("a --pid 7 --runs 3"), Err("--runs does not go with --pid".to_owned()));
        assert!(asked("a --pid 7 -- b").is_err_and(|error| error.contains("after --")));
    }

    #[test]
    fn cores_by_number_and_range() {
        assert_eq!(cores("4"), Ok(0b1_0000));
        assert_eq!(cores("0,2-4,3"), Ok(0b1_1101));
        assert_eq!(cores("0-63"), Ok(u64::MAX));
        for wrong in ["", "a", "1,", "-3", "1-2-3", "-"] {
            assert_eq!(cores(wrong), Err("--cores needs numbers, like 4 or 4-7,12".to_owned()), "{wrong}");
        }
        assert_eq!(cores("7-4"), Err("--cores: write 4-7, not 7-4".to_owned()));
        assert_eq!(cores("4,64"), Err("--cores goes up to 63".to_owned()));
    }

    #[test]
    fn hits_by_module() {
        let module = |path: &str, base, size| Module { path: PathBuf::from(path), base, size };
        let modules = [module("dir/App.exe", 0x5000, 0x100), module("dir/other.dll", 0x9000, 0x100)];
        let samples = placed(&[0x5010, 0x5010, 0x50ff, 0x9000, 0x5100, 0], &modules, "app.exe", 0x1000);
        assert_eq!(samples.at, [(0x1010, 2), (0x10ff, 1)].into());
        assert_eq!(samples.elsewhere, [("no module".to_owned(), 2), ("other.dll".to_owned(), 1)].into());
    }

    #[cfg(windows)]
    #[test]
    fn functions_of_the_system_have_their_names() {
        use asmway_core::run::unwind::{At, Path as Calls};

        let path = PathBuf::from("C:\\Windows\\System32\\ntdll.dll");
        let image = functions_of(&path).unwrap();
        let heap = image.functions.iter().find(|f| f.name.as_deref() == Some("RtlAllocateHeap")).unwrap();
        let calls =
            Calls { places: vec![At { module: 0, offset: heap.address - image.base + 1 }], whole: true, beyond: None };
        let mut paths = Paths::default();
        paths.add(&calls, None, 0, &["ntdll.dll".to_owned()]);
        name_functions(&mut paths, &[Module { path, base: 0, size: 1 }], &mut BTreeMap::new());
        let times = times(&Image::default(), &Lines::default(), &paths);
        assert_eq!(times.entered["ntdll.dll"], [("RtlAllocateHeap".to_owned(), 1)].into());
    }

    #[test]
    fn why_the_counters_are_left_out() {
        let refused = counters_left_out(&WatchError::NotAllowed);
        assert_eq!(refused.contains("perf_event_paranoid"), cfg!(target_os = "linux"), "{refused}");
        assert_eq!(
            counters_left_out(&WatchError::NoCounters),
            "cache and branch misses left out: this machine does not count them\n"
        );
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
