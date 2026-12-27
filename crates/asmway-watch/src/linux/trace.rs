//! Runs one function instruction by instruction, as a debugger.

use std::collections::{BTreeSet, VecDeque};
use std::ptr::null_mut;

use libc::{c_void, pid_t, user_regs_struct};

use super::modules::{mappings, modules};
use super::process::{Change, Process, Stop, Why, failed, numbered, read, registers};
use crate::{Go, Halt, Module, Program, Step, WatchError};

const INT3: u8 = 0xcc;
/// The `si_code` of a stop at a breakpoint instruction.
const SI_KERNEL: i32 = 0x80;

#[derive(Clone, Copy)]
struct Breakpoint {
    address: u64,
    original: u8,
}

#[derive(Clone, Copy)]
enum Phase {
    /// The function has not been called.
    Entry,
    /// The traced thread runs one instruction at a time.
    Stepping,
    /// The traced thread runs freely until it reaches the breakpoint with at least this rsp.
    Running { rsp: u64 },
}

struct Tracer<'a> {
    seen: &'a mut dyn FnMut(&Halt<'_>) -> Go,
    modules: Vec<Module>,
    /// Where the module of the function is.
    base: u64,
    /// The last halt.
    last: Step,
    again: bool,
    process: Process,
    threads: BTreeSet<pid_t>,
    /// Stops of threads that were held back before they were looked at.
    waiting: VecDeque<Stop>,
    armed: Option<Breakpoint>,
    /// Every address that had a breakpoint: a thread can have hit one before its removal.
    planted: BTreeSet<u64>,
    /// The number of the call to follow, from 1, and the calls seen so far.
    call: u64,
    calls: u64,
    thread: Option<pid_t>,
    entry_rsp: u64,
    phase: Phase,
    /// Every thread runs one instruction at a time once the call is there.
    all: bool,
}

pub(crate) fn follow(
    program: &Program,
    module: &str,
    offset: u64,
    call: u64,
    all: bool,
    seen: &mut dyn FnMut(&Halt<'_>) -> Go,
) -> Result<(), WatchError> {
    let mut process = Process::start_traced(program)?;
    process.enter()?;
    let id = process.id();
    let named = |path: &std::path::Path| path.file_name().is_some_and(|name| name == module);
    let modules = modules(&mappings(id));
    let Some(base) = modules.iter().find(|own| named(&own.path)).map(|own| own.base) else {
        return Err(WatchError::NotReached);
    };
    let mut tracer = Tracer {
        seen,
        modules,
        base,
        last: Step::default(),
        again: false,
        process,
        threads: BTreeSet::from([id]),
        waiting: VecDeque::new(),
        armed: None,
        planted: BTreeSet::new(),
        call,
        calls: 0,
        thread: None,
        entry_rsp: 0,
        phase: Phase::Entry,
        all,
    };
    tracer.arm(id, base.wrapping_add(offset))?;
    tracer.process.go_on(id, 0);
    while !tracer.next()? {}
    Ok(())
}

impl Tracer<'_> {
    /// Handles what happens next. True when the call is over.
    fn next(&mut self) -> Result<bool, WatchError> {
        let stop = match self.waiting.pop_front() {
            Some(stop) => stop,
            None => match self.process.wait()? {
                None => return Ok(false),
                Some(Change::Stopped(stop)) => stop,
                Some(Change::Ended(thread)) => {
                    self.threads.remove(&thread);
                    if self.thread == Some(thread) {
                        return Ok(true);
                    }
                    return match self.process.time() {
                        Some(_) if self.thread.is_none() => Err(WatchError::NotReached),
                        ended => Ok(ended.is_some()),
                    };
                }
            },
        };
        let thread = stop.thread;
        self.threads.insert(thread);
        let all = self.all && self.thread.is_some();
        let stepping = all || self.thread == Some(thread) && matches!(self.phase, Phase::Stepping);
        match stop.why {
            Why::Signal(libc::SIGTRAP) => {
                let mut registers = known(thread)?;
                let at = registers.rip.wrapping_sub(1);
                if self.planted.contains(&at) && trap_code(thread) == SI_KERNEL {
                    registers.rip = at;
                    return self.breakpoint(thread, registers);
                }
                if stepping {
                    return self.step(thread, registers);
                }
            }
            // Into the handler, which is followed too.
            Why::Signal(signal) if all => {
                single_step(thread, signal);
                return Ok(false);
            }
            Why::Signal(_) if stepping => self.interrupted(thread)?,
            Why::Asked | Why::Event | Why::Thread(_) if stepping => {
                single_step(thread, 0);
                return Ok(false);
            }
            _ => {}
        }
        self.process.pass(stop);
        Ok(false)
    }

    /// The thread is at the breakpoint, with the instruction still to run.
    fn breakpoint(&mut self, thread: pid_t, registers: user_regs_struct) -> Result<bool, WatchError> {
        set_registers(thread, &registers)?;
        // One that was hit before it was taken out only has to run the instruction.
        if self.armed.is_none_or(|armed| armed.address != registers.rip) {
            if self.all && self.thread.is_some() {
                single_step(thread, 0);
            } else {
                self.process.go_on(thread, 0);
            }
            return Ok(false);
        }
        match self.phase {
            Phase::Entry => {
                self.calls += 1;
                if self.calls >= self.call {
                    self.disarm(thread)?;
                    self.thread = Some(thread);
                    self.entry_rsp = registers.rsp;
                    // At the start of the program its libraries are not loaded yet.
                    self.modules = modules(&mappings(self.process.id()));
                    // They stop, and then run by one instruction.
                    for &other in self.threads.iter().filter(|&&other| self.all && other != thread) {
                        self.process.ask(other);
                    }
                    return self.ask(thread, &registers);
                }
            }
            Phase::Running { rsp } if self.thread == Some(thread) && registers.rsp >= rsp => {
                self.disarm(thread)?;
                return if registers.rsp > self.entry_rsp { Ok(true) } else { self.ask(thread, &registers) };
            }
            // Another thread, or a deeper call of the same function by the traced one.
            _ => {}
        }
        self.step_over(thread)?;
        Ok(false)
    }

    /// The traced thread has run one instruction.
    fn step(&mut self, thread: pid_t, registers: user_regs_struct) -> Result<bool, WatchError> {
        if self.thread == Some(thread) && registers.rsp > self.entry_rsp {
            return Ok(true);
        }
        self.ask(thread, &registers)
    }

    /// The thread is stopped before an instruction, with no breakpoint set. True when nothing more is asked for.
    fn ask(&mut self, thread: pid_t, registers: &user_regs_struct) -> Result<bool, WatchError> {
        let step = Step { address: registers.rip, registers: numbered(registers) };
        self.last = step;
        let id = self.process.id();
        let halt = Halt {
            thread: thread.unsigned_abs(),
            step,
            again: std::mem::take(&mut self.again),
            base: self.base,
            modules: &self.modules,
            alone: self.all || self.threads.len() == 1,
            read: &|address, bytes| read(id, address, bytes),
        };
        match (self.seen)(&halt) {
            Go::End => return Ok(true),
            Go::To { address, rsp } => {
                self.arm(thread, address)?;
                self.phase = Phase::Running { rsp };
                self.process.go_on(thread, 0);
            }
            Go::Step => {
                self.phase = Phase::Stepping;
                single_step(thread, 0);
            }
        }
        Ok(false)
    }

    /// A signal came before the instruction ran. Its handler runs freely, and if it goes back to the instruction, the
    /// stepping goes on there.
    fn interrupted(&mut self, thread: pid_t) -> Result<(), WatchError> {
        let address = known(thread)?.rip;
        if self.last.address == address {
            let [_, _, _, _, rsp, ..] = self.last.registers;
            self.again = true;
            self.arm(thread, address)?;
            self.phase = Phase::Running { rsp };
        }
        Ok(())
    }

    /// Runs the one instruction under the breakpoint. The others must not pass the address while it is out.
    fn step_over(&mut self, thread: pid_t) -> Result<(), WatchError> {
        let Some(armed) = self.armed else { return Ok(()) };
        let mut held = Vec::new();
        for other in self.threads.clone() {
            let stopped = other == thread || self.waiting.iter().any(|stop| stop.thread == other);
            if stopped || !self.process.ask(other) {
                continue;
            }
            match self.process.wait_thread(other)? {
                Change::Ended(_) => {
                    self.threads.remove(&other);
                }
                Change::Stopped(Stop { why: Why::Asked, .. }) => held.push(other),
                Change::Stopped(stop) => self.waiting.push_back(stop),
            }
        }
        write_byte(thread, armed.address, armed.original)?;
        let mut signals = Vec::new();
        loop {
            single_step(thread, 0);
            match self.process.wait_thread(thread)? {
                Change::Ended(_) => {
                    self.threads.remove(&thread);
                    break;
                }
                Change::Stopped(Stop { why: Why::Signal(libc::SIGTRAP), .. }) => {
                    write_byte(thread, armed.address, INT3)?;
                    break;
                }
                // Sent again below, when the instruction has run.
                Change::Stopped(Stop { why: Why::Signal(signal), .. }) => signals.push(signal),
                Change::Stopped(_) => {}
            }
        }
        for signal in signals {
            // SAFETY: plain numbers. A thread that has ended makes the call fail.
            unsafe { libc::syscall(libc::SYS_tgkill, self.process.id(), thread, signal) };
        }
        for other in held.into_iter().chain([thread]) {
            self.process.go_on(other, 0);
        }
        Ok(())
    }

    /// Through a thread that is stopped.
    fn arm(&mut self, thread: pid_t, address: u64) -> Result<(), WatchError> {
        let mut original = [0];
        if read(self.process.id(), address, &mut original) == 0 {
            return Err(failed("read the program"));
        }
        let [original] = original;
        write_byte(thread, address, INT3)?;
        self.armed = Some(Breakpoint { address, original });
        self.planted.insert(address);
        Ok(())
    }

    fn disarm(&mut self, thread: pid_t) -> Result<(), WatchError> {
        self.armed.take().map_or(Ok(()), |armed| write_byte(thread, armed.address, armed.original))
    }
}

fn known(thread: pid_t) -> Result<user_regs_struct, WatchError> {
    registers(thread).ok_or_else(|| failed("read the registers"))
}

fn set_registers(thread: pid_t, registers: &user_regs_struct) -> Result<(), WatchError> {
    // SAFETY: the thread is stopped, and the registers are a live value.
    let set = unsafe { libc::ptrace(libc::PTRACE_SETREGS, thread, null_mut::<c_void>(), registers) };
    if set == -1 { Err(failed("set the registers")) } else { Ok(()) }
}

/// With this signal unless it is 0.
fn single_step(thread: pid_t, signal: i32) {
    // SAFETY: the thread is stopped; one that was killed meanwhile makes the call fail, and its end is told next.
    unsafe { libc::ptrace(libc::PTRACE_SINGLESTEP, thread, null_mut::<c_void>(), signal as usize) };
}

/// Why the thread got its SIGTRAP.
fn trap_code(thread: pid_t) -> i32 {
    // SAFETY: all of siginfo_t is integers and pointers, so zero is a value of it.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: the call writes this structure.
    unsafe { libc::ptrace(libc::PTRACE_GETSIGINFO, thread, null_mut::<c_void>(), &mut info) };
    info.si_code
}

/// Writes also where the program itself may not.
fn write_byte(thread: pid_t, address: u64, byte: u8) -> Result<(), WatchError> {
    let place = (address & !7) as usize;
    let mut word = [0; 8];
    if read(thread, place as u64, &mut word) != word.len() {
        return Err(failed("read the program"));
    }
    if let Some(own) = word.get_mut((address & 7) as usize) {
        *own = byte;
    }
    // SAFETY: the thread is stopped, and the system checks the address in its process.
    let wrote = unsafe { libc::ptrace(libc::PTRACE_POKEDATA, thread, place, usize::from_ne_bytes(word)) };
    if wrote == -1 { Err(failed("set a breakpoint")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::process::tests::program;
    use crate::trace;

    #[inline(never)]
    extern "C" fn turns(count: u64) -> u64 {
        // Without a call, whose instructions would not be recorded.
        let (mut all, mut at) = (count, 0);
        while at < count {
            all ^= at;
            at += 1;
        }
        all
    }

    /// Also the program that the next test looks at.
    #[test]
    fn two_calls() {
        assert_eq!(turns(3), 0);
        assert_eq!(turns(7), 0);
    }

    #[test]
    fn a_call_is_recorded_by_its_number() {
        let own = std::env::current_exe().unwrap();
        let name = own.file_name().unwrap().to_str().unwrap();
        let here = modules(&mappings(std::process::id() as pid_t)).into_iter().find(|module| module.path == own);
        let offset = turns as extern "C" fn(u64) -> u64 as usize as u64 - here.unwrap().base;
        let run = |call, limit| {
            let test = "system::trace::tests::two_calls";
            trace(&program(own.to_str().unwrap(), &["--exact", test]), name, offset, call, limit)
        };
        let (first, second) = (run(1, 100_000).unwrap(), run(2, 100_000).unwrap());
        for (traced, count) in [(&first, 3), (&second, 7)] {
            let start = traced.steps.first().unwrap();
            assert_eq!(start.address, traced.base + offset);
            // rdi has the first argument.
            assert_eq!(start.registers[7], count);
            assert!(!traced.cut);
        }
        assert!(second.steps.len() > first.steps.len());
        let cut = run(1, 5).unwrap();
        assert!(cut.cut && cut.steps.len() == 5);
        assert_eq!(run(3, 10), Err(WatchError::NotReached));
        assert_eq!(trace(&program("/bin/true", &[]), "other", 0, 1, 10), Err(WatchError::NotReached));
    }
}
