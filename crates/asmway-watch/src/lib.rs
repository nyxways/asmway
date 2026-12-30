//! Starts a program and watches it. Only the hardware counters need more rights than the program itself.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "linux/mod.rs"]
mod system;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod system;
#[cfg(not(any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
#[path = "other.rs"]
mod system;

// Only where a system here fills it.
#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
mod code;
#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
mod policy;
mod x64;

/// Set when the person asks to stop watching a program that was not started here. The handler that sets it is that of
/// the system.
#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
static ASKED_TO_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use x64::is_call;

/// The library of the agent that writes where the JVM puts its code, for `-agentpath`. Empty: none for this target.
pub const JVM_AGENT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/jvm-agent.bin"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    pub args: Vec<OsString>,
    /// Variables of its environment beside those of this process. `sample` gives them to it, the others do not.
    pub env: Vec<(OsString, OsString)>,
    /// The logical processors that it may use, bit N for number N. `None`: the fastest kind of core, and on
    /// Windows with counters not the first core.
    pub cores: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchError {
    /// There is no way to do it on this system yet.
    System,
    /// What was being done, and the error code of the system.
    Failed(&'static str, u32),
    /// The machine has no logical processor of this number.
    NoCore(u32),
    /// The program ended before the call that was asked for.
    NotReached,
    /// The account lacks the right to profile the system or to count.
    NotAllowed,
    /// The machine offers none of the events, as in many virtual machines.
    NoCounters,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    CacheMisses,
    BranchMispredictions,
}

/// Where the processor was at every so many events of one kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counter {
    pub event: Event,
    /// Events between two hits.
    pub interval: u64,
    /// Addresses in the program's process, as `Sampled::hits`.
    pub hits: Vec<u64>,
    /// Hits that the system lost.
    pub lost: u64,
}

/// What the processor counted while a program ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counts {
    pub counters: Vec<Counter>,
    /// How much of the processor time of the program was counted, in percent. The counters of a core can stop on the way
    /// without a word from the system. `None`: not known.
    pub share: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub path: PathBuf,
    /// Where it is loaded in this run.
    pub base: u64,
    pub size: u64,
}

/// A data or unified cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheLevel {
    /// 1 is the one nearest to the core.
    pub level: u8,
    pub bytes: u64,
    /// A fully associative cache has as many as it has lines.
    pub ways: u32,
    pub line: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sampled {
    pub modules: Vec<Module>,
    /// Where a running thread was, each time one was stopped. Absolute addresses.
    pub hits: Vec<u64>,
    /// The processor time of all threads.
    pub time: Duration,
}

/// What a run shows while it goes on.
#[derive(Debug)]
pub enum Seen<'a> {
    /// Comes before the threads that were stopped in it, but for the first moments of a module.
    Module(&'a Module),
    Stopped(Stopped<'a>),
    /// Memory around an address of a thread that was in no module, as in code that was made while the program ran.
    /// Comes before that stop, once for each part of the memory, and again when more was made in it. Windows only.
    Code {
        base: u64,
        bytes: &'a [u8],
    },
}

/// A running thread at the moment it was stopped.
#[derive(Debug, Clone, Copy)]
pub struct Stopped<'a> {
    pub address: u64,
    /// In the order of `Step::registers`.
    pub registers: [u64; 16],
    /// The memory from the stack pointer on, as far as it was copied.
    pub stack: &'a [u8],
}

/// The registers before an instruction runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Step {
    pub address: u64,
    /// rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8 to r15.
    pub registers: [u64; 16],
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Traced {
    /// Where the module of the function is loaded in this run.
    pub base: u64,
    pub steps: Vec<Step>,
    /// The function went on after the last step that was asked for.
    pub cut: bool,
}

/// A followed thread, stopped before an instruction.
pub struct Halt<'a> {
    /// The number that the system gives it. The first halt is of the thread with the call.
    pub thread: u32,
    pub step: Step,
    /// The instruction of the last halt of the thread raised an exception of the program, whose handler came back to it.
    pub again: bool,
    /// Where the module of the function is loaded in this run.
    pub base: u64,
    /// What is loaded so far.
    pub modules: &'a [Module],
    /// The program has no other thread but those of the system.
    pub alone: bool,
    /// Reads the memory of the program at an address, and gives how many bytes it got.
    pub read: &'a dyn Fn(u64, &mut [u8]) -> usize,
}

/// How the thread goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Go {
    /// Runs one instruction.
    Step,
    /// Runs at full speed until it is at the address with at least this rsp.
    To {
        address: u64,
        rsp: u64,
    },
    End,
}

/// Runs the program to its end and stops its threads at each interval. `seen` is called between the stops and delays the
/// next one while it works.
///
/// # Errors
/// When the program cannot be started or watched.
pub fn sample(program: &Program, interval: Duration, seen: &mut dyn FnMut(Seen<'_>)) -> Result<Sampled, WatchError> {
    system::sample(program, interval, seen)
}

/// Samples a program that already runs, as `sample` does one that it starts, until it ends, for `duration`, or until
/// the person presses Ctrl+C. The program goes on afterwards.
///
/// # Errors
/// When the process cannot be opened or watched.
pub fn sample_running(
    process: u32,
    duration: Duration,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
) -> Result<Sampled, WatchError> {
    system::sample_running(process, duration, interval, seen)
}

/// Runs the program to its end once, sampled as `sample` does, and counts cache misses and branch misses on the way.
/// The inner error says why nothing was counted.
///
/// # Errors
/// When the program cannot be started or watched.
pub fn sample_counted(
    program: &Program,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
) -> Result<(Sampled, Result<Counts, WatchError>), WatchError> {
    system::sample_counted(program, interval, seen)
}

/// Runs the program to its end and gives the cycles that its threads took.
///
/// # Errors
/// When the program cannot be started or watched.
pub fn cycles(program: &Program) -> Result<u64, WatchError> {
    system::cycles(program)
}

/// The data and unified caches of the fastest kind of core, one for each level, the nearest first.
///
/// # Errors
/// When the system does not say.
pub fn caches() -> Result<Vec<CacheLevel>, WatchError> {
    system::caches()
}

/// Records one call of the function at `offset` from the start of the module with the file name `module`: the one
/// with the number `call`, counted from 1. At most `limit` instructions of the function itself are recorded. Calls
/// that it makes run at full speed and are not recorded.
///
/// # Errors
/// When the program cannot be started or watched, or ends before that call.
pub fn trace(program: &Program, module: &str, offset: u64, call: u64, limit: usize) -> Result<Traced, WatchError> {
    let mut traced = Traced::default();
    follow(program, module, offset, call, false, &mut |halt| {
        traced.base = halt.base;
        if halt.again {
            traced.steps.pop();
        }
        if traced.steps.len() >= limit {
            traced.cut = true;
            return Go::End;
        }
        let [_, _, _, _, rsp, ..] = halt.step.registers;
        if let Some(Step { address, registers: [_, _, _, _, before, ..] }) = traced.steps.last().copied()
            && rsp == before.wrapping_sub(8)
        {
            let mut top = [0; 8];
            (halt.read)(rsp, &mut top);
            let top = u64::from_le_bytes(top);
            if is_call(address, halt.step.address, top) {
                return Go::To { address: top, rsp: before };
            }
        }
        traced.steps.push(halt.step);
        Go::Step
    })?;
    Ok(traced)
}

/// Follows one call of the function at `offset` from the start of the module with the file name `module`, and all that
/// it calls on the same thread: the one with the number `call`, counted from 1. `seen` is asked before each instruction,
/// up to the return of the function. With `all` it is asked for every other thread too, and only `Step` and `End` are
/// answers then.
///
/// # Errors
/// When the program cannot be started or watched, or ends before that call.
pub fn follow(
    program: &Program,
    module: &str,
    offset: u64,
    call: u64,
    all: bool,
    seen: &mut dyn FnMut(&Halt<'_>) -> Go,
) -> Result<(), WatchError> {
    system::follow(program, module, offset, call, all, seen)
}

#[cfg(all(test, any(windows, all(target_os = "linux", target_arch = "x86_64"))))]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn a_program_that_runs_goes_on_after_it_was_watched() {
        let (name, args) =
            if cfg!(windows) { ("ping", ["-n", "30", "127.0.0.1"].as_slice()) } else { ("sleep", ["30"].as_slice()) };
        let Ok(mut child) = Command::new(name).args(args).stdout(Stdio::null()).spawn() else {
            return;
        };
        // It may still be loading.
        std::thread::sleep(Duration::from_millis(500));
        let sampled = sample_running(child.id(), Duration::from_millis(300), Duration::from_millis(1), &mut |_| {});
        let running = matches!(child.try_wait(), Ok(None));
        let _ = child.kill();
        let _ = child.wait();
        assert!(sampled.is_ok_and(|sampled| !sampled.modules.is_empty()), "not watched");
        assert!(running, "the program ended");
    }
}
