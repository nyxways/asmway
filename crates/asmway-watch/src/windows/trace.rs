//! Runs one function instruction by instruction, as a debugger.

use crate::{Go, Halt, Program, WatchError};

pub(crate) fn follow(
    program: &Program,
    module: &str,
    offset: u64,
    call: u64,
    all: bool,
    seen: &mut dyn FnMut(&Halt<'_>) -> Go,
) -> Result<(), WatchError> {
    #[cfg(target_arch = "x86_64")]
    return x64::follow(program, module, offset, call, all, seen);
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (program, module, offset, call, all, seen);
        Err(WatchError::System)
    }
}

// WHY: the registers and the breakpoint instruction are those of x86-64.
#[cfg(target_arch = "x86_64")]
mod x64 {
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::{
        CloseHandle, DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED, EXCEPTION_BREAKPOINT, EXCEPTION_SINGLE_STEP,
        GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, NTSTATUS,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_NAME_NORMALIZED, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, CREATE_PROCESS_DEBUG_EVENT, CREATE_THREAD_DEBUG_EVENT,
        ContinueDebugEvent, DEBUG_EVENT, EXCEPTION_DEBUG_EVENT, EXIT_PROCESS_DEBUG_EVENT, EXIT_THREAD_DEBUG_EVENT,
        FlushInstructionCache, GetThreadContext, LOAD_DLL_DEBUG_EVENT, ReadProcessMemory, SetThreadContext,
        WaitForDebugEvent, WriteProcessMemory,
    };
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtectEx};
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DEBUG_ONLY_THIS_PROCESS, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW,
        SuspendThread, TerminateProcess,
    };

    use crate::{Go, Halt, Module, Program, Step, WatchError};

    /// The longest silence of the program before it is taken to hang.
    const WAIT_MS: u32 = 60_000;
    /// The same while a terminated program is let go.
    const DRAIN_MS: u32 = 5_000;
    const INT3: u8 = 0xcc;
    const TRAP_FLAG: u32 = 0x100;
    const ERROR_INVALID_HANDLE: u32 = 6;
    const ERROR_INVALID_PARAMETER: u32 = 87;
    const ERROR_INVALID_ADDRESS: u32 = 487;

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: this value owns the handle, which is closed only here.
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    /// The started program. Dropping it ends the program and lets go of it.
    struct Debuggee {
        process: Handle,
        /// The process and thread of the event that has not been continued.
        pending: Option<(u32, u32)>,
        gone: bool,
    }

    impl Debuggee {
        fn resume(&mut self, status: NTSTATUS) -> Result<(), WatchError> {
            let Some((process, thread)) = self.pending.take() else { return Ok(()) };
            // SAFETY: plain values; these are the ids of the event that was waited for.
            let done = unsafe { ContinueDebugEvent(process, thread, status) };
            if done == 0 { Err(failed("continue the program")) } else { Ok(()) }
        }
    }

    impl Drop for Debuggee {
        fn drop(&mut self) {
            if !self.gone {
                // SAFETY: the process handle is open until after this function.
                unsafe { TerminateProcess(self.process.0, 1) };
            }
            // Nothing can be done about a failure here.
            let _ = self.resume(DBG_CONTINUE);
            if self.gone {
                return;
            }
            for _ in 0..100_000 {
                let Ok(event) = wait(DRAIN_MS) else { break };
                drop(event_file(&event));
                self.pending = Some((event.dwProcessId, event.dwThreadId));
                let _ = self.resume(DBG_CONTINUE);
                if event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT {
                    break;
                }
            }
        }
    }

    // WHY: GetThreadContext needs 16-byte alignment, which the type of the crate does not state.
    #[repr(C, align(16))]
    struct Context(CONTEXT);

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

    enum Next {
        Continue(NTSTATUS),
        Done,
    }

    /// A thread that runs the one instruction under the breakpoint, and the threads held back meanwhile.
    struct StepOver {
        thread: u32,
        suspended: Vec<HANDLE>,
    }

    struct Tracer<'a, 's> {
        seen: &'a mut dyn FnMut(&Halt<'_>) -> Go,
        modules: Vec<Module>,
        /// Where the module of the function is.
        base: Option<u64>,
        /// Threads that the system made for itself.
        helpers: BTreeSet<u32>,
        /// The last halt.
        last: Step,
        again: bool,
        module: &'s str,
        offset: u64,
        /// The number of the call to follow, from 1.
        call: u64,
        /// Calls seen so far.
        calls: u64,
        process: HANDLE,
        /// The system closes these handles.
        threads: BTreeMap<u32, HANDLE>,
        armed: Option<Breakpoint>,
        /// Every address that had a breakpoint: a hit can still be queued after its removal.
        planted: BTreeSet<u64>,
        over: Option<StepOver>,
        loader_break_seen: bool,
        thread: Option<u32>,
        entry_rsp: u64,
        phase: Phase,
        /// Every thread runs one instruction at a time once the call is there.
        all: bool,
        /// Where the function returns to.
        back: u64,
        /// One of them ran on without that.
        lost: bool,
    }

    pub(super) fn follow(
        program: &Program,
        module: &str,
        offset: u64,
        call: u64,
        all: bool,
        seen: &mut dyn FnMut(&Halt<'_>) -> Go,
    ) -> Result<(), WatchError> {
        let path: Vec<u16> = program.path.as_os_str().encode_wide().collect();
        let args: Vec<Vec<u16>> = program.args.iter().map(|arg| arg.encode_wide().collect()).collect();
        let mut line =
            command_line(&path, &args).ok_or(WatchError::Failed("start the program", ERROR_INVALID_PARAMETER))?;
        let nul = open_nul()?;
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: nul.0,
            hStdOutput: nul.0,
            hStdError: std::io::stderr().as_raw_handle(),
            ..STARTUPINFOW::default()
        };
        let mut information = PROCESS_INFORMATION::default();
        // SAFETY: the command line is writable and ends in NUL; the other pointers are null or to live values.
        let started = unsafe {
            CreateProcessW(
                null(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                DEBUG_ONLY_THIS_PROCESS,
                null(),
                null(),
                &startup,
                &mut information,
            )
        };
        if started == 0 {
            return Err(failed("start the program"));
        }
        let _first_thread = Handle(information.hThread);
        let mut debuggee = Debuggee { process: Handle(information.hProcess), pending: None, gone: false };
        let mut tracer = Tracer {
            seen,
            modules: Vec::new(),
            base: None,
            helpers: BTreeSet::new(),
            last: Step::default(),
            again: false,
            module,
            offset,
            call,
            calls: 0,
            process: debuggee.process.0,
            threads: BTreeMap::new(),
            armed: None,
            planted: BTreeSet::new(),
            over: None,
            loader_break_seen: false,
            thread: None,
            entry_rsp: 0,
            phase: Phase::Entry,
            all,
            back: 0,
            lost: false,
        };
        loop {
            let event = wait(WAIT_MS).map_err(|code| WatchError::Failed("wait for the program", code))?;
            debuggee.pending = Some((event.dwProcessId, event.dwThreadId));
            debuggee.gone = event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT;
            match tracer.event(&event)? {
                Next::Continue(status) => debuggee.resume(status)?,
                Next::Done => return Ok(()),
            }
        }
    }

    impl Tracer<'_, '_> {
        fn event(&mut self, event: &DEBUG_EVENT) -> Result<Next, WatchError> {
            let id = event.dwThreadId;
            let file = event_file(event);
            match event.dwDebugEventCode {
                CREATE_PROCESS_DEBUG_EVENT => {
                    // SAFETY: the event code says which member of the union was written.
                    let info = unsafe { event.u.CreateProcessInfo };
                    self.threads.insert(id, info.hThread);
                    self.loaded(file, info.lpBaseOfImage as u64)?;
                }
                LOAD_DLL_DEBUG_EVENT => {
                    // SAFETY: the event code says which member of the union was written.
                    let info = unsafe { event.u.LoadDll };
                    self.loaded(file, info.lpBaseOfDll as u64)?;
                }
                CREATE_THREAD_DEBUG_EVENT => {
                    // SAFETY: the event code says which member of the union was written.
                    let info = unsafe { event.u.CreateThread };
                    self.threads.insert(id, info.hThread);
                    // The helpers of the loader and of thread pools start in ntdll, those of the program in kernel32.
                    let start = info.lpStartAddress.map_or(0, |start| start as usize as u64);
                    let from = self.modules.iter().find(|module| start.wrapping_sub(module.base) < module.size);
                    if from.is_some_and(|module| module.path.file_name().is_some_and(|name| name == "ntdll.dll")) {
                        self.helpers.insert(id);
                    }
                    if self.steps_all() {
                        self.lost |= trap(info.hThread).is_err();
                    }
                }
                EXIT_THREAD_DEBUG_EVENT => {
                    self.threads.remove(&id);
                    self.helpers.remove(&id);
                    if self.over.as_ref().is_some_and(|over| over.thread == id) {
                        self.end_step_over()?;
                    }
                    if self.thread == Some(id) {
                        return Ok(Next::Done);
                    }
                }
                EXIT_PROCESS_DEBUG_EVENT => {
                    return if self.thread.is_some() { Ok(Next::Done) } else { Err(WatchError::NotReached) };
                }
                EXCEPTION_DEBUG_EVENT => {
                    // SAFETY: the event code says which member of the union was written.
                    let record = unsafe { event.u.Exception }.ExceptionRecord;
                    return self.exception(id, record.ExceptionCode, record.ExceptionAddress as u64);
                }
                _ => {}
            }
            Ok(Next::Continue(DBG_CONTINUE))
        }

        fn loaded(&mut self, file: Option<Handle>, base: u64) -> Result<(), WatchError> {
            let Some(path) = file.and_then(|file| final_path(file.0)) else { return Ok(()) };
            let size = size_of_image(self.process, base).unwrap_or(0);
            self.modules.push(Module { path: PathBuf::from(OsString::from_wide(&path)), base, size });
            if self.base.is_some() || !same_file_name(&path, self.module) {
                return Ok(());
            }
            let address =
                base.checked_add(self.offset).ok_or(WatchError::Failed("set a breakpoint", ERROR_INVALID_ADDRESS))?;
            self.base = Some(base);
            self.arm(address)
        }

        fn exception(&mut self, id: u32, code: NTSTATUS, address: u64) -> Result<Next, WatchError> {
            let traced = self.thread == Some(id);
            let stepping = self.steps_all() || traced && matches!(self.phase, Phase::Stepping);
            let stepping_over = self.over.as_ref().is_some_and(|over| over.thread == id);
            if code == EXCEPTION_BREAKPOINT {
                if self.planted.contains(&address) {
                    return self.breakpoint(id, address);
                }
                if !self.loader_break_seen {
                    self.loader_break_seen = true;
                    return Ok(Next::Continue(DBG_CONTINUE));
                }
            } else if code == EXCEPTION_SINGLE_STEP {
                if stepping_over {
                    self.end_step_over()?;
                    if !stepping {
                        return Ok(Next::Continue(DBG_CONTINUE));
                    }
                }
                if stepping {
                    return self.step(id);
                }
            } else {
                if stepping {
                    self.interrupted(id, address)?;
                }
                if stepping_over {
                    self.end_step_over()?;
                }
            }
            Ok(Next::Continue(DBG_EXCEPTION_NOT_HANDLED))
        }

        fn steps_all(&self) -> bool {
            self.all && self.thread.is_some()
        }

        fn breakpoint(&mut self, id: u32, address: u64) -> Result<Next, WatchError> {
            let thread = self.thread_handle(id)?;
            let mut context = get_context(thread)?;
            context.0.Rip = address;
            // A hit that was queued before the byte was put back only has to run the instruction again.
            if self.over.is_some() || self.armed.is_none_or(|armed| armed.address != address) {
                if self.steps_all() {
                    context.0.EFlags |= TRAP_FLAG;
                }
                set_context(thread, &context)?;
                return Ok(Next::Continue(DBG_CONTINUE));
            }
            match self.phase {
                Phase::Entry => {
                    self.calls += 1;
                    if self.calls < self.call {
                        // An earlier call: past the breakpoint at full speed, and it stays.
                        self.step_over(id, thread, context)?;
                        return Ok(Next::Continue(DBG_CONTINUE));
                    }
                    self.disarm()?;
                    self.thread = Some(id);
                    self.entry_rsp = context.0.Rsp;
                    self.back = u64::from_le_bytes(read(self.process, self.entry_rsp)?);
                    for (_, &other) in self.threads.iter().filter(|(other, _)| self.all && **other != id) {
                        self.lost |= trap(other).is_err();
                    }
                    self.ask(id, thread, context)
                }
                Phase::Running { rsp } if self.thread == Some(id) && context.0.Rsp >= rsp => {
                    self.disarm()?;
                    if context.0.Rsp > self.entry_rsp {
                        return Ok(Next::Done);
                    }
                    self.ask(id, thread, context)
                }
                // Another thread, or a deeper call of the same function by the traced one.
                _ => {
                    self.step_over(id, thread, context)?;
                    Ok(Next::Continue(DBG_CONTINUE))
                }
            }
        }

        /// The traced thread has run one instruction.
        fn step(&mut self, id: u32) -> Result<Next, WatchError> {
            let thread = self.thread_handle(id)?;
            let context = get_context(thread)?;
            if self.thread == Some(id) && context.0.Rsp > self.entry_rsp {
                return Ok(Next::Done);
            }
            self.ask(id, thread, context)
        }

        /// The thread is stopped before an instruction, with no breakpoint set.
        fn ask(&mut self, id: u32, thread: HANDLE, mut context: Context) -> Result<Next, WatchError> {
            let c = &context.0;
            let registers = [
                c.Rax, c.Rcx, c.Rdx, c.Rbx, c.Rsp, c.Rbp, c.Rsi, c.Rdi, c.R8, c.R9, c.R10, c.R11, c.R12, c.R13, c.R14,
                c.R15,
            ];
            let step = Step { address: c.Rip, registers };
            let traced = self.thread == Some(id);
            if traced {
                self.last = step;
            }
            let process = self.process;
            let halt = Halt {
                thread: id,
                step,
                again: std::mem::take(&mut self.again),
                base: self.base.unwrap_or(0),
                modules: &self.modules,
                alone: if self.all { !self.lost } else { self.threads.len() <= self.helpers.len() + 1 },
                read: &|address, bytes| read_some(process, address, bytes),
            };
            match (self.seen)(&halt) {
                Go::End => return Ok(Next::Done),
                Go::To { address, rsp } => {
                    self.arm(address)?;
                    self.phase = Phase::Running { rsp };
                    set_context(thread, &context)?;
                    return Ok(Next::Continue(DBG_CONTINUE));
                }
                Go::Step if traced => self.phase = Phase::Stepping,
                Go::Step => {}
            }
            context.0.EFlags |= TRAP_FLAG;
            set_context(thread, &context)?;
            Ok(Next::Continue(DBG_CONTINUE))
        }

        /// The instruction raised an exception of the program. Its handler runs freely; if it goes back to the
        /// instruction, the stepping goes on there.
        fn interrupted(&mut self, id: u32, address: u64) -> Result<(), WatchError> {
            let thread = self.thread_handle(id)?;
            let mut context = get_context(thread)?;
            context.0.EFlags &= !TRAP_FLAG;
            set_context(thread, &context)?;
            if self.all {
                self.lost = true;
                // Only the end of the call is still seen.
                if self.thread == Some(id) && matches!(self.phase, Phase::Stepping) {
                    self.arm(self.back)?;
                    self.phase = Phase::Running { rsp: self.entry_rsp };
                }
                return Ok(());
            }
            if self.last.address == address {
                let [_, _, _, _, rsp, ..] = self.last.registers;
                self.again = true;
                self.arm(address)?;
                self.phase = Phase::Running { rsp };
            }
            Ok(())
        }

        fn step_over(&mut self, id: u32, thread: HANDLE, mut context: Context) -> Result<(), WatchError> {
            let Some(armed) = self.armed else { return Ok(()) };
            write_byte(self.process, armed.address, armed.original)?;
            context.0.EFlags |= TRAP_FLAG;
            set_context(thread, &context)?;
            // The others must not pass the address while the breakpoint is out.
            let mut suspended = Vec::new();
            for (&other, &handle) in &self.threads {
                // SAFETY: the handle of a thread that has not exited, given by a debug event.
                if other != id && unsafe { SuspendThread(handle) } != u32::MAX {
                    suspended.push(handle);
                }
            }
            self.over = Some(StepOver { thread: id, suspended });
            Ok(())
        }

        fn end_step_over(&mut self) -> Result<(), WatchError> {
            let Some(over) = self.over.take() else { return Ok(()) };
            if let Some(armed) = self.armed {
                write_byte(self.process, armed.address, INT3)?;
            }
            for handle in over.suspended {
                // SAFETY: a thread suspended here cannot have exited since.
                unsafe { ResumeThread(handle) };
            }
            Ok(())
        }

        fn arm(&mut self, address: u64) -> Result<(), WatchError> {
            let [original] = read::<1>(self.process, address)?;
            write_byte(self.process, address, INT3)?;
            self.armed = Some(Breakpoint { address, original });
            self.planted.insert(address);
            Ok(())
        }

        fn disarm(&mut self) -> Result<(), WatchError> {
            let Some(armed) = self.armed.take() else { return Ok(()) };
            write_byte(self.process, armed.address, armed.original)
        }

        fn thread_handle(&self, id: u32) -> Result<HANDLE, WatchError> {
            self.threads.get(&id).copied().ok_or(WatchError::Failed("find the thread", ERROR_INVALID_HANDLE))
        }
    }

    fn failed(what: &'static str) -> WatchError {
        // SAFETY: reads the error code of this thread.
        WatchError::Failed(what, unsafe { GetLastError() })
    }

    fn wait(milliseconds: u32) -> Result<DEBUG_EVENT, u32> {
        let mut event = DEBUG_EVENT::default();
        // SAFETY: the event is a live value that the call writes.
        let got = unsafe { WaitForDebugEvent(&mut event, milliseconds) };
        // SAFETY: reads the error code of this thread.
        if got == 0 { Err(unsafe { GetLastError() }) } else { Ok(event) }
    }

    /// The file handle that comes with an event and that the debugger has to close.
    fn event_file(event: &DEBUG_EVENT) -> Option<Handle> {
        match event.dwDebugEventCode {
            // SAFETY: the event code says which member of the union was written.
            CREATE_PROCESS_DEBUG_EVENT => Some(Handle(unsafe { event.u.CreateProcessInfo }.hFile)),
            // SAFETY: the event code says which member of the union was written.
            LOAD_DLL_DEBUG_EVENT => Some(Handle(unsafe { event.u.LoadDll }.hFile)),
            _ => None,
        }
    }

    fn final_path(file: HANDLE) -> Option<Vec<u16>> {
        let mut path = vec![0_u16; 32_768];
        // SAFETY: the length given is that of the buffer. A handle that is not valid makes the call fail.
        let length =
            unsafe { GetFinalPathNameByHandleW(file, path.as_mut_ptr(), path.len() as u32, FILE_NAME_NORMALIZED) };
        let length = length as usize;
        if length == 0 || length >= path.len() {
            return None;
        }
        path.truncate(length);
        Some(path)
    }

    fn open_nul() -> Result<Handle, WatchError> {
        let name: [u16; 4] = [b'N'.into(), b'U'.into(), b'L'.into(), 0];
        let inherited = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        // SAFETY: the name ends in NUL and the attributes live through the call.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &inherited,
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE { Err(failed("open NUL")) } else { Ok(Handle(handle)) }
    }

    fn read<const N: usize>(process: HANDLE, address: u64) -> Result<[u8; N], WatchError> {
        let mut bytes = [0; N];
        if read_some(process, address, &mut bytes) != N { Err(failed("read the program")) } else { Ok(bytes) }
    }

    /// Reads up to the first byte that is not there.
    fn read_some(process: HANDLE, address: u64, bytes: &mut [u8]) -> usize {
        let mut got = 0;
        // SAFETY: the length is that of the buffer. The address is in the other process, where the system checks it.
        unsafe {
            ReadProcessMemory(process, address as usize as *const _, bytes.as_mut_ptr().cast(), bytes.len(), &mut got)
        };
        got
    }

    /// The field of the headers of a loaded file.
    fn size_of_image(process: HANDLE, base: u64) -> Option<u64> {
        let headers = u32::from_le_bytes(read(process, base.checked_add(0x3c)?).ok()?);
        let size = base.checked_add(u64::from(headers))?.checked_add(0x50)?;
        Some(u32::from_le_bytes(read(process, size).ok()?).into())
    }

    fn write_byte(process: HANDLE, address: u64, byte: u8) -> Result<(), WatchError> {
        let at = address as usize as *const std::ffi::c_void;
        let mut protection = 0;
        // SAFETY: the address is in the other process, where the system checks it.
        let opened = unsafe { VirtualProtectEx(process, at, 1, PAGE_EXECUTE_READWRITE, &mut protection) };
        if opened == 0 {
            return Err(failed("set a breakpoint"));
        }
        // SAFETY: one byte is read from a live value.
        let wrote = unsafe { WriteProcessMemory(process, at, (&raw const byte).cast(), 1, null_mut()) };
        let result = if wrote == 0 { Err(failed("set a breakpoint")) } else { Ok(()) };
        let mut previous = 0;
        // SAFETY: puts back the protection that the first call gave.
        unsafe { VirtualProtectEx(process, at, 1, protection, &mut previous) };
        // SAFETY: the range is the byte that was written.
        unsafe { FlushInstructionCache(process, at, 1) };
        result
    }

    fn set_context(thread: HANDLE, context: &Context) -> Result<(), WatchError> {
        // SAFETY: an aligned context that GetThreadContext filled; the thread is stopped by the debug event.
        let done = unsafe { SetThreadContext(thread, &context.0) };
        if done == 0 { Err(failed("set the registers")) } else { Ok(()) }
    }

    /// Lets a thread stop after its next instruction.
    fn trap(thread: HANDLE) -> Result<(), WatchError> {
        let mut context = get_context(thread)?;
        context.0.EFlags |= TRAP_FLAG;
        set_context(thread, &context)
    }

    fn get_context(thread: HANDLE) -> Result<Context, WatchError> {
        let mut context = Context(CONTEXT::default());
        context.0.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
        // SAFETY: an aligned, writable context; the thread is stopped by the debug event.
        let done = unsafe { GetThreadContext(thread, &mut context.0) };
        if done == 0 { Err(failed("read the registers")) } else { Ok(context) }
    }

    pub(super) fn same_file_name(path: &[u16], name: &str) -> bool {
        let path = String::from_utf16_lossy(path);
        path.rsplit(['\\', '/']).next().is_some_and(|file| file.to_lowercase() == name.to_lowercase())
    }

    /// The command line that CommandLineToArgvW splits back into the path and the arguments, with its NUL.
    pub(super) fn command_line(path: &[u16], args: &[Vec<u16>]) -> Option<Vec<u16>> {
        const QUOTE: u16 = b'"' as u16;
        // The first word has no escapes, so it cannot hold a quote.
        if path.contains(&0) || path.contains(&QUOTE) || args.iter().any(|arg| arg.contains(&0)) {
            return None;
        }
        let mut line = vec![QUOTE];
        line.extend_from_slice(path);
        line.push(QUOTE);
        for arg in args {
            line.push(b' '.into());
            quote(arg, &mut line);
        }
        line.push(0);
        Some(line)
    }

    fn quote(arg: &[u16], line: &mut Vec<u16>) {
        const QUOTE: u16 = b'"' as u16;
        const BACKSLASH: u16 = b'\\' as u16;
        let special = |&unit: &u16| unit == QUOTE || [b' ', b'\t', b'\n', 0x0b].map(u16::from).contains(&unit);
        if !arg.is_empty() && !arg.iter().any(special) {
            line.extend_from_slice(arg);
            return;
        }
        line.push(QUOTE);
        // Backslashes count only before a quote, where each has to be doubled.
        let mut backslashes = 0;
        for &unit in arg {
            if unit == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = if unit == BACKSLASH { backslashes + 1 } else { 0 };
            line.push(unit);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::x64::{command_line, same_file_name};

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn quotes_what_needs_it() {
        let args = [wide("plain\\"), wide(""), wide("a b"), wide("say \"hi\""), wide("a\\\"b"), wide("c:\\my dir\\")];
        let expected = "\"c:\\a b\\x.exe\" plain\\ \"\" \"a b\" \"say \\\"hi\\\"\" \"a\\\\\\\"b\" \"c:\\my dir\\\\\"\0";
        assert_eq!(command_line(&wide("c:\\a b\\x.exe"), &args), Some(wide(expected)));
    }

    #[test]
    fn refuses_what_cannot_be_said() {
        assert_eq!(command_line(&wide("a\"b"), &[]), None);
        assert_eq!(command_line(&wide("a"), &[wide("b\0c")]), None);
    }

    #[test]
    fn finds_the_module_by_file_name() {
        assert!(same_file_name(&wide("\\\\?\\C:\\Build\\Kernel.DLL"), "kernel.dll"));
        assert!(!same_file_name(&wide("\\\\?\\C:\\Build\\mykernel.dll"), "kernel.dll"));
        assert!(!same_file_name(&[], "kernel.dll"));
        assert!(!same_file_name(&[0xd800], "kernel.dll"));
    }
}
