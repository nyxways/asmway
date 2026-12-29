//! Stops the threads of a program at intervals.

use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::ptr::null_mut;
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
    watch(&mut process, interval, seen, None)
}

pub(crate) fn sample_counted(
    program: &Program,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
) -> Result<(Sampled, Result<Counts, WatchError>), WatchError> {
    let mut process = Process::start_traced(program)?;
    let mut counting = Counting::start(process.id());
    let sampled = watch(&mut process, interval, seen, counting.as_mut().ok())?;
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

/// Lets the program run that has not been entered, and samples it until it ends.
fn watch(
    process: &mut Process,
    interval: Duration,
    seen: &mut dyn FnMut(Seen<'_>),
    mut counting: Option<&mut Counting>,
) -> Result<Sampled, WatchError> {
    let id = process.id();
    let timer = Timer::new()?;
    process.enter()?;
    let mut known = Known { process: id, modules: BTreeMap::new(), mappings: Vec::new(), looked: None };
    known.look(seen);
    let mut threads = BTreeMap::from([(id, Thread::new(id, id))]);
    let mut stack = vec![0; STACK];
    let mut hits = Vec::new();
    let mut code = Copies::default();
    let mut random = 0x9e37_79b9_7f4a_7c15;
    let mut next = Instant::now();
    let started = Instant::now();
    process.go_on(id, 0);
    while process.time().is_none() {
        let now = Instant::now();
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
    let time = process.time().unwrap_or_default();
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
