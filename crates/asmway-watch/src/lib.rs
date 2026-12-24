//! Starts a program and watches it, without administrator rights.

#[cfg(windows)]
mod windows;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    pub args: Vec<OsString>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchError {
    /// There is no way to do it on this system yet.
    System,
    /// What was being done, and the error code of the system.
    Failed(&'static str, u32),
    /// The program ended before the address was reached.
    NotReached,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub path: PathBuf,
    /// Where it is loaded in this run.
    pub base: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sampled {
    pub modules: Vec<Module>,
    /// Where a running thread was, each time one was stopped. Absolute addresses.
    pub hits: Vec<u64>,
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

/// Runs the program to its end and stops its threads at each interval.
///
/// # Errors
/// When the program cannot be started or watched.
pub fn sample(program: &Program, interval: Duration) -> Result<Sampled, WatchError> {
    #[cfg(windows)]
    return windows::sample::sample(program, interval);
    #[cfg(not(windows))]
    {
        let _ = (program, interval);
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

/// Records one call of the function at `offset` from the start of the module with the file name `module`, at most
/// `limit` instructions of the function itself. Calls that it makes run at full speed and are not recorded.
///
/// # Errors
/// When the program cannot be started or watched, or never calls the function.
pub fn trace(program: &Program, module: &str, offset: u64, limit: usize) -> Result<Traced, WatchError> {
    #[cfg(windows)]
    return windows::trace::trace(program, module, offset, limit);
    #[cfg(not(windows))]
    {
        let _ = (program, module, offset, limit);
        Err(WatchError::System)
    }
}
