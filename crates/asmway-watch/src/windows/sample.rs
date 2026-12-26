//! Stops the threads of a program at intervals.

use std::arch::x86_64::_rdtsc;
use std::collections::BTreeMap;
use std::ffi::{OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, HMODULE, STILL_ACTIVE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext, ReadProcessMemory,
};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleFileNameExW, GetModuleInformation, LIST_MODULES_ALL, MODULEINFO,
};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread, GetExitCodeThread, GetThreadId,
    INFINITE, ResumeThread, SetThreadPriority, SetWaitableTimer, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_PRIORITY_HIGHEST, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME, TIMER_ALL_ACCESS,
    WaitForMultipleObjects,
};

use super::etw::Counting;
use super::process::{Handle, Process, failed};
use crate::{Counts, Module, Program, Sampled, Seen, Stopped, WatchError};

/// A thread that ran for less than one part in this many of the time since the last tick counts as waiting. Being
/// stopped costs a thread some cycles itself, so every waiting thread would otherwise look as if it ran.
const RAN: u64 = 20;

/// How often the threads that have ended are dropped at least.
const THREADS_EVERY: Duration = Duration::from_millis(50);
const MODULES_EVERY: Duration = Duration::from_millis(250);
/// How soon the modules may be listed again for an address that is in none of them.
const MODULES_URGENT: Duration = Duration::from_millis(20);

/// How much of a stack is copied at most. Compilers and other deep recursions go past 256 KB.
const STACK: usize = 1 << 20;
const PAGE: u64 = 4096;

struct Thread {
    handle: Handle,
    /// Where its stack ends, above everything on it. 0: not known.
    stack_end: u64,
    /// What it had run when it was last looked at.
    cycles: u64,
}

// WHY: GetThreadContext needs the structure on a multiple of 16, which its declaration does not say.
#[repr(C, align(16))]
struct Context(CONTEXT);

/// What is read of a stopped thread. Made once, so that nothing is allocated while a thread is stopped.
struct Reading {
    context: Context,
    stack: Vec<u8>,
    /// How much of `stack` was read.
    copied: usize,
}

impl Reading {
    fn stopped(&self) -> Stopped<'_> {
        let c = &self.context.0;
        Stopped {
            address: c.Rip,
            registers: [
                c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14,
                c.R15,
            ],
            stack: self.stack.get(..self.copied).unwrap_or_default(),
        }
    }
}

/// When a list is to be taken again: often at the start, when the program loads and starts things, then less often.
struct Due {
    last: Option<Instant>,
    gap: Duration,
    most: Duration,
}

impl Due {
    fn new(most: Duration) -> Self {
        Self { last: None, gap: Duration::from_millis(1), most }
    }

    fn take(&mut self, now: Instant, urgent: bool) -> bool {
        let due = self.last.is_none_or(|last| {
            let since = now.saturating_duration_since(last);
            since >= self.gap || (urgent && since >= MODULES_URGENT)
        });
        if due {
            self.last = Some(now);
            self.gap = self.gap.saturating_mul(2).min(self.most);
        }
        due
    }
}

pub(crate) fn sample(
    program: &Program,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
) -> Result<Sampled, WatchError> {
    watch(&Process::start(program)?, interval, seen)
}

pub(crate) fn sample_counted(
    program: &Program,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
) -> Result<(Sampled, Result<Counts, WatchError>), WatchError> {
    let process = Process::start(program)?;
    // WHY: on an i9-13900K with Windows 11 the counters of the first core stopped 9 to 520 ms after the start and did not
    // go on, in seven of seven runs that were looked at, and the system said nothing of it. Those of the other cores
    // counted to the end.
    if program.cores.is_none() {
        process.leave_first_core();
    }
    let counting = Counting::start(process.id(), process.main_thread_id());
    let sampled = watch(&process, interval, seen)?;
    let counts = counting.and_then(|counting| counting.finish(sampled.time));
    Ok((sampled, counts))
}

/// Lets the started program run, and samples it until it ends.
fn watch(process: &Process, interval: Duration, seen: &mut dyn FnMut(Seen<'_>)) -> Result<Sampled, WatchError> {
    let timer = timer()?;
    // SAFETY: all of CONTEXT is integers, and unions and arrays of integers, so zero is a value of it.
    let context = Context(unsafe { std::mem::zeroed() });
    let mut reading = Reading { context, stack: vec![0; STACK], copied: 0 };
    let mut threads = Threads::default();
    let mut modules = BTreeMap::new();
    let mut hits = Vec::new();
    let mut threads_due = Due::new(THREADS_EVERY);
    let mut modules_due = Due::new(MODULES_EVERY);
    let mut last = 0;
    let mut random = 0x9e37_79b9_7f4a_7c15;
    // SAFETY: the handle of the calling thread is always there. A failure only means more waiting.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    // SAFETY: every x86-64 processor has the instruction.
    let started = (Instant::now(), unsafe { _rdtsc() });
    process.resume()?;
    while !ended_before_tick(process, &timer, due_time(interval, &mut random))? {
        let now = Instant::now();
        if threads_due.take(now, false) {
            threads.clear_ended(process.raw());
        }
        threads.add_new(process.raw());
        // The system counts the cycles of threads with the same clock.
        // SAFETY: every x86-64 processor has the instruction.
        let clock = unsafe { _rdtsc() };
        let since = clock.saturating_sub(std::mem::replace(&mut last, clock));
        let mut unknown = false;
        for thread in threads.open.values_mut() {
            if stop(process.raw(), thread, since, &mut reading) {
                let stopped = reading.stopped();
                unknown |= !covered(&modules, stopped.address);
                hits.push(stopped.address);
                seen(Seen::Stopped(stopped));
            }
        }
        // While the program still runs: once it has ended its modules cannot be listed.
        if modules_due.take(now, unknown) {
            add_modules(process.raw(), &mut modules, seen);
        }
    }
    // SAFETY: as above.
    let clock = unsafe { _rdtsc() }.saturating_sub(started.1).max(1);
    let time = started.0.elapsed().mul_f64(process.cycles()? as f64 / clock as f64);
    Ok(Sampled { modules: modules.into_values().collect(), hits, time })
}

fn timer() -> Result<Handle, WatchError> {
    let create = |flags| {
        // SAFETY: a timer without name and security attributes.
        Handle::new(unsafe { CreateWaitableTimerExW(null(), null(), flags, TIMER_ALL_ACCESS) })
    };
    // Older systems have no timer of high resolution.
    create(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION).or_else(|| create(0)).ok_or_else(|| failed("create a timer"))
}

/// The time to the next tick for `SetWaitableTimer`: negative, in units of 100 ns. It varies by a quarter each way, so
/// that the ticks do not beat with a period of the program.
fn due_time(interval: Duration, random: &mut u64) -> i64 {
    let base = u64::try_from(interval.as_nanos() / 100).unwrap_or(u64::MAX).clamp(1_000, 1 << 50);
    // Xorshift.
    *random ^= *random << 13;
    *random ^= *random >> 7;
    *random ^= *random << 17;
    let wait = base - base / 4 + *random % (base / 2 + 1);
    -(wait as i64)
}

/// Waits for the next tick, or for the end of the program.
fn ended_before_tick(process: &Process, timer: &Handle, due: i64) -> Result<bool, WatchError> {
    // SAFETY: the timer is open, `due` lives through the call, and there is no completion routine.
    if unsafe { SetWaitableTimer(timer.raw(), &due, 0, None, null(), 0) } == 0 {
        return Err(failed("set a timer"));
    }
    let both = [process.raw(), timer.raw()];
    // SAFETY: both handles are open, and the count is that of the array.
    let first = unsafe { WaitForMultipleObjects(2, both.as_ptr(), 0, INFINITE) };
    match first.checked_sub(WAIT_OBJECT_0) {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(failed("wait for the program")),
    }
}

// WHY: declared here because windows-sys does not have it. The documented way to list threads reads those of the whole
// system, which can take longer than many ticks.
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtGetNextThread(
        process: HANDLE,
        after: HANDLE,
        rights: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> i32;
    fn NtQueryInformationThread(thread: HANDLE, class: i32, into: *mut c_void, size: u32, written: *mut u32) -> i32;
}

/// `THREAD_BASIC_INFORMATION`, which windows-sys does not have either.
#[repr(C)]
#[derive(Default)]
struct BasicInformation {
    status: i32,
    environment: u64,
    client: [u64; 2],
    affinity: u64,
    priorities: [i32; 2],
}

/// `THREAD_LAST_SYSCALL_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct LastCall {
    argument: u64,
    number: u16,
}

/// Whether the thread waits in a call of the system that it made. The system says what the last call of a thread was
/// only while the thread waits in it.
fn waits(thread: HANDLE) -> bool {
    let mut call = LastCall::default();
    let size = size_of::<LastCall>() as u32;
    // SAFETY: the handle may read the thread, and class 21 writes this structure.
    unsafe { NtQueryInformationThread(thread, 21, (&raw mut call).cast(), size, null_mut()) >= 0 }
}

/// Where the stack of the thread ends. 0 when the system does not say.
fn stack_end(process: HANDLE, thread: HANDLE) -> u64 {
    let mut basic = BasicInformation::default();
    let size = size_of::<BasicInformation>() as u32;
    // SAFETY: the handle may query the thread, and class 0 writes this structure.
    if unsafe { NtQueryInformationThread(thread, 0, (&raw mut basic).cast(), size, null_mut()) } < 0
        || basic.environment == 0
    {
        return 0;
    }
    let mut end = [0; 8];
    // `NT_TIB::StackBase`, the second pointer of the block.
    if read(process, basic.environment + 8, &mut end) == end.len() { u64::from_le_bytes(end) } else { 0 }
}

/// Copies memory of the process, and gives how much could be read.
fn read(process: HANDLE, address: u64, into: &mut [u8]) -> usize {
    let mut copied = 0;
    // SAFETY: `into` has the length that is given. What cannot be read makes the call fail.
    unsafe { ReadProcessMemory(process, address as *const _, into.as_mut_ptr().cast(), into.len(), &mut copied) };
    copied.min(into.len())
}

/// The threads of the process, by their id.
#[derive(Default)]
struct Threads {
    open: BTreeMap<u32, Thread>,
    /// The one that the system lists last. New ones come after it.
    last: Option<u32>,
}

impl Threads {
    /// Opens the threads that were started since the last call. It asks the system once when there are none, so it can be
    /// done at every tick, and a thread that lives shortly is seen.
    fn add_new(&mut self, process: HANDLE) {
        let rights = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION;
        loop {
            let last = self.last.and_then(|id| self.open.get(&id)).map_or(null_mut(), |thread| thread.handle.raw());
            let mut next = null_mut();
            // SAFETY: the process is open, `last` is null or a thread that `self` keeps open, and `next` is a valid
            // place for a handle.
            if unsafe { NtGetNextThread(process, last, rights, 0, 0, &mut next) } < 0 {
                return;
            }
            let Some(handle) = Handle::new(next) else { return };
            // SAFETY: the handle is open.
            let id = unsafe { GetThreadId(next) };
            self.last = Some(id);
            // One that is known already keeps its cycles; the new handle is where the search goes on.
            if let Some(known) = self.open.get_mut(&id) {
                known.handle = handle;
            } else {
                self.open.insert(id, Thread { handle, cycles: 0, stack_end: stack_end(process, next) });
            }
        }
    }

    /// Closes the threads that have ended.
    fn clear_ended(&mut self, process: HANDLE) {
        // The system lists an ended thread as long as a handle to it is open.
        self.open.retain(|_, thread| {
            let mut code = 0;
            // SAFETY: the handle is open and may query the thread, and `code` is a valid place for the answer.
            unsafe { GetExitCodeThread(thread.handle.raw(), &mut code) != 0 && code == STILL_ACTIVE as u32 }
        });
        let mut before = std::mem::take(self);
        self.add_new(process);
        for (id, thread) in &mut self.open {
            thread.cycles = before.open.remove(id).map_or(0, |known| known.cycles);
        }
    }
}

/// Reads the thread, if it ran since the last tick. A thread is stopped, read and let go. While it runs, the system does
/// not count its cycles, so they are only right while it is stopped. Nothing here may allocate or lock: the thread is to
/// be stopped as shortly as can be.
fn stop(process: HANDLE, thread: &mut Thread, since: u64, reading: &mut Reading) -> bool {
    let handle = &thread.handle;
    // WHY: to be stopped, a waiting thread has to run first. Where the program is busy on all the processors it may use,
    // that takes until its turn comes, 100 ms and more.
    if waits(handle.raw()) {
        thread.cycles = handle.thread_cycles().unwrap_or(thread.cycles);
        return false;
    }
    // SAFETY: the handle is open with the right to suspend and resume.
    if unsafe { SuspendThread(handle.raw()) } == u32::MAX {
        return false;
    }
    let context = &mut reading.context.0;
    context.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
    // SAFETY: the context is aligned and ours alone, and the handle may read it.
    let cycles = if unsafe { GetThreadContext(handle.raw(), context) } == 0 { None } else { handle.thread_cycles() };
    let ran = cycles.is_some_and(|cycles| {
        let ran = cycles.saturating_sub(std::mem::replace(&mut thread.cycles, cycles));
        ran.saturating_mul(RAN) >= since
    });
    reading.copied = 0;
    if ran {
        let size = stack_size(context.Rsp, thread.stack_end);
        if let Some(into) = reading.stack.get_mut(..size) {
            reading.copied = read(process, context.Rsp, into);
        }
    }
    // SAFETY: undoes the suspension above, whether or not the reads worked.
    unsafe { ResumeThread(handle.raw()) };
    ran
}

/// How much to copy from the stack pointer on. A pointer that is not in the stack of the thread, as in a fiber, is good
/// for the rest of its page only.
fn stack_size(pointer: u64, end: u64) -> usize {
    let left = end.checked_sub(pointer).filter(|&left| left < 1 << 32).unwrap_or(PAGE - pointer % PAGE);
    usize::try_from(left).unwrap_or(STACK).min(STACK)
}

fn covered(modules: &BTreeMap<u64, Module>, address: u64) -> bool {
    modules.range(..=address).next_back().is_some_and(|(&base, module)| address - base < module.size)
}

/// Adds the modules that are loaded now. Those from before stay, also when they are unloaded by now.
fn add_modules(process: HANDLE, modules: &mut BTreeMap<u64, Module>, seen: &mut dyn FnMut(Seen<'_>)) {
    let mut handles: Vec<HMODULE> = vec![null_mut(); 1024];
    // Again with more room when there are more, a few times only, as the program can load on.
    for _ in 0..3 {
        let size = (handles.len() * size_of::<HMODULE>()) as u32;
        let mut needed = 0;
        // SAFETY: the array has `size` bytes. It fails while the program is still being loaded.
        if unsafe { EnumProcessModulesEx(process, handles.as_mut_ptr(), size, &mut needed, LIST_MODULES_ALL) } == 0 {
            return;
        }
        let count = needed as usize / size_of::<HMODULE>();
        let room = handles.len();
        handles.resize(count, null_mut());
        if count <= room {
            break;
        }
    }
    let mut name = Vec::new();
    for module in handles {
        let mut info = MODULEINFO::default();
        let size = size_of::<MODULEINFO>() as u32;
        // SAFETY: the structure has the size that is given; a module that is gone makes the call fail.
        if unsafe { GetModuleInformation(process, module, &mut info, size) } == 0 {
            continue;
        }
        let base = info.lpBaseOfDll as u64;
        let size = u64::from(info.SizeOfImage);
        if modules.get(&base).is_some_and(|known| known.size == size) {
            continue;
        }
        name.resize(32_768, 0);
        // SAFETY: the buffer has the length that is given.
        let length = unsafe { GetModuleFileNameExW(process, module, name.as_mut_ptr(), name.len() as u32) };
        if let Some(path) = name.get(..length as usize).filter(|path| !path.is_empty()) {
            let module = Module { path: OsString::from_wide(path).into(), base, size };
            seen(Seen::Module(&module));
            modules.insert(base, module);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_vary_by_a_quarter() {
        let mut random = 1;
        let waits: Vec<i64> = (0..1000).map(|_| -due_time(Duration::from_millis(1), &mut random)).collect();
        assert!(waits.iter().all(|wait| (7_500..=12_500).contains(wait)));
        assert!(waits.iter().any(|&wait| wait < 9_000) && waits.iter().any(|&wait| wait > 11_000));
    }

    #[test]
    fn extreme_intervals_stay_negative() {
        let mut random = 1;
        assert!((-1_250..=-750).contains(&due_time(Duration::ZERO, &mut random)));
        assert!(due_time(Duration::MAX, &mut random) < 0);
    }

    #[test]
    fn lists_are_taken_less_often_as_time_passes() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut due = Due::new(Duration::from_millis(100));
        assert!(due.take(at(0), false));
        assert!(!due.take(at(1), false));
        assert!(due.take(at(2), false));
        assert!(!due.take(at(5), false));
        for millis in 1..20 {
            due.take(at(millis * 200), false);
        }
        assert!(!due.take(at(3_850), false));
        assert!(due.take(at(3_850), true));
    }

    #[test]
    fn an_address_is_in_a_module_up_to_its_size() {
        let module = Module { path: "a.dll".into(), base: 0x1000, size: 0x100 };
        let modules = BTreeMap::from([(module.base, module)]);
        assert!(!covered(&modules, 0xfff));
        assert!(covered(&modules, 0x1000));
        assert!(covered(&modules, 0x10ff));
        assert!(!covered(&modules, 0x1100));
    }

    #[test]
    fn the_stack_is_copied_up_to_its_end() {
        assert_eq!(stack_size(0x1_0000, 0x1_0100), 0x100);
        assert_eq!(stack_size(0x1_0000, 0x100_0000), STACK);
        assert_eq!(stack_size(0x1_0ff0, 0), 0x10);
        assert_eq!(stack_size(0x1_0ff0, u64::MAX), 0x10);
    }

    #[test]
    fn a_missing_program_is_not_started() {
        let program = Program { path: "no-such-program-asmway.exe".into(), args: Vec::new(), cores: None };
        let sampled = sample(&program, Duration::from_millis(1), &mut |_| {});
        assert_eq!(sampled, Err(WatchError::Failed("start the program", 2)));
    }

    #[test]
    fn counting_with_or_without_the_right_still_samples_the_program() {
        let program = Program { path: "cmd.exe".into(), args: vec!["/c".into(), "exit".into()], cores: None };
        let counted = sample_counted(&program, Duration::from_millis(1), &mut |_| {}).map(|(_, counters)| counters);
        assert!(matches!(
            counted,
            Ok(Ok(_) | Err(WatchError::NotAllowed | WatchError::NoCounters | WatchError::Failed(..)))
        ));
    }
}
