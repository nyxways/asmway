//! Stops the threads of a program at intervals.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use libc::{c_int, pid_t};

use super::counters::Counting;
use super::modules::{Mapping, mappings, modules};
use super::process::{Change, Process, Stop, Why, failed, numbered, read, registers};
use crate::code::Copies;
use crate::{Counts, Module, Program, Sampled, Seen, Stopped, WatchError};

/// A thread that ran for less than one part in this many of an interval since it was last looked at counts as waiting.
const RAN: u32 = 20;
const MODULES_EVERY: Duration = Duration::from_millis(250);
/// A program loads most of its files when it starts, so they are listed again each time that it has got older by one part
/// in this many.
const YOUNG: u32 = 8;
/// How soon the modules may be listed again for an address that is in none of them.
const MODULES_URGENT: Duration = Duration::from_millis(20);
/// How much of a stack is copied at most. Compilers and other deep recursions go past 256 KB.
const STACK: usize = 1 << 20;
const PAGE: u64 = 4096;

pub(crate) fn sample(
    program: &Program,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
) -> Result<Sampled, WatchError> {
    let mut process = Process::start_traced(program)?;
    watch(&mut process, interval, seen, None, None)
}

/// Set when the person asks to stop watching a program that was not started here.
static ASKED_TO_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn ask_to_stop(_: c_int) {
    ASKED_TO_STOP.store(true, Ordering::Relaxed);
}

/// Of a program that already ran.
struct Attached {
    threads: Vec<pid_t>,
    duration: Duration,
}

pub(crate) fn sample_running(
    id: u32,
    duration: Duration,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
) -> Result<Sampled, WatchError> {
    const WHAT: &str = "attach to the process";
    let id = pid_t::try_from(id).map_err(|_| WatchError::Failed(WHAT, libc::ESRCH as u32))?;
    let (mut process, threads) = Process::attach(id)?;
    ASKED_TO_STOP.store(false, Ordering::Relaxed);
    // SAFETY: all of the structure is integers and pointers, so zero is a value of it.
    let (mut action, mut before): (libc::sigaction, libc::sigaction) = unsafe { std::mem::zeroed() };
    // So that Ctrl+C ends the watching and the report is still made. Without SA_RESTART, so that a wait ends.
    action.sa_sigaction = ask_to_stop as extern "C" fn(c_int) as usize;
    // SAFETY: both are live values, and the handler only stores a flag.
    unsafe { libc::sigaction(libc::SIGINT, &action, &mut before) };
    let sampled = watch(&mut process, interval, seen, None, Some(Attached { threads, duration }));
    // SAFETY: puts back what was there.
    unsafe { libc::sigaction(libc::SIGINT, &before, null_mut()) };
    sampled
}

/// Stops each thread once more and lets it go.
fn detach(process: &mut Process, threads: BTreeMap<pid_t, Thread>) {
    let mut left: BTreeSet<pid_t> = threads.into_keys().collect();
    let mut gone = BTreeSet::new();
    for &thread in &left {
        process.ask(thread);
    }
    while !left.is_empty() {
        match process.wait() {
            Ok(None) => {}
            Ok(Some(Change::Ended(thread))) => {
                left.remove(&thread);
            }
            Ok(Some(Change::Stopped(stop))) => {
                // A thread that it made just now is traced too, and stops by itself.
                if let Why::Thread(made) = stop.why
                    && !gone.contains(&made)
                {
                    left.insert(made);
                }
                let signal = if let Why::Signal(signal) = stop.why { signal } else { 0 };
                process.detach(stop.thread, signal);
                left.remove(&stop.thread);
                gone.insert(stop.thread);
            }
            // There is no thread left that we trace.
            Err(_) => return,
        }
    }
}

pub(crate) fn sample_counted(
    program: &Program,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
) -> Result<(Sampled, Result<Counts, WatchError>), WatchError> {
    let mut process = Process::start_traced(program)?;
    let mut counting = Counting::start(process.id());
    let sampled = watch(&mut process, interval, seen, counting.as_mut().ok(), None)?;
    Ok((sampled, counting.map(Counting::finish)))
}

struct Thread {
    /// Files of the system that say whether it runs, and for how long it has.
    state: Option<File>,
    times: Option<File>,
    /// What it had run when it was last looked at.
    ran: Duration,
    /// It was asked to stop and has not done so yet.
    asked: bool,
    /// The memory that its stack is in.
    stack: (u64, u64),
}

impl Thread {
    fn new(process: pid_t, thread: pid_t) -> Self {
        let open = |name| File::open(format!("/proc/{process}/task/{thread}/{name}")).ok();
        let mut new =
            Self { state: open("stat"), times: open("schedstat"), ran: Duration::ZERO, asked: false, stack: (0, 0) };
        new.ran = new.time().unwrap_or_default();
        new
    }

    /// Whether it runs, or would if a processor were free.
    fn busy(&self) -> bool {
        let mut text = [0; 128];
        let count = self.state.as_ref().and_then(|file| file.read_at(&mut text, 0).ok()).unwrap_or_default();
        busy(text.get(..count).unwrap_or_default())
    }

    /// For how long it has run. While it runs, the system is up to some milliseconds behind. `None` where the system does
    /// not count it.
    fn time(&self) -> Option<Duration> {
        let mut text = [0; 64];
        let count = self.times.as_ref()?.read_at(&mut text, 0).ok()?;
        first_number(text.get(..count)?).map(Duration::from_nanos)
    }
}

/// From a line like `12 (a name) R 1 …`, where the name can hold anything.
fn busy(line: &[u8]) -> bool {
    let after = line.iter().rposition(|&byte| byte == b')');
    after.and_then(|at| line.get(at + 2)) == Some(&b'R')
}

fn first_number(text: &[u8]) -> Option<u64> {
    std::str::from_utf8(text).ok()?.split_ascii_whitespace().next()?.parse().ok()
}

/// Sends a signal to this thread again and again, which ends a wait.
struct Timer(libc::timer_t);

impl Timer {
    fn new() -> Result<Self, WatchError> {
        const WHAT: &str = "create a timer";
        extern "C" fn nothing(_: c_int) {}
        let signal = libc::SIGRTMIN() + 4;
        // SAFETY: all of both structures is integers and pointers, so zero is a value of them.
        let (mut action, mut event): (libc::sigaction, libc::sigevent) = unsafe { std::mem::zeroed() };
        // Without SA_RESTART, so that a wait ends.
        action.sa_sigaction = nothing as extern "C" fn(c_int) as usize;
        event.sigev_notify = libc::SIGEV_THREAD_ID;
        event.sigev_signo = signal;
        // SAFETY: the call has no preconditions.
        event.sigev_notify_thread_id = unsafe { libc::gettid() };
        let mut timer = null_mut();
        // SAFETY: the pointers are to live values, and the handler does nothing.
        let made = unsafe {
            libc::sigaction(signal, &action, null_mut()) == 0
                && libc::timer_create(libc::CLOCK_MONOTONIC, &mut event, &mut timer) == 0
        };
        if made { Ok(Self(timer)) } else { Err(failed(WHAT)) }
    }

    /// The first signal comes after `wait`. Another follows each `wait` later, for one that came just before the wait
    /// began.
    fn set(&self, wait: Duration) {
        let wait = timespec(wait);
        let times = libc::itimerspec { it_interval: wait, it_value: wait };
        // SAFETY: the timer is ours and the times are a live value.
        unsafe { libc::timer_settime(self.0, 0, &times, null_mut()) };
    }
}

fn timespec(time: Duration) -> libc::timespec {
    // SAFETY: all of it is integers, so zero is a value of it.
    let mut spec: libc::timespec = unsafe { std::mem::zeroed() };
    spec.tv_sec = time.as_secs().try_into().unwrap_or_default();
    spec.tv_nsec = time.subsec_nanos().into();
    spec
}

impl Drop for Timer {
    fn drop(&mut self) {
        // SAFETY: the timer is ours and is not used after this.
        unsafe { libc::timer_delete(self.0) };
    }
}

/// What a program has loaded, as far as it was looked up.
struct Known {
    process: pid_t,
    modules: BTreeMap<u64, Module>,
    mappings: Vec<Mapping>,
    looked: Option<Instant>,
}

impl Known {
    fn covers(&self, address: u64) -> bool {
        self.modules.range(..=address).next_back().is_some_and(|(&base, module)| address - base < module.size)
    }

    /// Those from before stay, also when they are unloaded by now.
    fn look(&mut self, seen: &mut dyn FnMut(Seen<'_>)) {
        self.looked = Some(Instant::now());
        let mappings = mappings(self.process);
        if mappings.is_empty() {
            return;
        }
        for module in modules(&mappings) {
            if self.modules.get(&module.base) != Some(&module) {
                seen(Seen::Module(&module));
                self.modules.insert(module.base, module);
            }
        }
        self.mappings = mappings;
    }

    fn older_than(&self, age: Duration) -> bool {
        self.looked.is_none_or(|looked| looked.elapsed() >= age)
    }

    fn around(&self, address: u64) -> Option<(u64, u64)> {
        let at = self.mappings.partition_point(|m| m.start <= address).checked_sub(1)?;
        self.mappings.get(at).filter(|m| address < m.end).map(|m| (m.start, m.end))
    }
}

/// Samples the program until it ends. One that has not been entered is let run first; an attached one is watched for the
/// time that was asked for, or until a wish to stop, and let go.
fn watch(
    process: &mut Process,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
    mut counting: Option<&mut Counting>,
    attached: Option<Attached>,
) -> Result<Sampled, WatchError> {
    let id = process.id();
    let timer = Timer::new()?;
    if attached.is_none() {
        process.enter()?;
    }
    let mut known = Known { process: id, modules: BTreeMap::new(), mappings: Vec::new(), looked: None };
    known.look(seen);
    let listed = attached.as_ref().map_or_else(|| vec![id], |attached| attached.threads.clone());
    let mut threads: BTreeMap<pid_t, Thread> =
        listed.into_iter().map(|thread| (thread, Thread::new(id, thread))).collect();
    let mut stack = vec![0; STACK];
    let mut hits = Vec::new();
    let mut code = Copies::default();
    let mut random = 0x9e37_79b9_7f4a_7c15;
    let mut next = Instant::now();
    let started = Instant::now();
    // Only what it takes while it is watched is its time here.
    let before = if attached.is_some() { process.taken().unwrap_or_default() } else { Duration::ZERO };
    let until = attached.as_ref().map(|attached| started + attached.duration);
    if attached.is_none() {
        process.go_on(id, 0);
    }
    while process.time().is_none() {
        let now = Instant::now();
        if until.is_some_and(|until| now >= until || ASKED_TO_STOP.load(Ordering::Relaxed)) {
            break;
        }
        if now >= next {
            for (&thread, state) in &mut threads {
                if !state.asked && state.busy() {
                    state.asked = process.ask(thread);
                }
            }
            if let Some(counting) = counting.as_deref_mut() {
                counting.collect();
            }
            if known.older_than(MODULES_EVERY.min(started.elapsed() / YOUNG)) {
                known.look(seen);
            }
            let wait = varied(interval, &mut random);
            next = now + wait;
            timer.set(wait);
        }
        let stop = match process.wait()? {
            None => continue,
            Some(Change::Ended(thread)) => {
                threads.remove(&thread);
                continue;
            }
            Some(Change::Stopped(stop)) => stop,
        };
        if let Why::Thread(made) = stop.why {
            threads.entry(made).or_insert_with(|| Thread::new(id, made));
        }
        let state = threads.entry(stop.thread).or_insert_with(|| Thread::new(id, stop.thread));
        if stop.why != Why::Asked {
            // WHY: any other stop takes the one that we asked for with it, so it is to be asked for again. A JVM and .NET
            // stop with signals all the time.
            state.asked = false;
            process.pass(stop);
            continue;
        }
        if !std::mem::take(&mut state.asked) {
            process.pass(stop);
            continue;
        }
        let found = look_at(id, stop, state, interval, &known, &mut stack);
        process.pass(stop);
        if let Some((address, registers, copied)) = found {
            if !known.covers(address) && known.older_than(MODULES_URGENT) {
                known.look(seen);
            }
            let read_from = |at, into: &mut [u8]| {
                read(id, at, into);
            };
            if !known.covers(address) {
                code.take(address, read_from, seen);
            }
            hits.push(address);
            let stack = stack.get(..copied).unwrap_or_default();
            code.refresh(stack, read_from, seen);
            seen(Seen::Stopped(Stopped { address, registers, stack }));
        }
    }
    let time = process.taken().unwrap_or_default().saturating_sub(before);
    if attached.is_some() && process.time().is_none() {
        detach(process, threads);
    }
    Ok(Sampled { modules: known.modules.into_values().collect(), hits, time })
}

/// Where the stopped thread is, its registers, and how much of its stack was copied. `None` when it has not run since it
/// was last looked at. It is to be stopped as shortly as can be.
fn look_at(
    process: pid_t,
    stop: Stop,
    thread: &mut Thread,
    interval: Duration,
    known: &Known,
    stack: &mut [u8],
) -> Option<(u64, [u64; 16], usize)> {
    if let Some(time) = thread.time() {
        let ran = time.saturating_sub(std::mem::replace(&mut thread.ran, time));
        if ran * RAN < interval {
            return None;
        }
    }
    let registers = registers(stop.thread)?;
    let pointer = registers.rsp;
    if !(thread.stack.0..thread.stack.1).contains(&pointer) {
        // The stack of a new thread is not in the list that we have.
        let around = known.around(pointer);
        thread.stack = around.or_else(|| around_now(process, pointer)).unwrap_or((pointer, pointer));
    }
    // Without a stack that we know, the rest of its page.
    let left = thread.stack.1.checked_sub(pointer).filter(|&left| left > 0).unwrap_or(PAGE - pointer % PAGE);
    let size = usize::try_from(left).unwrap_or(STACK).min(stack.len());
    let copied = read(process, pointer, stack.get_mut(..size)?);
    Some((registers.rip, numbered(&registers), copied))
}

fn around_now(process: pid_t, address: u64) -> Option<(u64, u64)> {
    let known = Known { process, modules: BTreeMap::new(), mappings: mappings(process), looked: None };
    known.around(address)
}

/// The time to the next tick. It varies by a quarter each way, so that the ticks do not beat with a period of the
/// program.
fn varied(interval: Duration, random: &mut u64) -> Duration {
    // Xorshift.
    *random ^= *random << 13;
    *random ^= *random >> 7;
    *random ^= *random << 17;
    let base = u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX).clamp(100_000, 1 << 50);
    Duration::from_nanos(base - base / 4 + *random % (base / 2 + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::process::tests::{busy as busy_program, program};

    const EVERY: Duration = Duration::from_millis(1);

    #[test]
    fn a_line_says_whether_a_thread_runs() {
        assert!(busy(b"12 (sh) R 1 2"));
        assert!(!busy(b"12 (sh) S 1 2"));
        assert!(!busy(b"12 (a) R (b) S 1"));
        assert!(!busy(b""));
        assert!(!busy(b"12 (sh)"));
        assert_eq!(first_number(b"123 4 5\n"), Some(123));
        assert_eq!(first_number(b""), None);
    }

    #[test]
    fn the_time_to_the_next_tick_varies() {
        let mut random = 1;
        let waits: Vec<_> = (0..100).map(|_| varied(EVERY, &mut random)).collect();
        assert!(waits.iter().all(|wait| (750..=1250).contains(&wait.as_micros())));
        assert!(waits.iter().collect::<std::collections::BTreeSet<_>>().len() > 50);
    }

    #[test]
    fn a_busy_program_is_stopped_in_its_code() {
        let (mut stops, mut files) = (0, Vec::new());
        let run = sample(&busy_program(), EVERY, &mut |seen| match seen {
            Seen::Module(module) => files.push(module.clone()),
            Seen::Code { .. } => {}
            Seen::Stopped(stopped) => {
                assert!(!stopped.stack.is_empty());
                stops += 1;
            }
        })
        .unwrap();
        assert_eq!(stops, run.hits.len());
        assert!(run.modules.iter().all(|module| files.contains(module)));
        // A busy machine lets fewer ticks through, never more.
        let most = run.time.as_millis() as usize * 2;
        assert!((5..=most).contains(&stops), "{stops} stops, at most {most}");
        let inside = |hit: &&u64| run.modules.iter().any(|m| hit.checked_sub(m.base).is_some_and(|at| at < m.size));
        assert!(run.hits.iter().filter(inside).count() * 10 >= stops * 9);
    }

    #[test]
    fn a_waiting_program_is_left_alone() {
        let run = sample(&program("/bin/sleep", &["0.2"]), EVERY, &mut |_| ()).unwrap();
        assert!(run.hits.len() < 20 && run.time < Duration::from_millis(100), "{run:?}");
    }

    #[test]
    fn signals_reach_the_program() {
        let script = "trap 'i=9' USR1; i=0; kill -USR1 $$; [ $i = 9 ] && while [ $i -lt 100000 ]; do i=$((i+1)); done";
        let run = sample(&program("/bin/sh", &["-c", script]), EVERY, &mut |_| ()).unwrap();
        assert!(run.hits.len() > 5, "{}", run.hits.len());
        // One that stops itself goes on with SIGCONT.
        let script = "(sleep 0.1; kill -CONT $$) & kill -STOP $$";
        assert!(sample(&program("/bin/sh", &["-c", script]), EVERY, &mut |_| ()).is_ok());
    }
}
