//! Stops the threads of a program at intervals.

use std::arch::x86_64::_rdtsc;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HANDLE, HMODULE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, GetThreadContext};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleFileNameExW, GetModuleInformation, LIST_MODULES_ALL, MODULEINFO,
};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread, GetThreadId, INFINITE,
    ResumeThread, SetThreadPriority, SetWaitableTimer, SuspendThread, THREAD_GET_CONTEXT, THREAD_PRIORITY_HIGHEST,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME, TIMER_ALL_ACCESS, WaitForMultipleObjects,
};

use super::etw::Counting;
use super::process::{Handle, Process, failed};
use crate::{Counter, Module, Program, Sampled, WatchError};

/// A thread that ran for less than one part in this many of the time since the last tick counts as waiting. Being
/// stopped costs a thread some cycles itself, so every waiting thread would otherwise look as if it ran.
const RAN: u64 = 20;

/// How often the threads are listed at least.
const THREADS_EVERY: Duration = Duration::from_millis(50);
const MODULES_EVERY: Duration = Duration::from_millis(250);
/// How soon the modules may be listed again for an address that is in none of them.
const MODULES_URGENT: Duration = Duration::from_millis(20);

struct Thread {
    handle: Handle,
    /// What it had run when it was last looked at.
    cycles: u64,
}

// WHY: GetThreadContext needs the structure on a multiple of 16, which its declaration does not say.
#[repr(C, align(16))]
struct Context(CONTEXT);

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

pub(crate) fn sample(program: &Program, interval: Duration) -> Result<Sampled, WatchError> {
    watch(&Process::start(program)?, interval)
}

pub(crate) fn sample_counted(
    program: &Program,
    interval: Duration,
) -> Result<(Sampled, Result<Vec<Counter>, WatchError>), WatchError> {
    let process = Process::start(program)?;
    let counting = Counting::start(process.id(), process.main_thread_id());
    let sampled = watch(&process, interval)?;
    Ok((sampled, counting.and_then(Counting::finish)))
}

/// Lets the started program run, and samples it until it ends.
fn watch(process: &Process, interval: Duration) -> Result<Sampled, WatchError> {
    let timer = timer()?;
    // SAFETY: all of CONTEXT is integers, and unions and arrays of integers, so zero is a value of it.
    let mut context = Context(unsafe { std::mem::zeroed() });
    let mut threads = BTreeMap::new();
    let mut modules = BTreeMap::new();
    let mut hits = Vec::new();
    let mut threads_due = Due::new(THREADS_EVERY);
    let mut modules_due = Due::new(MODULES_EVERY);
    let mut last = 0;
    let mut random = 0x9e37_79b9_7f4a_7c15;
    // SAFETY: the handle of the calling thread is always there. A failure only means more waiting.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    process.resume()?;
    while !ended_before_tick(process, &timer, due_time(interval, &mut random))? {
        let now = Instant::now();
        if threads_due.take(now, false) {
            list_threads(process.raw(), &mut threads);
        }
        // The system counts the cycles of threads with the same clock.
        // SAFETY: every x86-64 processor has the instruction.
        let clock = unsafe { _rdtsc() };
        let since = clock.saturating_sub(std::mem::replace(&mut last, clock));
        let mut unknown = false;
        for thread in threads.values_mut() {
            if let Some(address) = stop(thread, since, &mut context) {
                unknown |= !covered(&modules, address);
                hits.push(address);
            }
        }
        // While the program still runs: once it has ended its modules cannot be listed.
        if modules_due.take(now, unknown) {
            add_modules(process.raw(), &mut modules);
        }
    }
    Ok(Sampled { modules: modules.into_values().collect(), hits })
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
}

/// Opens the new threads of the process and drops those that are gone.
fn list_threads(process: HANDLE, threads: &mut BTreeMap<u32, Thread>) {
    let rights = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION;
    let mut before = std::mem::take(threads);
    let mut last = null_mut();
    loop {
        let mut next = null_mut();
        // SAFETY: the process is open, `last` is null or a thread that `threads` keeps open, and `next` is a valid place
        // for a handle.
        if unsafe { NtGetNextThread(process, last, rights, 0, 0, &mut next) } < 0 {
            return;
        }
        let Some(handle) = Handle::new(next) else { return };
        last = next;
        // SAFETY: the handle is open.
        let id = unsafe { GetThreadId(next) };
        // The new handle is kept, not the old one, as it is where the search goes on.
        let cycles = before.remove(&id).map_or(0, |known| known.cycles);
        if threads.insert(id, Thread { handle, cycles }).is_some() {
            return;
        }
    }
}

/// Where the thread is, if it ran since the last tick.
fn stop(thread: &mut Thread, since: u64, context: &mut Context) -> Option<u64> {
    let (address, cycles) = position(&thread.handle, context)?;
    let ran = cycles.saturating_sub(std::mem::replace(&mut thread.cycles, cycles));
    (ran.saturating_mul(RAN) >= since).then_some(address)
}

/// Stops the thread, reads its instruction pointer and the cycles it has run, and lets it go on. While a thread runs,
/// the system does not count its cycles, so they are only right while it is stopped. Nothing here may allocate or lock: the thread is
/// to be stopped as shortly as can be.
fn position(thread: &Handle, context: &mut Context) -> Option<(u64, u64)> {
    // SAFETY: the handle is open with the right to suspend and resume.
    if unsafe { SuspendThread(thread.raw()) } == u32::MAX {
        return None;
    }
    context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
    // SAFETY: the context is aligned and ours alone, and the handle may read it.
    let read = unsafe { GetThreadContext(thread.raw(), &mut context.0) };
    let cycles = thread.thread_cycles();
    // SAFETY: undoes the suspension above, whether or not the read worked.
    unsafe { ResumeThread(thread.raw()) };
    if read == 0 { None } else { Some((context.0.Rip, cycles?)) }
}

fn covered(modules: &BTreeMap<u64, Module>, address: u64) -> bool {
    modules.range(..=address).next_back().is_some_and(|(&base, module)| address - base < module.size)
}

/// Adds the modules that are loaded now. Those from before stay, also when they are unloaded by now.
fn add_modules(process: HANDLE, modules: &mut BTreeMap<u64, Module>) {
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
            modules.insert(base, Module { path: OsString::from_wide(path).into(), base, size });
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
    fn a_missing_program_is_not_started() {
        let program = Program { path: "no-such-program-asmway.exe".into(), args: Vec::new() };
        let sampled = sample(&program, Duration::from_millis(1));
        assert_eq!(sampled, Err(WatchError::Failed("start the program", 2)));
    }

    #[test]
    fn counting_with_or_without_the_right_still_samples_the_program() {
        let program = Program { path: "cmd.exe".into(), args: vec!["/c".into(), "exit".into()] };
        let counted = sample_counted(&program, Duration::from_millis(1)).map(|(_, counters)| counters);
        assert!(matches!(
            counted,
            Ok(Ok(_) | Err(WatchError::NotAllowed | WatchError::NoCounters | WatchError::Failed(..)))
        ));
    }
}
