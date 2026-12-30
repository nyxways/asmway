//! Processes and handles.

use std::ffi::{OsStr, OsString};
use std::iter::repeat_n;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, GENERIC_WRITE,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, IMAGE_FILE_MACHINE_UNKNOWN};
use windows_sys::Win32::System::Threading::{
    ABOVE_NORMAL_PRIORITY_CLASS, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetCurrentProcess,
    GetProcessAffinityMask, GetProcessId, GetThreadId, INFINITE, IsWow64Process2, OpenProcess, PROCESS_INFORMATION,
    PROCESS_QUERY_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_VM_READ, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW,
    SetProcessAffinityMask, TerminateProcess, WaitForSingleObject,
};
use windows_sys::core::BOOL;

use crate::{Program, WatchError};

// WHY: declared here because windows-sys has them only behind its feature `Win32_System_WindowsProgramming`, which this
// crate does not turn on.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryProcessCycleTime(process: HANDLE, cycles: *mut u64) -> BOOL;
    fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> BOOL;
}

/// The error of the system call that has just failed.
pub(super) fn failed(what: &'static str) -> WatchError {
    // SAFETY: reads the last error of this thread and has no preconditions.
    WatchError::Failed(what, unsafe { GetLastError() })
}

/// An open handle, closed on drop.
pub(super) struct Handle(HANDLE);

impl Handle {
    /// Takes what a call has just opened. `None` for both ways in which a call says that it opened nothing.
    pub(super) fn new(raw: HANDLE) -> Option<Self> {
        (!raw.is_null() && raw != INVALID_HANDLE_VALUE).then(|| Self(raw))
    }

    pub(super) fn raw(&self) -> HANDLE {
        self.0
    }

    /// The cycles that a thread has run. Needs the right to query it.
    pub(super) fn thread_cycles(&self) -> Option<u64> {
        let mut cycles = 0;
        // SAFETY: the handle is open while `self` lives, and `cycles` is a valid place for the answer.
        (unsafe { QueryThreadCycleTime(self.0, &mut cycles) } != 0).then_some(cycles)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `self` owns the handle, so nothing uses it after this.
        unsafe { CloseHandle(self.0) };
    }
}

/// The variables of this process with those of `added`, as `CreateProcessW` takes them. `None`: none are added.
fn environment(added: &[(OsString, OsString)]) -> Option<Vec<u16>> {
    if added.is_empty() {
        return None;
    }
    let same = |one: &OsString, other: &OsString| one.eq_ignore_ascii_case(other);
    let kept = std::env::vars_os().filter(|(name, _)| !added.iter().any(|(other, _)| same(name, other)));
    let mut block = Vec::new();
    for (name, value) in kept.chain(added.iter().cloned()) {
        block.extend(name.encode_wide().chain([u16::from(b'=')]).chain(value.encode_wide()).chain([0]));
    }
    block.push(0);
    Some(block)
}

/// A watched program. One that was started here is killed, if it still runs, when this is dropped or when our process
/// ends. One that already ran is only looked at.
pub(super) struct Process {
    handle: Handle,
    /// Of a program that was started here, which waits suspended until it is resumed.
    main_thread: Option<Handle>,
    _job: Option<Handle>,
}

impl Process {
    /// Starts the program suspended. Its standard output goes to NUL, so that it does not mix with ours.
    pub(super) fn start(program: &Program) -> Result<Self, WatchError> {
        const START: &str = "start the program";
        let mut line = command_line(program.path.as_os_str(), &program.args)
            .ok_or(WatchError::Failed(START, ERROR_INVALID_PARAMETER))?;
        let job = job()?;
        let nul = nul()?;
        let input = inheritable(std::io::stdin().as_raw_handle());
        let error = inheritable(std::io::stderr().as_raw_handle());
        let raw = |handle: &Option<Handle>| handle.as_ref().map_or(null_mut(), Handle::raw);
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: raw(&input),
            hStdOutput: nul.raw(),
            hStdError: raw(&error),
            ..STARTUPINFOW::default()
        };
        let mut started = PROCESS_INFORMATION::default();
        let block = environment(&program.env);
        let (flags, block) = block.as_ref().map_or((0, null()), |block| (CREATE_UNICODE_ENVIRONMENT, block.as_ptr()));
        // SAFETY: the command line is writable and ends in 0, the environment ends in two, both live through the call
        // as the startup data and the handles in it do, and every null argument is documented as optional.
        let created = unsafe {
            CreateProcessW(
                null(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                // A machine with other work would otherwise let the program wait, and every stop of it too.
                CREATE_SUSPENDED | ABOVE_NORMAL_PRIORITY_CLASS | flags,
                block.cast(),
                null(),
                &startup,
                &mut started,
            )
        };
        if created == 0 {
            return Err(failed(START));
        }
        let (Some(handle), Some(main_thread)) = (Handle::new(started.hProcess), Handle::new(started.hThread)) else {
            return Err(failed(START));
        };
        // SAFETY: both handles are open.
        if unsafe { AssignProcessToJobObject(job.raw(), handle.raw()) } == 0 {
            let error = failed(START);
            // SAFETY: the handle is open. The process has not run and nothing else would end it.
            unsafe { TerminateProcess(handle.raw(), 1) };
            return Err(error);
        }
        // Dropped on an error, which ends the program.
        let process = Self { handle, main_thread: Some(main_thread), _job: Some(job) };
        match program.cores {
            Some(cores) => run_on(&process.handle, cores)?,
            None => use_fastest_cores(&process.handle),
        }
        Ok(process)
    }

    /// A program that already runs. Nothing about it is changed: its cores and priority stay, and it goes on when we end.
    pub(super) fn open(id: u32) -> Result<Self, WatchError> {
        const WHAT: &str = "attach to the process";
        let rights = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_SYNCHRONIZE;
        // SAFETY: opening needs no preconditions, and gives null when it is refused.
        let handle = Handle::new(unsafe { OpenProcess(rights, 0, id) }).ok_or_else(|| failed(WHAT))?;
        let (mut machine, mut native) = (0, 0);
        // SAFETY: the handle may query the process, and both are valid places for the answers.
        if unsafe { IsWow64Process2(handle.raw(), &mut machine, &mut native) } == 0 {
            return Err(failed(WHAT));
        }
        // The registers of a program of another machine are not read here.
        if machine != IMAGE_FILE_MACHINE_UNKNOWN {
            return Err(WatchError::Failed("attach to a 32-bit process", ERROR_NOT_SUPPORTED));
        }
        Ok(Self { handle, main_thread: None, _job: None })
    }

    pub(super) fn raw(&self) -> HANDLE {
        self.handle.raw()
    }

    /// Keeps the program off the first core, where there are others.
    pub(super) fn leave_first_core(&self) {
        if let Some(mask) = processors(&cpu_sets(&self.handle)).and_then(|all| mask_without_first_core(&all)) {
            stay_on(&self.handle, mask);
        }
    }

    pub(super) fn id(&self) -> u32 {
        // SAFETY: the handle is open.
        unsafe { GetProcessId(self.handle.raw()) }
    }

    /// 0 for a program that was not started here.
    pub(super) fn main_thread_id(&self) -> u32 {
        // SAFETY: the handle is open.
        self.main_thread.as_ref().map_or(0, |thread| unsafe { GetThreadId(thread.raw()) })
    }

    /// Lets a program that was started here run.
    pub(super) fn resume(&self) -> Result<(), WatchError> {
        let Some(thread) = &self.main_thread else { return Ok(()) };
        // SAFETY: the handle of the main thread is open and may resume it.
        if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
            return Err(failed("start the program"));
        }
        Ok(())
    }

    /// Waits until the program ends.
    pub(super) fn wait(&self) -> Result<(), WatchError> {
        // SAFETY: the handle is open.
        if unsafe { WaitForSingleObject(self.handle.raw(), INFINITE) } != WAIT_OBJECT_0 {
            return Err(failed("wait for the program"));
        }
        Ok(())
    }

    /// The cycles of all threads of the program, ended ones too.
    pub(super) fn cycles(&self) -> Result<u64, WatchError> {
        let mut cycles = 0;
        // SAFETY: the handle is open, and `cycles` is a valid place for the answer.
        if unsafe { QueryProcessCycleTime(self.handle.raw(), &mut cycles) } == 0 {
            return Err(failed("count the cycles of the program"));
        }
        Ok(cycles)
    }
}

fn job() -> Result<Handle, WatchError> {
    const WHAT: &str = "create a job for the program";
    // SAFETY: a job without name and security attributes; its handle is not inherited, so it closes when we end.
    let job = Handle::new(unsafe { CreateJobObjectW(null(), null()) }).ok_or_else(|| failed(WHAT))?;
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the structure and the size are those of the named information class.
    let set = unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set == 0 {
        return Err(failed(WHAT));
    }
    Ok(job)
}

/// The null device, inheritable.
fn nul() -> Result<Handle, WatchError> {
    let name = [u16::from(b'N'), u16::from(b'U'), u16::from(b'L'), 0];
    let inherit = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 1,
    };
    // SAFETY: the name ends in 0, and it and the attributes live through the call.
    let raw = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &inherit,
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    Handle::new(raw).ok_or_else(|| failed("open NUL"))
}

/// A copy that a child inherits; our own standard handles need not be inheritable. `None` when there is no handle.
fn inheritable(handle: RawHandle) -> Option<Handle> {
    // WHY: INVALID_HANDLE_VALUE is also the pseudo handle of the current process, which would be copied.
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut copy = null_mut();
    // SAFETY: returns a constant pseudo handle.
    let this = unsafe { GetCurrentProcess() };
    // SAFETY: a handle that is not open makes the call fail; `copy` is a valid place for the answer.
    let copied = unsafe { DuplicateHandle(this, handle, this, &mut copy, 0, 1, DUPLICATE_SAME_ACCESS) };
    if copied == 0 { None } else { Handle::new(copy) }
}

/// The command line from which `CommandLineToArgvW` and the C runtime read back these arguments, ending in 0.
/// `None` when no command line can say them.
fn command_line(program: &OsStr, args: &[OsString]) -> Option<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    const SPACE: u16 = b' ' as u16;
    // WHY: the first word is read by other rules: all between the quotes is taken as it is, backslashes too.
    let mut line = vec![QUOTE];
    line.extend(program.encode_wide());
    if line.iter().skip(1).any(|&unit| unit == QUOTE) {
        return None;
    }
    line.push(QUOTE);
    for arg in args {
        line.push(SPACE);
        let units: Vec<u16> = arg.encode_wide().collect();
        // Tab, line feed, vertical tab, space, quote.
        let quoted = units.is_empty() || units.iter().any(|unit| matches!(unit, 0x09..=0x0b | 0x20 | 0x22));
        if !quoted {
            line.extend(units);
            continue;
        }
        line.push(QUOTE);
        // Backslashes are literal, except in a run before a quote, where two stand for one.
        let mut backslashes = 0;
        for unit in units {
            if unit == BACKSLASH {
                backslashes += 1;
            } else {
                if unit == QUOTE {
                    line.extend(repeat_n(BACKSLASH, backslashes + 1));
                }
                backslashes = 0;
            }
            line.push(unit);
        }
        line.extend(repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
    if line.contains(&0) {
        return None;
    }
    line.push(0);
    Some(line)
}

/// Keeps the program on the fastest kind of core, where there is more than one kind, so that runs compare. Left as it
/// is when the system does not say or does not allow it.
fn use_fastest_cores(process: &Handle) {
    if let Some(mask) = processors(&cpu_sets(process)).and_then(|all| fastest_mask(&all)) {
        stay_on(process, mask);
    }
}

/// Lets the process run on these processors only, also where it could not before.
fn run_on(process: &Handle, cores: u64) -> Result<(), WatchError> {
    let (mut allowed, mut system) = (0, 0);
    // SAFETY: the handle is open, and both are valid places for the answers.
    unsafe { GetProcessAffinityMask(process.raw(), &mut allowed, &mut system) };
    // The system gives 0 where it does not say.
    if let Some(core) = missing(cores, system as u64).filter(|_| system != 0) {
        return Err(WatchError::NoCore(core));
    }
    // SAFETY: the handle is open.
    if unsafe { SetProcessAffinityMask(process.raw(), cores as usize) } == 0 {
        return Err(failed("choose the cores"));
    }
    Ok(())
}

/// The first of the processors that the system does not have.
fn missing(cores: u64, system: u64) -> Option<u32> {
    let missing = cores & !system;
    (missing != 0).then(|| missing.trailing_zeros())
}

/// Lets the process run only on the processors of the mask, as far as it could before.
fn stay_on(process: &Handle, mask: usize) {
    let (mut allowed, mut system) = (0, 0);
    // SAFETY: the handle is open, and both are valid places for the answers.
    let known = unsafe { GetProcessAffinityMask(process.raw(), &mut allowed, &mut system) };
    if known != 0 && mask & allowed != 0 {
        // SAFETY: the handle is open, and the mask is a part of what the process may use.
        unsafe { SetProcessAffinityMask(process.raw(), mask & allowed) };
    }
}

/// What `GetSystemCpuSetInformation` writes. Empty when it fails.
fn cpu_sets(process: &Handle) -> Vec<u8> {
    let mut length = 0;
    // SAFETY: without a buffer the call only gives the length that is needed.
    unsafe { GetSystemCpuSetInformation(null_mut(), 0, &mut length, process.raw(), 0) };
    // Words, for the alignment of the records.
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    let size = (buffer.len() * 8) as u32;
    // SAFETY: the buffer is aligned for the records and has `size` bytes.
    let got = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), size, &mut length, process.raw(), 0) };
    if got == 0 {
        return Vec::new();
    }
    buffer.iter().flat_map(|word| word.to_le_bytes()).take(length as usize).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Processor {
    /// Its place in a mask.
    bit: usize,
    /// The same for the processors of one core.
    core: u8,
    /// Higher is faster.
    class: u8,
}

/// Reads what `cpu_sets` gives. `None` when there are processor groups, which one mask cannot name.
fn processors(mut records: &[u8]) -> Option<Vec<Processor>> {
    let mut found = Vec::new();
    while let Some(&size) = records.first_chunk::<4>() {
        let size = u32::from_le_bytes(size) as usize;
        let Some((record, rest)) = records.split_at_checked(size).filter(|_| size >= 20) else {
            break;
        };
        records = rest;
        // Type 0 is a CPU set: group at 12, processor in the group at 14, core at 15, efficiency class at 18.
        if record.get(4..8) != Some([0; 4].as_slice()) {
            continue;
        }
        let Some(&[group_low, group_high, processor, core, _, _, class]) = record.get(12..19) else { continue };
        if [group_low, group_high] != [0; 2] {
            return None;
        }
        found.push(Processor { bit: 1usize.checked_shl(u32::from(processor))?, core, class });
    }
    Some(found)
}

fn mask(processors: impl Iterator<Item = Processor>) -> usize {
    processors.fold(0, |mask, processor| mask | processor.bit)
}

/// The processors of the highest efficiency class. `None` when all are of one class.
fn fastest_mask(all: &[Processor]) -> Option<usize> {
    let highest = all.iter().map(|p| p.class).max()?;
    all.iter().any(|p| p.class < highest).then(|| mask(all.iter().copied().filter(|p| p.class == highest)))
}

/// The processors that are not in the core of the first one.
fn mask_without_first_core(all: &[Processor]) -> Option<usize> {
    let first = all.iter().find(|p| p.bit == 1)?.core;
    Some(mask(all.iter().copied().filter(|p| p.core != first)))
}

#[cfg(test)]
mod tests {
    use std::os::windows::ffi::OsStringExt;

    use super::*;

    fn line(args: &[&str]) -> Option<String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let mut units = command_line(OsStr::new(r"c:\a b\x.exe"), &args)?;
        assert_eq!(units.pop(), Some(0));
        String::from_utf16(&units).ok()
    }

    #[test]
    fn arguments_are_quoted_for_argv() {
        let args = ["plain", "two words", "", r#"say "hi""#, r"c:\dir\", r"c:\my dir\", r#"a\"b"#];
        let expected = r#""c:\a b\x.exe" plain "two words" "" "say \"hi\"" c:\dir\ "c:\my dir\\" "a\\\"b""#;
        assert_eq!(line(&args).as_deref(), Some(expected));
    }

    #[test]
    fn what_no_command_line_can_say_is_refused() {
        assert_eq!(line(&["a\0b"]), None);
        assert_eq!(command_line(OsStr::new("a\"b"), &[]), None);
        // A lone surrogate is passed through.
        let odd = OsString::from_wide(&[0xd800]);
        assert!(command_line(OsStr::new("x"), &[odd]).is_some_and(|units| units.contains(&0xd800)));
    }

    /// Of what the system writes.
    fn fastest_mask(records: &[u8]) -> Option<usize> {
        super::fastest_mask(&processors(records)?)
    }

    #[test]
    fn the_program_runs_on_the_chosen_cores() {
        let start = |cores| {
            let args = vec!["/c".into(), "exit".into()];
            Process::start(&Program { path: "cmd.exe".into(), args, env: Vec::new(), cores: Some(cores) })
        };
        let process = start(1).unwrap();
        let (mut allowed, mut system) = (0, 0);
        // SAFETY: the handle is open, and both are valid places for the answers.
        unsafe { GetProcessAffinityMask(process.raw(), &mut allowed, &mut system) };
        assert_eq!(allowed, 1);
        if let Some(core) = missing(u64::MAX, system as u64) {
            assert_eq!(start(1 | 1 << core).err(), Some(WatchError::NoCore(core)));
        }
    }

    #[test]
    fn the_first_missing_processor_is_named() {
        assert_eq!(missing(0b0110, 0b1111), None);
        assert_eq!(missing(0b11_0001, 0b1111), Some(4));
        assert_eq!(missing(1 << 63, 0b1111), Some(63));
    }

    #[test]
    fn the_first_core_is_left_with_both_its_processors() {
        let of = |list: &[(u8, u8)]| {
            let record = |&(processor, core): &(u8, u8)| {
                let mut record = record(0, processor, 0);
                if let Some(byte) = record.get_mut(15) {
                    *byte = core;
                }
                record
            };
            mask_without_first_core(&processors(&list.iter().flat_map(record).collect::<Vec<_>>())?)
        };
        assert_eq!(of(&[(0, 0), (1, 0), (2, 2), (3, 2), (4, 4)]), Some(0b1_1100));
        // Nothing is left, and then the program stays where it is.
        assert_eq!(of(&[(0, 0), (1, 0)]), Some(0));
        assert_eq!(of(&[(3, 0)]), None);
    }

    fn record(group: u16, processor: u8, class: u8) -> Vec<u8> {
        let mut record = vec![0; 32];
        let fields = [(0, 32), (14, processor), (18, class)];
        for (at, value) in fields {
            if let Some(byte) = record.get_mut(at) {
                *byte = value;
            }
        }
        if let Some(bytes) = record.get_mut(12..14) {
            bytes.copy_from_slice(&group.to_le_bytes());
        }
        record
    }

    #[test]
    fn the_highest_class_is_chosen() {
        let mixed = [record(0, 0, 1), record(0, 1, 1), record(0, 2, 0), record(0, 3, 0)].concat();
        assert_eq!(fastest_mask(&mixed), Some(0b0011));
        let later = [record(0, 0, 0), record(0, 5, 2)].concat();
        assert_eq!(fastest_mask(&later), Some(0b10_0000));
    }

    #[test]
    fn one_class_groups_and_damage_leave_the_mask_alone() {
        assert_eq!(fastest_mask(&[record(0, 0, 1), record(0, 1, 1)].concat()), None);
        assert_eq!(fastest_mask(&[record(0, 0, 1), record(1, 0, 0)].concat()), None);
        assert_eq!(fastest_mask(&[record(0, 0, 1), record(0, 200, 0)].concat()), None);
        assert_eq!(fastest_mask(&[]), None);
        assert_eq!(fastest_mask(&[0; 32]), None);
        assert_eq!(fastest_mask(&[255; 9]), None);
    }
}
