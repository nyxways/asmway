//! A program that is watched, and its threads.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs;
use std::io::{Error, PipeReader, Read as _};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::time::Duration;

use libc::{c_int, c_void, pid_t};

use crate::{Program, WatchError};

/// What stands above the signal in the status of a stop that `PTRACE_INTERRUPT` or a stop signal made, and of the first
/// one of a new thread.
const EVENT_STOP: c_int = 128;
/// For how long the clock of an ended program is left to settle.
const SETTLED: Duration = Duration::from_millis(1);
/// Where the child failed, as it says it to us.
const CORES: i32 = 1;
const START: i32 = 2;

/// The error of the system call that has just failed.
pub(super) fn failed(what: &'static str) -> WatchError {
    WatchError::Failed(what, last_error())
}

pub(super) fn last_error() -> u32 {
    Error::last_os_error().raw_os_error().and_then(|code| u32::try_from(code).ok()).unwrap_or_default()
}

/// A thread that has stopped or ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Ended(pid_t),
    Stopped(Stop),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stop {
    pub(super) thread: pid_t,
    pub(super) why: Why,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Why {
    /// We asked for it, or the thread is new.
    Asked,
    /// The whole program was stopped by a signal, as with Ctrl-Z.
    Program,
    /// The thread made this one.
    Thread(pid_t),
    /// The program is now another one.
    Exec,
    /// Any other event.
    Event,
    /// It is to get this signal.
    Signal(c_int),
}

/// A watched program. One that was started here is killed, if it still runs, when this is dropped or when our process
/// ends. One that already ran is let go of by `detach`, or by the system when we end. Only the thread that started or
/// attached to it can use it.
pub(super) struct Process {
    id: pid_t,
    attached: bool,
    /// The child writes into it why it could not become the program.
    errors: PipeReader,
    /// Its processor time, once it has ended.
    time: Option<Duration>,
}

impl Process {
    /// Starts the program and lets it run alone.
    pub(super) fn start(program: &Program) -> Result<Self, WatchError> {
        let mut process = Self::fork(program, false)?;
        // The pipe closes when the program is entered.
        match process.error() {
            Some(error) => Err(error),
            None => Ok(process),
        }
    }

    /// Starts the program under our eyes. It waits, still as a copy of us, until `enter`.
    pub(super) fn start_traced(program: &Program) -> Result<Self, WatchError> {
        let mut process = Self::fork(program, true)?;
        let mut status = 0;
        // SAFETY: the status is a live value. The child stops itself, or ends.
        let got = unsafe { libc::waitpid(process.id, &mut status, libc::WUNTRACED) };
        if got != process.id || !libc::WIFSTOPPED(status) {
            process.time = Some(Duration::ZERO);
            return Err(process.error().unwrap_or(WatchError::Failed("start the program", 0)));
        }
        let options = libc::PTRACE_O_EXITKILL | libc::PTRACE_O_TRACECLONE | libc::PTRACE_O_TRACEEXEC;
        // SAFETY: the child is ours, and the options are a number in place of a pointer.
        if unsafe { libc::ptrace(libc::PTRACE_SEIZE, process.id, null_mut::<c_void>(), options as usize) } == -1 {
            return Err(failed("trace the program"));
        }
        Ok(process)
    }

    fn fork(program: &Program, traced: bool) -> Result<Self, WatchError> {
        const WHAT: &str = "start the program";
        let text = |bytes: &[u8]| CString::new(bytes).map_err(|_| WatchError::Failed(WHAT, libc::EINVAL as u32));
        let path = text(program.path.as_os_str().as_bytes())?;
        let mut words = vec![path.clone()];
        for arg in &program.args {
            words.push(text(arg.as_bytes())?);
        }
        let words: Vec<_> = words.iter().map(|word| word.as_ptr()).chain([null()]).collect();
        // The added variables come first, and of two with one name the first counts.
        let own = std::env::vars_os().filter(|(name, _)| !program.env.iter().any(|(added, _)| added == name));
        let mut variables = Vec::new();
        for (name, value) in program.env.iter().cloned().chain(own) {
            let mut variable = name.into_encoded_bytes();
            variable.push(b'=');
            variable.extend(value.into_encoded_bytes());
            variables.push(text(&variable)?);
        }
        let variables: Vec<_> = variables.iter().map(|one| one.as_ptr()).chain([null()]).collect();
        let cores = cores(program)?;
        let null = fs::OpenOptions::new().write(true).open("/dev/null").map_err(|_| failed("open /dev/null"))?;
        let (errors, writer) = std::io::pipe().map_err(|_| failed(WHAT))?;

        // SAFETY: until it becomes the program or ends, the child only makes calls that are allowed after a fork of a
        // process with several threads, on values that were made before.
        let id = unsafe { libc::fork() };
        if id == 0 {
            // SAFETY: as above. All pointers are to values that live on in the copy, and the words end in null.
            unsafe {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                // Rust ignores it, and a program would inherit that.
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                let mut place = CORES;
                let set = cores.as_ref().is_none_or(|(set, must)| {
                    libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), set) == 0 || !must
                });
                if set && libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO) != -1 {
                    if traced {
                        libc::raise(libc::SIGSTOP);
                    }
                    place = START;
                    libc::execve(path.as_ptr(), words.as_ptr(), variables.as_ptr());
                }
                let told = [place, *libc::__errno_location()];
                libc::write(writer.as_raw_fd(), told.as_ptr().cast(), size_of_val(&told));
                libc::_exit(127);
            }
        }
        if id < 0 {
            return Err(failed(WHAT));
        }
        Ok(Self { id, attached: false, errors, time: None })
    }

    /// Traces every thread of a program that already runs, and gives them. Without `PTRACE_O_EXITKILL`, so that it goes
    /// on when we end.
    pub(super) fn attach(id: pid_t) -> Result<(Self, Vec<pid_t>), WatchError> {
        const WHAT: &str = "attach to the process";
        let mut start = [0; 5];
        let class = fs::File::open(format!("/proc/{id}/exe")).and_then(|mut file| file.read_exact(&mut start));
        // The registers of a 32-bit program are not read here.
        if class.is_ok() && start.ends_with(&[1]) {
            return Err(WatchError::Failed("attach to a 32-bit process", libc::ENOTSUP as u32));
        }
        let (errors, _) = std::io::pipe().map_err(|_| failed(WHAT))?;
        let options = libc::PTRACE_O_TRACECLONE | libc::PTRACE_O_TRACEEXEC;
        let mut threads = BTreeSet::new();
        // Again until none is new, as threads can be made meanwhile.
        loop {
            let mut more = false;
            let listed = fs::read_dir(format!("/proc/{id}/task")).into_iter().flatten().flatten();
            for thread in listed.filter_map(|entry| entry.file_name().to_str()?.parse::<pid_t>().ok()) {
                if threads.contains(&thread) {
                    continue;
                }
                // SAFETY: the options are a number in place of a pointer.
                let seized =
                    unsafe { libc::ptrace(libc::PTRACE_SEIZE, thread, null_mut::<c_void>(), options as usize) != -1 };
                if seized {
                    threads.insert(thread);
                    more = true;
                } else if threads.is_empty() && last_error() != libc::ESRCH as u32 {
                    // Later ones may have ended, or be traced already, as a thread that a traced one made.
                    return Err(failed(WHAT));
                }
            }
            if !more {
                break;
            }
        }
        if threads.is_empty() {
            return Err(WatchError::Failed(WHAT, libc::ESRCH as u32));
        }
        Ok((Self { id, attached: true, errors, time: None }, threads.into_iter().collect()))
    }

    /// Lets go of a stopped thread of an attached program, with this signal unless it is 0.
    pub(super) fn detach(&self, thread: pid_t, signal: c_int) {
        // SAFETY: the thread is stopped; one that was killed meanwhile makes the call fail.
        unsafe { libc::ptrace(libc::PTRACE_DETACH, thread, null_mut::<c_void>(), signal as usize) };
    }

    /// The processor time of all threads so far.
    pub(super) fn taken(&self) -> Option<Duration> {
        self.time.or_else(|| clock(self.id))
    }

    /// Why the child could not become the program. Waits until that is known.
    fn error(&mut self) -> Option<WatchError> {
        let mut told = [0; 8];
        self.errors.read_exact(&mut told).ok()?;
        let (place, code) = told.split_first_chunk::<4>()?;
        let code = i32::from_ne_bytes(*code.first_chunk()?);
        let what = if i32::from_ne_bytes(*place) == CORES { "choose the cores" } else { "start the program" };
        Some(WatchError::Failed(what, u32::try_from(code).unwrap_or_default()))
    }

    /// Lets the child become the program, and leaves it stopped before the first instruction.
    pub(super) fn enter(&mut self) -> Result<(), WatchError> {
        // SAFETY: the child is ours and has not been waited for.
        unsafe { libc::kill(self.id, libc::SIGCONT) };
        loop {
            match self.wait()? {
                None => {}
                Some(Change::Ended(_)) => {
                    return Err(self.error().unwrap_or(WatchError::Failed("start the program", 0)));
                }
                Some(Change::Stopped(Stop { why: Why::Exec, .. })) => return Ok(()),
                Some(Change::Stopped(stop)) => self.pass(stop),
            }
        }
    }

    pub(super) fn id(&self) -> pid_t {
        self.id
    }

    /// The next change of a traced thread. `None` when a signal came to us first.
    pub(super) fn wait(&mut self) -> Result<Option<Change>, WatchError> {
        self.wait_for(libc::P_ALL, 0)
    }

    /// The next change of this one thread.
    pub(super) fn wait_thread(&mut self, thread: pid_t) -> Result<Change, WatchError> {
        loop {
            if let Some(change) = self.wait_for(libc::P_PID, thread)? {
                return Ok(change);
            }
        }
    }

    fn wait_for(&mut self, kind: libc::idtype_t, thread: pid_t) -> Result<Option<Change>, WatchError> {
        const WHAT: &str = "wait for the program";
        let ours = libc::__WALL | libc::__WNOTHREAD;
        // SAFETY: all of siginfo_t is integers and pointers, so zero is a value of it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let look = libc::WEXITED | libc::WSTOPPED | libc::WNOWAIT | ours;
        // SAFETY: `info` is a live value.
        if unsafe { libc::waitid(kind, thread as libc::id_t, &mut info, look) } == -1 {
            return if last_error() == libc::EINTR as u32 { Ok(None) } else { Err(failed(WHAT)) };
        }
        // SAFETY: waitid has written the fields of a child.
        let thread = unsafe { info.si_pid() };
        let over = matches!(info.si_code, libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED);
        if over && thread == self.id {
            // WHY: the end is told before the last stretch that the program ran is added to its clock. After 50 µs it always
            // was, in 1000 runs. The clock goes away with the next call.
            std::thread::sleep(SETTLED);
            self.time = Some(clock(thread).ok_or_else(|| failed("read the time of the program"))?);
        }
        let mut status = 0;
        // SAFETY: the status is a live value, and there is something to say of this thread.
        if unsafe { libc::waitpid(thread, &mut status, ours) } == -1 {
            return Err(failed(WHAT));
        }
        if !libc::WIFSTOPPED(status) {
            return Ok(Some(Change::Ended(thread)));
        }
        let signal = libc::WSTOPSIG(status);
        let why = match status >> 16 {
            0 => Why::Signal(signal),
            EVENT_STOP if signal == libc::SIGTRAP => Why::Asked,
            EVENT_STOP => Why::Program,
            libc::PTRACE_EVENT_CLONE => {
                let mut made: libc::c_ulong = 0;
                // SAFETY: the thread is stopped, and the call writes one word.
                unsafe { libc::ptrace(libc::PTRACE_GETEVENTMSG, thread, null_mut::<c_void>(), &mut made) };
                Why::Thread(made as pid_t)
            }
            libc::PTRACE_EVENT_EXEC => Why::Exec,
            _ => Why::Event,
        };
        Ok(Some(Change::Stopped(Stop { thread, why })))
    }

    /// Lets the stopped thread go on as it would have without us.
    pub(super) fn pass(&self, stop: Stop) {
        match stop.why {
            // It stays stopped until the program is told to go on.
            // SAFETY: the thread is stopped; a thread that was killed meanwhile makes the call fail.
            Why::Program => unsafe {
                libc::ptrace(libc::PTRACE_LISTEN, stop.thread, null_mut::<c_void>(), null_mut::<c_void>());
            },
            Why::Signal(signal) => self.go_on(stop.thread, signal),
            _ => self.go_on(stop.thread, 0),
        }
    }

    /// Lets the stopped thread run, with this signal unless it is 0.
    pub(super) fn go_on(&self, thread: pid_t, signal: c_int) {
        // SAFETY: the thread is stopped; one that was killed meanwhile makes the call fail, and its end is told next.
        unsafe { libc::ptrace(libc::PTRACE_CONT, thread, null_mut::<c_void>(), signal as usize) };
    }

    /// Asks the thread to stop. `wait` says when it has.
    pub(super) fn ask(&self, thread: pid_t) -> bool {
        // SAFETY: the thread is traced; one that has ended makes the call fail.
        unsafe { libc::ptrace(libc::PTRACE_INTERRUPT, thread, null_mut::<c_void>(), null_mut::<c_void>()) != -1 }
    }

    /// The processor time of all threads, once the program has ended.
    pub(super) fn time(&self) -> Option<Duration> {
        self.time
    }

    /// Waits until the program ends, and gives its processor time.
    pub(super) fn finish(&mut self) -> Result<Duration, WatchError> {
        loop {
            if let Some(time) = self.time {
                return Ok(time);
            }
            if let Some(Change::Stopped(stop)) = self.wait_for(libc::P_PID, self.id)? {
                self.pass(stop);
            }
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.attached || self.time.is_some() {
            return;
        }
        // SAFETY: the child has not been waited for, so the number is still its own.
        unsafe { libc::kill(self.id, libc::SIGKILL) };
        // The end of the program is told after that of its other threads.
        while self.time.is_none() && self.wait().is_ok() {}
    }
}

/// The registers of a stopped thread.
pub(super) fn registers(thread: pid_t) -> Option<libc::user_regs_struct> {
    // SAFETY: all of it is integers, so zero is a value of it.
    let mut registers: libc::user_regs_struct = unsafe { std::mem::zeroed() };
    // SAFETY: the call writes this structure, and fails when the thread is not stopped or gone.
    let got = unsafe { libc::ptrace(libc::PTRACE_GETREGS, thread, null_mut::<c_void>(), &mut registers) };
    (got != -1).then_some(registers)
}

/// In the order of `Step::registers`.
pub(super) fn numbered(r: &libc::user_regs_struct) -> [u64; 16] {
    [r.rax, r.rcx, r.rdx, r.rbx, r.rsp, r.rbp, r.rsi, r.rdi, r.r8, r.r9, r.r10, r.r11, r.r12, r.r13, r.r14, r.r15]
}

/// Reads memory of the program from `address` on, and gives how much there was.
pub(super) fn read(process: pid_t, address: u64, into: &mut [u8]) -> usize {
    let ours = libc::iovec { iov_base: into.as_mut_ptr().cast(), iov_len: into.len() };
    let theirs = libc::iovec { iov_base: address as usize as *mut c_void, iov_len: into.len() };
    // SAFETY: our part is a live buffer of that length; the system checks theirs.
    let got = unsafe { libc::process_vm_readv(process, &ours, 1, &theirs, 1, 0) };
    usize::try_from(got).unwrap_or_default().min(into.len())
}

/// The processor time that a process has taken. `None` when it is gone.
fn clock(process: pid_t) -> Option<Duration> {
    let mut clock = 0;
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: both are live values that the calls write.
    let got =
        unsafe { libc::clock_getcpuclockid(process, &mut clock) == 0 && libc::clock_gettime(clock, &mut time) == 0 };
    got.then(|| Duration::new(time.tv_sec.try_into().unwrap_or_default(), time.tv_nsec.try_into().unwrap_or_default()))
}

/// Where the program is to run, and whether it must.
fn cores(program: &Program) -> Result<Option<(libc::cpu_set_t, bool)>, WatchError> {
    let Some(chosen) = program.cores else {
        return Ok(fastest().map(|list| (set(&list), false)));
    };
    let chosen: Vec<u32> = (0..64).filter(|core| chosen >> core & 1 == 1).collect();
    let there = list("/sys/devices/system/cpu/online").unwrap_or_else(|| chosen.clone());
    match chosen.iter().find(|core| !there.contains(core)) {
        Some(&core) => Err(WatchError::NoCore(core)),
        None => Ok(Some((set(&chosen), true))),
    }
}

/// The processors of the fastest kind of core, where there is more than one kind.
pub(super) fn fastest() -> Option<Vec<u32>> {
    list("/sys/devices/cpu_core/cpus")
}

fn set(cores: &[u32]) -> libc::cpu_set_t {
    // SAFETY: the set is an array of integers, so zero is a value of it.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    for &core in cores.iter().filter(|&&core| core < libc::CPU_SETSIZE as u32) {
        // SAFETY: the number is below the size of the set.
        unsafe { libc::CPU_SET(core as usize, &mut set) };
    }
    set
}

/// The processors in a file of the system.
pub(super) fn list(path: &str) -> Option<Vec<u32>> {
    numbers(&fs::read_to_string(path).ok()?)
}

/// From a text like `0-3,8`.
fn numbers(text: &str) -> Option<Vec<u32>> {
    let mut all = Vec::new();
    for part in text.trim().split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last): (u32, u32) = (first.parse().ok()?, last.parse().ok()?);
        all.extend(first..=last.min(first.saturating_add(4096)));
    }
    Some(all)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::system) fn program(path: &str, args: &[&str]) -> Program {
        Program { path: path.into(), args: args.iter().map(Into::into).collect(), env: Vec::new(), cores: None }
    }

    /// A shell that is busy for some hundredths of a second.
    pub(in crate::system) fn busy() -> Program {
        program("/bin/sh", &["-c", "i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done"])
    }

    #[test]
    fn numbers_and_ranges() {
        assert_eq!(numbers("0-3,8\n"), Some(vec![0, 1, 2, 3, 8]));
        assert_eq!(numbers("5"), Some(vec![5]));
        assert_eq!(numbers(""), None);
        assert_eq!(numbers("a-b"), None);
    }

    #[test]
    fn a_missing_program_is_not_started() {
        let missing = program("/no-such-program-asmway", &[]);
        let error = Some(WatchError::Failed("start the program", libc::ENOENT as u32));
        assert_eq!(Process::start(&missing).err(), error);
        let mut traced = Process::start_traced(&missing).unwrap();
        assert_eq!(traced.enter().err(), error);
    }

    #[test]
    fn a_program_that_is_let_go_ends() {
        let id = Process::start_traced(&program("/bin/sleep", &["100"])).unwrap().id();
        assert!(clock(id).is_none());
        let mut entered = Process::start_traced(&program("/bin/sleep", &["100"])).unwrap();
        entered.enter().unwrap();
        let id = entered.id();
        drop(entered);
        assert!(clock(id).is_none());
    }

    #[test]
    fn the_program_runs_on_the_chosen_cores() {
        let first = *list("/sys/devices/system/cpu/online").unwrap().first().unwrap();
        let mut chosen = program("/bin/sleep", &["100"]);
        chosen.cores = Some(1 << first);
        let process = Process::start(&chosen).unwrap();
        let status = fs::read_to_string(format!("/proc/{}/status", process.id())).unwrap();
        assert!(status.contains(&format!("Cpus_allowed_list:\t{first}\n")), "{status}");
        chosen.cores = Some(1 << 63);
        if !list("/sys/devices/system/cpu/online").unwrap().contains(&63) {
            assert_eq!(Process::start(&chosen).err(), Some(WatchError::NoCore(63)));
        }
    }
}
