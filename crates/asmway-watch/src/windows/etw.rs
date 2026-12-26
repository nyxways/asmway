//! Counts cache misses and branch misses with the profile interrupt of the processor, through ETW.
//!
//! Read for it: the reference of `StartTraceW`, `TraceSetInformation`, "Configuring and Starting a SystemTraceProvider
//! Session" and "System Providers" on learn.microsoft.com; TraceEvent (MIT, github.com/microsoft/perfview,
//! `TraceEventSession.cs` and `KernelTraceEventParser.cs`) for the calls on the sources and the layout of the record.

use std::collections::BTreeSet;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_BAD_LENGTH, ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_ALL_ASSIGNED,
    ERROR_NOT_SUPPORTED, ERROR_PRIVILEGE_NOT_HELD, ERROR_SUCCESS, GetLastError, LUID,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, SE_SYSTEM_PROFILE_NAME,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD,
    EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE,
    EVENT_TRACE_SYSTEM_LOGGER_MODE, EnableTraceEx2, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_REAL_TIME, PROCESSTRACE_HANDLE, PerfInfoGuid, ProcessTrace, SYSTEM_PROCESS_KW_THREAD,
    SYSTEM_PROFILE_KW_PMC_PROFILE, StartTraceW, SystemProcessProviderGuid, SystemProfileProviderGuid,
    TRACE_PROFILE_INTERVAL, ThreadGuid, TraceProfileSourceConfigInfo, TraceProfileSourceListInfo,
    TraceQueryInformation, TraceSampledProfileIntervalInfo, TraceSetInformation, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows_sys::core::{BOOL, GUID};

use super::process::{Handle, failed};
use crate::{Counter, Counts, Event, WatchError};

const EVENTS: [(Event, &str); 2] =
    [(Event::CacheMisses, "CacheMisses"), (Event::BranchMispredictions, "BranchMispredictions")];
/// Events between two hits, where the source allows it.
const EVERY: u32 = 65_536;
/// Goes on evenly while a thread runs, as long as the counters do.
const CLOCK: &str = "TotalCycles";
/// About a millisecond.
const CLOCK_EVERY: u32 = 1 << 22;
/// Of a shorter run, the hits of the clock say little.
const SHORT: Duration = Duration::from_millis(100);
const PMC_SAMPLE: u8 = 47;
const THREAD_START: u8 = 1;
const THREAD_RUNDOWN: u8 = 3;
/// Addresses from here on are those of the system, not of the process.
const SYSTEM_SPACE: u64 = 0xffff_8000_0000_0000;
/// The first build whose sessions take the system providers. An older one accepts them and sends nothing.
const SYSTEM_PROVIDERS_BUILD: u32 = 20_348;

/// The session that runs now, for when the console ends us before it is dropped. 0 for none.
static RUNNING: AtomicU64 = AtomicU64::new(0);

/// The intervals that were there before, packed, for the same case. 0 for none.
static BEFORE: [AtomicU64; EVENTS.len() + 1] = [const { AtomicU64::new(0) }; EVENTS.len() + 1];

/// A running count of the events of one process.
pub(super) struct Counting {
    // WHY: dropped in this order: the session ends the reading, and the intervals are put back after both.
    session: Session,
    consumer: Consumer,
    counters: Vec<(Event, u64)>,
    _intervals: Intervals,
}

impl Counting {
    /// Starts to count before the process runs. `main_thread` is the thread that it already has.
    pub(super) fn start(process: u32, main_thread: u32) -> Result<Self, WatchError> {
        if system_build()? < SYSTEM_PROVIDERS_BUILD {
            return Err(WatchError::Failed("count before Windows build 20348", ERROR_NOT_SUPPORTED));
        }
        let listed = sources()?;
        let chosen: Vec<(Event, &Source)> = EVENTS
            .iter()
            .filter_map(|&(event, name)| {
                listed.iter().find(|source| source.name.eq_ignore_ascii_case(name)).map(|source| (event, source))
            })
            .collect();
        if chosen.is_empty() {
            return Err(WatchError::NoCounters);
        }
        allow_profiling()?;
        // WHY: declared before the session, so that it is dropped after it.
        let intervals = Intervals::new();
        let mut counters = Vec::new();
        for (slot, &(event, source)) in chosen.iter().enumerate() {
            counters.push((event, u64::from(intervals.set(slot, source, EVERY)?)));
        }
        let sources: Vec<u32> = chosen.iter().map(|(_, source)| source.id).collect();
        let clock = listed.iter().find(|source| source.name.eq_ignore_ascii_case(CLOCK));
        let clock = clock.filter(|clock| intervals.set(EVENTS.len(), clock, CLOCK_EVERY).is_ok()).map(|clock| clock.id);
        let (session, mut name) = Session::start()?;
        let with_clock: Vec<u32> = sources.iter().copied().chain(clock).collect();
        // A processor with few counters may have no room for the clock.
        let clock = clock.filter(|_| choose(&with_clock) == ERROR_SUCCESS);
        if clock.is_none() {
            check("choose the counters", choose(&sources))?;
        }
        let collected = Collected {
            process,
            threads: BTreeSet::from([main_thread]),
            hits: vec![Vec::new(); sources.len()],
            sources,
            clock,
            clock_goes: false,
            ticks: Vec::new(),
        };
        let consumer = Consumer::start(&mut name, collected)?;
        // WHY: built before the providers are enabled: on a failure the fields are dropped in their order, and the
        // session must be stopped before the reading is waited for.
        let counting = Self { session, consumer, counters, _intervals: intervals };
        counting.session.enable(&SystemProcessProviderGuid, SYSTEM_PROCESS_KW_THREAD)?;
        counting.session.enable(&SystemProfileProviderGuid, SYSTEM_PROFILE_KW_PMC_PROFILE)?;
        Ok(counting)
    }

    /// Ends the count, after the process has ended. `time` is the processor time that it took.
    pub(super) fn finish(mut self, time: Duration) -> Result<Counts, WatchError> {
        // Stopping delivers what is still buffered, and then the reading returns.
        let lost = self.session.stop()?;
        let collected = self.consumer.finish()?;
        // The system can take a source and send nothing of it.
        let share = if collected.clock_goes { share(collected.ticks, time) } else { None };
        let counters = self
            .counters
            .into_iter()
            .zip(collected.hits)
            .map(|((event, interval), hits)| Counter { event, interval, hits, lost })
            .collect();
        Ok(Counts { counters, share })
    }
}

/// The part of the processor time, in percent, in which the clock was counted. How fast the clock goes differs from one
/// processor to another, so its pace is taken from the hits: the median time between two on one processor.
fn share(mut ticks: Vec<(u16, i64)>, time: Duration) -> Option<u8> {
    if time < SHORT {
        return None;
    }
    ticks.sort_unstable();
    let neighbours = ticks.iter().zip(ticks.iter().skip(1));
    let mut gaps: Vec<i64> = neighbours.filter(|(a, b)| a.0 == b.0).map(|(a, b)| b.1 - a.1).collect();
    if gaps.is_empty() {
        return Some(0);
    }
    let middle = gaps.len() / 2;
    let (_, &mut pace, _) = gaps.select_nth_unstable(middle);
    let counted = u128::try_from(pace).ok()? * ticks.len() as u128;
    let percent = counted * 100 / (time.as_nanos() / 100).max(1);
    Some(u8::try_from(percent.min(100)).unwrap_or(100))
}

/// Has the processor count these sources from now on, and gives the code of the system.
fn choose(sources: &[u32]) -> u32 {
    // SAFETY: the array has the size that is given. The sources are of the whole machine, so no session is named.
    unsafe {
        TraceSetInformation(
            CONTROLTRACE_HANDLE { Value: 0 },
            TraceProfileSourceConfigInfo,
            sources.as_ptr().cast(),
            size_of_val(sources) as u32,
        )
    }
}

fn check(what: &'static str, code: u32) -> Result<(), WatchError> {
    match code {
        ERROR_SUCCESS => Ok(()),
        ERROR_ACCESS_DENIED | ERROR_PRIVILEGE_NOT_HELD => Err(WatchError::NotAllowed),
        ERROR_NOT_SUPPORTED => Err(WatchError::NoCounters),
        _ => Err(WatchError::Failed(what, code)),
    }
}

// WHY: declared here because windows-sys has it only behind the feature of the driver kit. `GetVersionExW` gives an old
// version to a program without a manifest.
#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(version: *mut OSVERSIONINFOW) -> i32;
}

fn system_build() -> Result<u32, WatchError> {
    let mut version =
        OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..OSVERSIONINFOW::default() };
    // SAFETY: the structure says its size and is a place for the answer.
    let status = unsafe { RtlGetVersion(&mut version) };
    if status < 0 {
        return Err(WatchError::Failed("read the version of the system", status as u32));
    }
    Ok(version.dwBuildNumber)
}

/// Turns on the privilege to profile the system, which an account that has it holds turned off.
fn allow_profiling() -> Result<(), WatchError> {
    const WHAT: &str = "get the right to profile";
    let mut token = null_mut();
    // SAFETY: the pseudo handle of this process is always there, and `token` is a place for the answer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) } == 0 {
        return Err(failed(WHAT));
    }
    let token = Handle::new(token).ok_or_else(|| failed(WHAT))?;
    let mut luid = LUID::default();
    // SAFETY: the name is a constant that ends in 0, and `luid` is a place for the answer.
    if unsafe { LookupPrivilegeValueW(null(), SE_SYSTEM_PROFILE_NAME, &mut luid) } == 0 {
        return Err(failed(WHAT));
    }
    let state = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }],
    };
    // SAFETY: the token is open with the right to adjust it, and the state holds as many entries as it says.
    if unsafe { AdjustTokenPrivileges(token.raw(), 0, &state, 0, null_mut(), null_mut()) } == 0 {
        return Err(failed(WHAT));
    }
    // SAFETY: reads the last error of this thread. The call above succeeds also when it gave nothing.
    if unsafe { GetLastError() } == ERROR_NOT_ALL_ASSIGNED {
        return Err(WatchError::NotAllowed);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct Source {
    name: String,
    id: u32,
    least: u32,
    most: u32,
}

/// The sources that the machine counts. Needs no rights.
fn sources() -> Result<Vec<Source>, WatchError> {
    const WHAT: &str = "list the counters";
    let none = CONTROLTRACE_HANDLE { Value: 0 };
    let mut length = 0;
    // SAFETY: without a buffer the call only gives the length that is needed.
    let code = unsafe { TraceQueryInformation(none, TraceProfileSourceListInfo, null_mut(), 0, &mut length) };
    if code != ERROR_BAD_LENGTH && code != ERROR_INSUFFICIENT_BUFFER {
        check(WHAT, code)?;
    }
    // Words, for the alignment of the entries.
    let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
    let size = (buffer.len() * 8) as u32;
    if size == 0 {
        return Err(WatchError::NoCounters);
    }
    let into = buffer.as_mut_ptr().cast();
    // SAFETY: the buffer is aligned and has `size` bytes.
    check(WHAT, unsafe { TraceQueryInformation(none, TraceProfileSourceListInfo, into, size, &mut length) })?;
    let bytes: Vec<u8> = buffer.iter().flat_map(|word| word.to_le_bytes()).take(length as usize).collect();
    Ok(parse_sources(&bytes))
}

/// Reads a list of `PROFILE_SOURCE_INFO`: the offset of the next entry, the source, the least and most interval, 8
/// reserved bytes and the name.
fn parse_sources(mut bytes: &[u8]) -> Vec<Source> {
    let word = |bytes: &[u8], at: usize| {
        bytes.get(at..).and_then(|rest| rest.first_chunk::<4>()).map(|&four| u32::from_le_bytes(four))
    };
    let mut found = Vec::new();
    loop {
        let fields = (word(bytes, 0), word(bytes, 4), word(bytes, 8), word(bytes, 12), bytes.get(24..));
        let (Some(next), Some(id), Some(least), Some(most), Some(name)) = fields else {
            return found;
        };
        let units: Vec<u16> =
            name.as_chunks::<2>().0.iter().map(|&two| u16::from_le_bytes(two)).take_while(|&unit| unit != 0).collect();
        found.push(Source { name: String::from_utf16_lossy(&units), id, least, most });
        match bytes.get(next as usize..) {
            Some(rest) if next > 0 => bytes = rest,
            _ => return found,
        }
    }
}

fn interval_within(every: u32, least: u32, most: u32) -> u32 {
    if most > 0 && least <= most { every.clamp(least, most) } else { every }
}

/// Puts the intervals of the whole machine back, on drop or when the console ends us.
struct Intervals;

impl Intervals {
    fn new() -> Self {
        // SAFETY: the handler is a function of this program that may run on any thread.
        unsafe { SetConsoleCtrlHandler(Some(stop_on_interrupt), 1) };
        Self
    }

    /// Sets the interval of a source and gives the one that the system took.
    fn set(&self, slot: usize, source: &Source, every: u32) -> Result<u32, WatchError> {
        // Kept before the change, so that there is no moment at which an interrupt leaves it changed.
        if let (Some(before), Some(kept)) = (query_interval(source.id), BEFORE.get(slot)) {
            kept.store(pack(&before), Ordering::SeqCst);
        }
        let wanted =
            TRACE_PROFILE_INTERVAL { Source: source.id, Interval: interval_within(every, source.least, source.most) };
        check("set the interval of a counter", set_interval(&wanted))?;
        Ok(query_interval(source.id).map_or(wanted.Interval, |now| now.Interval))
    }
}

impl Drop for Intervals {
    fn drop(&mut self) {
        restore_intervals();
        // SAFETY: removes the handler that `new` added.
        unsafe { SetConsoleCtrlHandler(Some(stop_on_interrupt), 0) };
    }
}

fn restore_intervals() {
    for kept in &BEFORE {
        let packed = kept.swap(0, Ordering::SeqCst);
        if packed != 0 {
            set_interval(&unpack(packed));
        }
    }
}

fn pack(interval: &TRACE_PROFILE_INTERVAL) -> u64 {
    (u64::from(interval.Source) << 32) | u64::from(interval.Interval)
}

fn unpack(packed: u64) -> TRACE_PROFILE_INTERVAL {
    TRACE_PROFILE_INTERVAL { Source: (packed >> 32) as u32, Interval: packed as u32 }
}

fn query_interval(source: u32) -> Option<TRACE_PROFILE_INTERVAL> {
    let mut interval = TRACE_PROFILE_INTERVAL { Source: source, Interval: 0 };
    let size = size_of::<TRACE_PROFILE_INTERVAL>() as u32;
    let mut length = 0;
    // SAFETY: the structure has the size that is given. The interval is of the whole machine: no session.
    let code = unsafe {
        TraceQueryInformation(
            CONTROLTRACE_HANDLE { Value: 0 },
            TraceSampledProfileIntervalInfo,
            (&raw mut interval).cast(),
            size,
            &mut length,
        )
    };
    (code == ERROR_SUCCESS && interval.Interval > 0).then_some(interval)
}

fn set_interval(interval: &TRACE_PROFILE_INTERVAL) -> u32 {
    let size = size_of::<TRACE_PROFILE_INTERVAL>() as u32;
    // SAFETY: the structure has the size that is given. The interval is of the whole machine: no session.
    unsafe {
        TraceSetInformation(
            CONTROLTRACE_HANDLE { Value: 0 },
            TraceSampledProfileIntervalInfo,
            std::ptr::from_ref(interval).cast(),
            size,
        )
    }
}

// The system writes the name of the session after the structure.
#[repr(C)]
struct Properties {
    head: EVENT_TRACE_PROPERTIES,
    name: [u16; 64],
}

fn properties() -> Properties {
    // SAFETY: the structure is integers, a handle and unions of them, so zero is a value of it.
    let mut head: EVENT_TRACE_PROPERTIES = unsafe { std::mem::zeroed() };
    head.Wnode.BufferSize = size_of::<Properties>() as u32;
    head.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    Properties { head, name: [0; 64] }
}

/// Stops a session, named by its handle or, with the handle 0, by its name. Gives the code and what was lost.
fn stop_session(handle: CONTROLTRACE_HANDLE, name: *const u16) -> (u32, u64) {
    let mut properties = properties();
    let into = (&raw mut properties).cast::<EVENT_TRACE_PROPERTIES>();
    // SAFETY: the structure has room for what its sizes say, and the name is null or ends in 0.
    let code = unsafe { ControlTraceW(handle, name, into, EVENT_TRACE_CONTROL_STOP) };
    let lost = u64::from(properties.head.EventsLost) + u64::from(properties.head.RealTimeBuffersLost);
    (code, lost)
}

/// A session and a changed interval outlive the process that made them, so they are undone also when the console ends
/// us.
unsafe extern "system" fn stop_on_interrupt(_: u32) -> BOOL {
    let handle = RUNNING.swap(0, Ordering::SeqCst);
    if handle != 0 {
        stop_session(CONTROLTRACE_HANDLE { Value: handle }, null());
    }
    restore_intervals();
    // The next handler goes on as it would have.
    0
}

/// A real-time system logger of our own, stopped on drop.
struct Session {
    handle: CONTROLTRACE_HANDLE,
    stopped: bool,
}

impl Session {
    /// The session and its name, ending in 0.
    fn start() -> Result<(Self, Vec<u16>), WatchError> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        // SAFETY: has no preconditions.
        let process = unsafe { GetCurrentProcessId() };
        let number = NUMBER.fetch_add(1, Ordering::SeqCst);
        let name: Vec<u16> = format!("asmway-{process}-{number}").encode_utf16().chain([0]).collect();
        let mut handle = CONTROLTRACE_HANDLE::default();
        let mut begin = || {
            let mut properties = properties();
            let own = (u128::from(process) << 32) | u128::from(number);
            properties.head.Wnode.Guid = GUID::from_u128(0x6a1f3c52_9d0e_4b7a_8c35_000000000000 | own);
            properties.head.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            // Times from the performance counter.
            properties.head.Wnode.ClientContext = 1;
            properties.head.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
            properties.head.BufferSize = 64;
            properties.head.MinimumBuffers = 64;
            properties.head.MaximumBuffers = 256;
            properties.head.FlushTimer = 1;
            let into = (&raw mut properties).cast::<EVENT_TRACE_PROPERTIES>();
            // SAFETY: the structure has room for the name after it, as its sizes say, and the name ends in 0.
            unsafe { StartTraceW(&mut handle, name.as_ptr(), into) }
        };
        let mut code = begin();
        if code == ERROR_ALREADY_EXISTS {
            // Only a process that had our id and is gone can have left it.
            stop_session(CONTROLTRACE_HANDLE { Value: 0 }, name.as_ptr());
            code = begin();
        }
        check("start to count", code)?;
        RUNNING.store(handle.Value, Ordering::SeqCst);
        Ok((Self { handle, stopped: false }, name))
    }

    fn enable(&self, provider: &GUID, keywords: u64) -> Result<(), WatchError> {
        // SAFETY: the session is running, the provider lives through the call, and there are no parameters.
        let code = unsafe {
            EnableTraceEx2(self.handle, provider, EVENT_CONTROL_CODE_ENABLE_PROVIDER, 5, keywords, 0, 0, null())
        };
        check("start to count", code)
    }

    /// Gives how many events or buffers of them the system lost.
    fn stop(&mut self) -> Result<u64, WatchError> {
        let (code, lost) = stop_session(self.handle, null());
        check("stop counting", code)?;
        self.stopped = true;
        Ok(lost)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.stopped {
            stop_session(self.handle, null());
        }
        // Another session may have taken the place.
        let _ = RUNNING.compare_exchange(self.handle.Value, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// Reads the events of a session on a thread of its own.
struct Consumer {
    trace: Option<PROCESSTRACE_HANDLE>,
    thread: Option<JoinHandle<u32>>,
    /// Owned; only the reading thread touches it until that has ended.
    collected: *mut Collected,
}

impl Consumer {
    fn start(name: &mut [u16], collected: Collected) -> Result<Self, WatchError> {
        const WHAT: &str = "read the counters";
        let mut consumer = Self { trace: None, thread: None, collected: Box::into_raw(Box::new(collected)) };
        // SAFETY: the structure is integers, pointers, unions of them and functions that may be absent.
        let mut log: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        log.LoggerName = name.as_mut_ptr();
        log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(record);
        log.Context = consumer.collected.cast();
        // SAFETY: the name ends in 0, and the context lives until the reading has ended.
        let trace = unsafe { OpenTraceW(&mut log) };
        if trace.Value == u64::MAX {
            return Err(failed(WHAT));
        }
        consumer.trace = Some(trace);
        let thread = std::thread::Builder::new().spawn(move || {
            // SAFETY: one open handle, and no limits of time.
            unsafe { ProcessTrace(&trace, 1, null(), null()) }
        });
        let code = |error: std::io::Error| error.raw_os_error().unwrap_or_default() as u32;
        consumer.thread = Some(thread.map_err(|error| WatchError::Failed(WHAT, code(error)))?);
        Ok(consumer)
    }

    fn join(&mut self) -> u32 {
        self.thread.take().and_then(|thread| thread.join().ok()).unwrap_or(ERROR_SUCCESS)
    }

    fn close(&mut self) {
        if let Some(trace) = self.trace.take() {
            // SAFETY: the handle is open. While it is read, this makes the reading return.
            unsafe { CloseTrace(trace) };
        }
    }

    /// Waits for the last event. The session must have been stopped.
    fn finish(mut self) -> Result<Collected, WatchError> {
        const WHAT: &str = "read the counters";
        check(WHAT, self.join())?;
        let collected = std::mem::replace(&mut self.collected, null_mut());
        if collected.is_null() {
            return Err(WatchError::Failed(WHAT, ERROR_SUCCESS));
        }
        // SAFETY: from `Box::into_raw`, and the thread that used it has ended.
        Ok(*unsafe { Box::from_raw(collected) })
    }
}

impl Drop for Consumer {
    fn drop(&mut self) {
        self.close();
        self.join();
        if !self.collected.is_null() {
            // SAFETY: from `Box::into_raw`, and nothing reads any more.
            drop(unsafe { Box::from_raw(self.collected) });
        }
    }
}

unsafe extern "system" fn record(event: *mut EVENT_RECORD) {
    // SAFETY: the system passes a record that is valid for this call.
    let Some(event) = (unsafe { event.as_ref() }) else { return };
    // SAFETY: the context is the `Collected` of `Consumer::start`, which only this thread uses while it reads.
    let Some(collected) = (unsafe { event.UserContext.cast::<Collected>().as_mut() }) else { return };
    let data = if event.UserData.is_null() {
        &[]
    } else {
        // SAFETY: the record has this many bytes of data, valid for this call.
        unsafe { std::slice::from_raw_parts(event.UserData.cast::<u8>(), usize::from(event.UserDataLength)) }
    };
    // SAFETY: both forms of the union are plain integers.
    let processor = unsafe { event.BufferContext.Anonymous.ProcessorIndex };
    let header = &event.EventHeader;
    collected.record(&header.ProviderId, header.EventDescriptor.Opcode, (processor, header.TimeStamp), data);
}

struct Collected {
    process: u32,
    /// The threads of the process.
    threads: BTreeSet<u32>,
    sources: Vec<u32>,
    /// For each of `sources`.
    hits: Vec<Vec<u64>>,
    /// The source of the clock, and whether it hit any thread of the machine.
    clock: Option<u32>,
    clock_goes: bool,
    /// On which processor and when it hit a thread of the process, also inside the system. In units of 100 ns.
    ticks: Vec<(u16, i64)>,
}

impl Collected {
    fn record(&mut self, provider: &GUID, opcode: u8, (processor, time): (u16, i64), data: &[u8]) {
        if same(provider, &PerfInfoGuid) && opcode == PMC_SAMPLE {
            let Some((address, thread, source)) = pmc_sample(data) else { return };
            let clock = self.clock == Some(u32::from(source));
            self.clock_goes |= clock;
            if !self.threads.contains(&thread) {
                return;
            }
            if clock {
                self.ticks.push((processor, time));
            }
            if address >= SYSTEM_SPACE {
                return;
            }
            let at = self.sources.iter().position(|&known| known == u32::from(source));
            if let Some(hits) = at.and_then(|at| self.hits.get_mut(at)) {
                hits.push(address);
            }
        } else if same(provider, &ThreadGuid) && matches!(opcode, THREAD_START | THREAD_RUNDOWN) {
            let Some((process, thread)) = thread_start(data) else { return };
            // The system gives the id of an ended thread to a new one, which may be of another process.
            if process == self.process {
                self.threads.insert(thread);
            } else {
                self.threads.remove(&thread);
            }
        }
    }
}

fn same(a: &GUID, b: &GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

/// The instruction pointer, thread and source of a PMC counter profile record of a 64-bit system.
fn pmc_sample(data: &[u8]) -> Option<(u64, u32, u16)> {
    let (&address, rest) = data.split_first_chunk::<8>()?;
    let (&thread, rest) = rest.split_first_chunk::<4>()?;
    let &source = rest.first_chunk::<2>()?;
    Some((u64::from_le_bytes(address), u32::from_le_bytes(thread), u16::from_le_bytes(source)))
}

/// The process and thread of a record of a started thread.
fn thread_start(data: &[u8]) -> Option<(u32, u32)> {
    let (&process, rest) = data.split_first_chunk::<4>()?;
    let &thread = rest.first_chunk::<4>()?;
    Some((u32::from_le_bytes(process), u32::from_le_bytes(thread)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(address: u64, thread: u32, source: u16) -> Vec<u8> {
        [&address.to_le_bytes()[..], &thread.to_le_bytes(), &source.to_le_bytes(), &[0; 2]].concat()
    }

    fn started(process: u32, thread: u32) -> Vec<u8> {
        [process.to_le_bytes(), thread.to_le_bytes()].concat()
    }

    #[test]
    fn records_are_decoded_and_short_ones_refused() {
        let data = sample(0x7ff6_0000_1234, 77, 6);
        assert_eq!(pmc_sample(&data), Some((0x7ff6_0000_1234, 77, 6)));
        assert_eq!(pmc_sample(&data[..14]), Some((0x7ff6_0000_1234, 77, 6)));
        assert_eq!(pmc_sample(&data[..13]), None);
        assert_eq!(thread_start(&started(5, 9)), Some((5, 9)));
        assert_eq!(thread_start(&started(5, 9)[..7]), None);
        assert_eq!(thread_start(&[]), None);
    }

    #[test]
    fn only_hits_of_the_process_are_kept() {
        let mut collected = Collected {
            process: 10,
            threads: BTreeSet::from([1]),
            sources: vec![6, 11],
            hits: vec![Vec::new(); 2],
            clock: Some(35),
            clock_goes: false,
            ticks: Vec::new(),
        };
        for data in [sample(100, 1, 35), sample(SYSTEM_SPACE, 1, 35), sample(100, 9, 35)] {
            collected.record(&PerfInfoGuid, PMC_SAMPLE, (3, 50), &data);
        }
        assert_eq!((collected.clock_goes, collected.ticks.as_slice()), (true, [(3, 50); 2].as_slice()));
        collected.record(&ThreadGuid, THREAD_START, (3, 50), &started(10, 2));
        collected.record(&ThreadGuid, THREAD_START, (3, 50), &started(99, 3));
        for data in [sample(100, 1, 6), sample(200, 2, 11), sample(300, 3, 6), sample(400, 2, 7)] {
            collected.record(&PerfInfoGuid, PMC_SAMPLE, (3, 50), &data);
        }
        collected.record(&PerfInfoGuid, PMC_SAMPLE, (3, 50), &sample(SYSTEM_SPACE, 1, 6));
        collected.record(&PerfInfoGuid, 46, (3, 50), &sample(500, 1, 6));
        assert_eq!(collected.hits, [vec![100], vec![200]]);
        collected.record(&ThreadGuid, THREAD_START, (3, 50), &started(99, 2));
        collected.record(&PerfInfoGuid, PMC_SAMPLE, (3, 50), &sample(600, 2, 6));
        assert_eq!(collected.hits, [vec![100], vec![200]]);
    }

    fn entry(next: u32, id: u32, name: &str) -> Vec<u8> {
        let mut bytes: Vec<u8> = [next, id, 4096, 1 << 30, 0, 0].iter().flat_map(|word| word.to_le_bytes()).collect();
        bytes.extend(name.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        bytes.resize(bytes.len().max(next.min(1024) as usize), 0);
        bytes
    }

    fn source(name: &str, id: u32) -> Source {
        Source { name: name.to_owned(), id, least: 4096, most: 1 << 30 }
    }

    #[test]
    fn sources_are_read_from_the_list() {
        let list = [entry(40, 0, "Timer"), entry(0, 10, "CacheMisses")].concat();
        assert_eq!(parse_sources(&list), [source("Timer", 0), source("CacheMisses", 10)]);
    }

    #[test]
    fn a_damaged_list_ends() {
        assert_eq!(parse_sources(&[]), []);
        assert_eq!(parse_sources(&[255; 23]), []);
        assert_eq!(parse_sources(&entry(u32::MAX - 1, 1, "a")[..28]), [source("a", 1)]);
        // A next entry inside this one is read as far as it goes.
        assert!(parse_sources(&entry(1, 1, "a")).len() < 64);
    }

    #[test]
    fn the_interval_stays_within_the_source() {
        assert_eq!(interval_within(EVERY, 4096, 1 << 30), EVERY);
        assert_eq!(interval_within(EVERY, 100_000, 200_000), 100_000);
        assert_eq!(interval_within(EVERY, 1, 1000), 1000);
        assert_eq!(interval_within(EVERY, 0, 0), EVERY);
        assert_eq!(interval_within(EVERY, 9, 3), EVERY);
    }

    #[test]
    fn the_share_that_was_counted() {
        // One each millisecond, on one processor after the other.
        let ticks = |count: i64| (0..count).map(|at| ((at / 50) as u16, at * 10_000)).collect::<Vec<_>>();
        let of = |count, time| share(ticks(count), Duration::from_millis(time));
        assert_eq!((of(100, 100), of(100, 400), of(300, 200)), (Some(100), Some(25), Some(100)));
        assert_eq!((of(9, 1000), of(1, 1000), of(0, 1000)), (Some(0), Some(0), Some(0)));
        assert_eq!(of(99, 99), None);
    }

    #[test]
    fn an_interval_is_kept_as_it_was() {
        let kept = unpack(pack(&TRACE_PROFILE_INTERVAL { Source: u32::MAX, Interval: 65_536 }));
        assert_eq!((kept.Source, kept.Interval), (u32::MAX, 65_536));
    }

    #[test]
    fn codes_say_why_there_is_no_count() {
        assert_eq!(check("x", ERROR_SUCCESS), Ok(()));
        assert_eq!(check("x", ERROR_ACCESS_DENIED), Err(WatchError::NotAllowed));
        assert_eq!(check("x", ERROR_PRIVILEGE_NOT_HELD), Err(WatchError::NotAllowed));
        assert_eq!(check("x", ERROR_NOT_SUPPORTED), Err(WatchError::NoCounters));
        assert_eq!(check("x", 1450), Err(WatchError::Failed("x", 1450)));
    }
}
