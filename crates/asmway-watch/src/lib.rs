//! Starts a program and watches it. Only the hardware counters need more rights than the program itself.

#[cfg(windows)]
mod windows;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    pub args: Vec<OsString>,
    /// The logical processors that it may use, bit N for number N. `None`: the fastest kind of core, and with counters not
    /// the first core.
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
    /// The account lacks the right to profile the system.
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

/// Runs the program to its end and stops its threads at each interval. `seen` is called between the stops and delays the
/// next one while it works.
///
/// # Errors
/// When the program cannot be started or watched.
pub fn sample(program: &Program, interval: Duration, seen: &mut dyn FnMut(Seen<'_>)) -> Result<Sampled, WatchError> {
    #[cfg(windows)]
    return windows::sample::sample(program, interval, seen);
    #[cfg(not(windows))]
    {
        let _ = (program, interval, seen);
        Err(WatchError::System)
    }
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
    #[cfg(windows)]
    return windows::sample::sample_counted(program, interval, seen);
    #[cfg(not(windows))]
    {
        let _ = (program, interval, seen);
        Err(WatchError::System)
    }
}

/// Runs the program to its end and gives the cycles that its threads took.
///
/// # Errors
/// When the program cannot be started or watched.
pub fn cycles(program: &Program) -> Result<u64, WatchError> {
    #[cfg(windows)]
    return windows::cycles::cycles(program);
    #[cfg(not(windows))]
    {
        let _ = program;
        Err(WatchError::System)
    }
}

/// The data and unified caches of the fastest kind of core, one for each level, the nearest first.
///
/// # Errors
/// When the system does not say.
pub fn caches() -> Result<Vec<CacheLevel>, WatchError> {
    #[cfg(windows)]
    return windows::caches::caches();
    #[cfg(not(windows))]
    {
        Err(WatchError::System)
    }
}

/// Records one call of the function at `offset` from the start of the module with the file name `module`: the one
/// with the number `call`, counted from 1. At most `limit` instructions of the function itself are recorded. Calls
/// that it makes run at full speed and are not recorded.
///
/// # Errors
/// When the program cannot be started or watched, or ends before that call.
pub fn trace(program: &Program, module: &str, offset: u64, call: u64, limit: usize) -> Result<Traced, WatchError> {
    #[cfg(windows)]
    return windows::trace::trace(program, module, offset, call, limit);
    #[cfg(not(windows))]
    {
        let _ = (program, module, offset, call, limit);
        Err(WatchError::System)
    }
}
