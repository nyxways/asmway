//! The agent that `asmway profile` loads into a JVM with `-agentpath:<this>=<file>`, or into one that already runs
//! with `jcmd <process> JVMTI.agent_load`. It writes to the file, line by
//! line with tabs between the parts:
//!
//! - `C address size`: code of a compiled method,
//! - `P offset method:bci ...`: the methods, the inlined one first, of the code before this offset in it,
//! - `D address size name`: other code that the JVM made,
//! - `M method class name descriptor`: the names of a method, before the first line that has its number,
//! - `A bytes class method:bci ...`: a sampled allocation, with the calls, the innermost first,
//! - `I address size method`: where the bytecode of a method is in memory, which a frame of the interpreter points into,
//! - `V major`: the version of the JVM, which is 1 before Java 9.
//!
//! WHY: compiled by `asmway-watch` from this one file and put into the program, so it uses the standard library only.
//! The tables of functions are those of `jvmti.h`, by their numbers there.

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_void};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock};

/// A pointer to a pointer to a table of functions, as both `JavaVM` and `jvmtiEnv` are.
type Env = *const *const *const c_void;
type Handle = *mut c_void;

/// Bytes of allocation between two samples, on average.
const INTERVAL: i32 = 256 * 1024;
const DEPTH: usize = 64;
/// `JVMTI_VERSION_11`, which has the sampled allocations.
const VERSION_OF_ALLOCATIONS: i32 = 0x300B_0000;
/// `JVMTI_VERSION_1_2`, which has all that the code needs, so that older JVMs can be profiled.
const VERSION_OF_CODE: i32 = 0x3001_0200;

const SET_EVENT_NOTIFICATION_MODE: usize = 2;
const DEALLOCATE: usize = 47;
const GET_VERSION_NUMBER: usize = 88;
const GET_CLASS_SIGNATURE: usize = 48;
const GET_CLASS_METHODS: usize = 52;
const GET_METHOD_NAME: usize = 64;
const GET_METHOD_DECLARING_CLASS: usize = 65;
const GET_LOADED_CLASSES: usize = 78;
const GET_METHOD_LOCATION: usize = 71;
const GET_STACK_TRACE: usize = 104;
const SET_EVENT_CALLBACKS: usize = 122;
const DISPOSE_ENVIRONMENT: usize = 127;
/// `JNI_VERSION_1_6`.
const VERSION_OF_JNI: i32 = 0x0001_0006;
const GENERATE_EVENTS: usize = 123;
const ADD_CAPABILITIES: usize = 142;
const SET_HEAP_SAMPLING_INTERVAL: usize = 156;

const FIRST_EVENT: u32 = 50;
const VM_INIT: u32 = 50;
const CLASS_PREPARE: u32 = 56;
const COMPILED_METHOD_LOAD: u32 = 68;
const DYNAMIC_CODE_GENERATED: u32 = 70;
const SAMPLED_OBJECT_ALLOC: u32 = 86;
const EVENTS: usize = 39;

/// Bits of `jvmtiCapabilities`.
const CAN_GENERATE_COMPILED_METHOD_LOAD: u32 = 27;
const CAN_GENERATE_SAMPLED_OBJECT_ALLOC: u32 = 43;

#[repr(C)]
struct Frame {
    method: Handle,
    location: i64,
}

/// `jvmtiCompiledMethodLoadRecordHeader`, with which each record starts.
#[repr(C)]
struct Record {
    kind: i32,
    major: i32,
    minor: i32,
    next: *const Record,
}

/// `jvmtiCompiledMethodLoadInlineRecord`.
#[repr(C)]
struct InlineRecord {
    header: Record,
    pcs: i32,
    info: *const PcStack,
}

/// The record of the inlined methods, among the records of a compiled method.
///
/// # Safety
///
/// `record` is null or the first of the records that the JVM gave, each with the parts that its kind says.
unsafe fn inline_record<'a>(mut record: *const Record) -> Option<&'a InlineRecord> {
    loop {
        // SAFETY: as the caller says.
        let header = unsafe { record.as_ref() }?;
        if header.kind == INLINE_INFO {
            // SAFETY: a record of this kind is an `InlineRecord`.
            return unsafe { record.cast::<InlineRecord>().as_ref() };
        }
        record = header.next;
    }
}

#[repr(C)]
struct PcStack {
    pc: *const u8,
    frames: i32,
    methods: *const Handle,
    bcis: *const i32,
}

const INLINE_INFO: i32 = 2;

struct Output {
    file: File,
    /// The methods whose names are in the file.
    named: HashSet<usize>,
}

static OUTPUT: Mutex<Option<Output>> = Mutex::new(None);
/// The environment that sends the events, so that they can be ended.
static ENVIRONMENT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// The size of the `ConstMethod` of HotSpot, behind which the bytecode of a method lies.
static CONST_METHOD: OnceLock<Option<usize>> = OnceLock::new();

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleA(name: *const c_char) -> Handle;
    fn GetProcAddress(module: Handle, name: *const c_char) -> Handle;
}

#[cfg(not(windows))]
unsafe extern "C" {
    fn dlsym(module: Handle, name: *const c_char) -> Handle;
}

/// The address of a variable that the JVM exports, or null.
fn exported(name: &CStr) -> Handle {
    // SAFETY: the names end in 0, and the calls only look them up.
    #[cfg(windows)]
    unsafe {
        let jvm = GetModuleHandleA(c"jvm.dll".as_ptr());
        if jvm.is_null() { jvm } else { GetProcAddress(jvm, name.as_ptr()) }
    }
    // SAFETY: as above; null stands for every library that is open to all.
    #[cfg(not(windows))]
    unsafe {
        dlsym(std::ptr::null_mut(), name.as_ptr())
    }
}

/// From the list of its types that HotSpot exports for debuggers.
fn const_method_size() -> Option<usize> {
    let number = |name| {
        // SAFETY: each of these names a variable of 64 bits.
        unsafe { exported(name).cast::<u64>().as_ref() }.and_then(|&number| usize::try_from(number).ok())
    };
    let name_at = number(c"gHotSpotVMTypeEntryTypeNameOffset")?;
    let size_at = number(c"gHotSpotVMTypeEntrySizeOffset")?;
    let stride = number(c"gHotSpotVMTypeEntryArrayStride")?;
    // SAFETY: it names a variable that points to the list.
    let mut entry = *unsafe { exported(c"gHotSpotVMTypes").cast::<*const u8>().as_ref() }?;
    loop {
        // SAFETY: each entry has a name and a size at these places, and the entry after the last has no name.
        unsafe {
            let name = entry.add(name_at).cast::<*const c_char>().read();
            if name.is_null() {
                return None;
            }
            if CStr::from_ptr(name) == c"ConstMethod" {
                return usize::try_from(entry.add(size_at).cast::<u64>().read()).ok();
            }
            entry = entry.add(stride);
        }
    }
}

/// # Safety
///
/// `env` has a table with a function of this number, whose type is `F`.
unsafe fn function<F: Copy>(env: Env, number: usize) -> F {
    // SAFETY: as the caller says. A function pointer and a data pointer have one size.
    unsafe { std::mem::transmute_copy(&*(*env).add(number - 1)) }
}

/// Takes a text that the JVM gave and hands its memory back.
///
/// # Safety
///
/// `text` is null or a text that a call of `env` allocated.
unsafe fn take(env: Env, text: *mut c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: it ends in 0 and lives until it is handed back below.
    let owned = unsafe { CStr::from_ptr(text) }.to_string_lossy().replace(['\t', '\n'], " ");
    // SAFETY: the function of this number gives memory of the JVM back.
    unsafe {
        let deallocate: unsafe extern "system" fn(Env, *mut c_char) -> i32 = function(env, DEALLOCATE);
        deallocate(env, text);
    }
    owned
}

/// # Safety
///
/// `class` is a reference to a class that is valid on this thread.
unsafe fn class_of(env: Env, class: Handle) -> String {
    let mut signature = std::ptr::null_mut();
    // SAFETY: the type is that of the function, and the pointer for the answer is valid.
    unsafe {
        let get: unsafe extern "system" fn(Env, Handle, *mut *mut c_char, *mut *mut c_char) -> i32 =
            function(env, GET_CLASS_SIGNATURE);
        get(env, class, &mut signature, std::ptr::null_mut());
        take(env, signature)
    }
}

impl Output {
    /// Writes the names of a method, once.
    ///
    /// # Safety
    ///
    /// `method` is a method that is loaded.
    unsafe fn name(&mut self, env: Env, method: Handle) {
        if !self.named.insert(method as usize) {
            return;
        }
        let (mut class, mut name, mut descriptor) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: the types are those of the functions, and the pointers for the answers are valid.
        let line = unsafe {
            let declaring: unsafe extern "system" fn(Env, Handle, *mut Handle) -> i32 =
                function(env, GET_METHOD_DECLARING_CLASS);
            let named: unsafe extern "system" fn(
                Env,
                Handle,
                *mut *mut c_char,
                *mut *mut c_char,
                *mut *mut c_char,
            ) -> i32 = function(env, GET_METHOD_NAME);
            if declaring(env, method, &mut class) != 0
                || named(env, method, &mut name, &mut descriptor, std::ptr::null_mut()) != 0
            {
                return;
            }
            let (class, name, descriptor) = (class_of(env, class), take(env, name), take(env, descriptor));
            format!("M\t{}\t{class}\t{name}\t{descriptor}\n", method as usize)
        };
        self.write(&line);
    }

    fn write(&mut self, text: &str) {
        // A full disk ends the report, not the program.
        let _ = self.file.write_all(text.as_bytes());
    }
}

/// Runs `with` on the output, when it is there and no earlier use of it failed.
fn output(with: impl FnOnce(&mut Output)) {
    if let Ok(mut output) = OUTPUT.lock()
        && let Some(output) = output.as_mut()
    {
        with(output);
    }
}

/// The line that says where the bytecode of a method is. `None` for a native or abstract one.
///
/// # Safety
///
/// `method` is a method that is loaded.
unsafe fn bytecode_of(env: Env, method: Handle) -> Option<String> {
    let header = (*CONST_METHOD.get_or_init(const_method_size))?;
    let (mut first, mut last) = (0_i64, 0_i64);
    // SAFETY: the type is that of the function, and the pointers for the answers are valid.
    let failed = unsafe {
        let location: unsafe extern "system" fn(Env, Handle, *mut i64, *mut i64) -> i32 =
            function(env, GET_METHOD_LOCATION);
        location(env, method, &mut first, &mut last) != 0
    };
    if failed || last < 0 {
        return None;
    }
    // SAFETY: a `jmethodID` of HotSpot points to the pointer to its `Method`, whose second word points to its
    // `ConstMethod`.
    let constant = unsafe {
        let pointer = method.cast::<*const usize>().read();
        if pointer.is_null() {
            return None;
        }
        pointer.add(1).read()
    };
    Some(format!("I\t{}\t{}\t{}\n", constant + header, last + 1, method as usize))
}

/// Writes what the interpreter would say of the methods of a class.
///
/// # Safety
///
/// `class` is a reference to a class that is valid on this thread.
unsafe fn methods_of(env: Env, class: Handle) {
    let (mut count, mut methods) = (0, std::ptr::null_mut::<Handle>());
    // SAFETY: the type is that of the function, and the pointers for the answers are valid. It fails for a class that
    // is not prepared.
    unsafe {
        let get: unsafe extern "system" fn(Env, Handle, *mut i32, *mut *mut Handle) -> i32 =
            function(env, GET_CLASS_METHODS);
        if get(env, class, &mut count, &mut methods) != 0 || methods.is_null() {
            return;
        }
    }
    output(|output| {
        // SAFETY: the JVM gave this many, which are methods of a loaded class.
        for &method in unsafe { std::slice::from_raw_parts(methods, usize::try_from(count).unwrap_or_default()) } {
            // SAFETY: as above.
            unsafe {
                output.name(env, method);
                if let Some(line) = bytecode_of(env, method) {
                    output.write(&line);
                }
            }
        }
    });
    // SAFETY: the list is memory of the JVM.
    unsafe {
        let deallocate: unsafe extern "system" fn(Env, *mut Handle) -> i32 = function(env, DEALLOCATE);
        deallocate(env, methods);
    }
}

unsafe extern "system" fn prepared(env: Env, _jni: Env, _thread: Handle, class: Handle) {
    // SAFETY: the class is that of the event.
    unsafe { methods_of(env, class) };
}

/// The classes that were there before the events began.
unsafe extern "system" fn started(env: Env, jni: Env, _thread: Handle) {
    let (mut count, mut classes) = (0, std::ptr::null_mut::<Handle>());
    // SAFETY: the types are those of the functions. The classes are references of this thread until they are handed
    // back, which `DeleteLocalRef`, the 24th function of JNI, does.
    unsafe {
        let get: unsafe extern "system" fn(Env, *mut i32, *mut *mut Handle) -> i32 = function(env, GET_LOADED_CLASSES);
        if get(env, &mut count, &mut classes) != 0 || classes.is_null() {
            return;
        }
        let drop: unsafe extern "system" fn(Env, Handle) = function(jni, 24);
        for &class in std::slice::from_raw_parts(classes, usize::try_from(count).unwrap_or_default()) {
            methods_of(env, class);
            drop(jni, class);
        }
        let deallocate: unsafe extern "system" fn(Env, *mut Handle) -> i32 = function(env, DEALLOCATE);
        deallocate(env, classes);
    }
}

unsafe extern "system" fn compiled(
    env: Env,
    method: Handle,
    size: i32,
    code: *const u8,
    _map_length: i32,
    _map: *const c_void,
    info: *const Record,
) {
    output(|output| {
        // SAFETY: the method is being reported as loaded.
        unsafe { output.name(env, method) };
        let mut lines = format!("C\t{}\t{size}\n", code as usize);
        // SAFETY: the records are those of this event, and live through it.
        let record = unsafe { inline_record(info) }.filter(|record| !record.info.is_null());
        let pcs = record.map_or(&[][..], |record| {
            // SAFETY: the record has this many entries.
            unsafe { std::slice::from_raw_parts(record.info, usize::try_from(record.pcs).unwrap_or_default()) }
        });
        for pc in pcs {
            let count = usize::try_from(pc.frames).unwrap_or_default();
            if count == 0 || pc.methods.is_null() || pc.bcis.is_null() {
                continue;
            }
            // SAFETY: each entry has this many methods and offsets in their bytecode.
            let (methods, bcis) =
                unsafe { (std::slice::from_raw_parts(pc.methods, count), std::slice::from_raw_parts(pc.bcis, count)) };
            let _ = write!(lines, "P\t{}", (pc.pc as usize).wrapping_sub(code as usize));
            for (&method, &bci) in methods.iter().zip(bcis) {
                // SAFETY: a method that was inlined into a loaded one is loaded.
                unsafe { output.name(env, method) };
                let _ = write!(lines, "\t{}:{bci}", method as usize);
            }
            lines.push('\n');
        }
        if pcs.is_empty() {
            let _ = writeln!(lines, "P\t{size}\t{}:0", method as usize);
        }
        output.write(&lines);
    });
}

unsafe extern "system" fn generated(_env: Env, name: *const c_char, address: *const u8, length: i32) {
    // SAFETY: the name ends in 0 and lives through the event.
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy().replace(['\t', '\n'], " ");
    output(|output| output.write(&format!("D\t{}\t{length}\t{name}\n", address as usize)));
}

unsafe extern "system" fn allocated(env: Env, _jni: Env, thread: Handle, _object: Handle, class: Handle, size: i64) {
    let mut frames: [Frame; DEPTH] = std::array::from_fn(|_| Frame { method: std::ptr::null_mut(), location: 0 });
    let mut count = 0;
    // SAFETY: the types are those of the functions, `frames` has the length that is given, and the thread and the class
    // are those of the event.
    let class = unsafe {
        let trace: unsafe extern "system" fn(Env, Handle, i32, i32, *mut Frame, *mut i32) -> i32 =
            function(env, GET_STACK_TRACE);
        if trace(env, thread, 0, DEPTH as i32, frames.as_mut_ptr(), &mut count) != 0 {
            count = 0;
        }
        class_of(env, class)
    };
    // Each sample stands for the bytes between two samples, and a large object for its own.
    let bytes = size.max(i64::from(INTERVAL));
    output(|output| {
        let mut line = format!("A\t{bytes}\t{class}");
        for frame in frames.iter().take(usize::try_from(count).unwrap_or_default()) {
            // SAFETY: a method on the stack of the thread is loaded.
            unsafe { output.name(env, frame.method) };
            let _ = write!(line, "\t{}:{}", frame.method as usize, frame.location.max(0));
        }
        line.push('\n');
        output.write(&line);
    });
}

/// Turns on what the file is for. `options`: `code` or `alloc`, a comma, and the path of the file.
///
/// # Safety
///
/// Called by the JVM, with its `JavaVM` and a text that ends in 0 or null.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Agent_OnLoad(vm: Env, options: *const c_char, _reserved: *mut c_void) -> i32 {
    if options.is_null() {
        return 1;
    }
    // SAFETY: as the caller says.
    let options = unsafe { CStr::from_ptr(options) }.to_string_lossy();
    // SAFETY: as the caller says.
    unsafe { load(vm, &options) }
}

/// As `Agent_OnLoad`, in a JVM that already runs. With the options `stop` it ends what an earlier call began.
///
/// # Safety
///
/// Called by the JVM, with its `JavaVM` and a text that ends in 0 or null.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Agent_OnAttach(vm: Env, options: *const c_char, _reserved: *mut c_void) -> i32 {
    if options.is_null() {
        return 1;
    }
    // SAFETY: as the caller says.
    let options = unsafe { CStr::from_ptr(options) }.to_string_lossy();
    if options == "stop" {
        // SAFETY: as the caller says.
        unsafe { stop() };
        return 0;
    }
    // SAFETY: as the caller says.
    let failed = unsafe { load(vm, &options) };
    let env: Env = ENVIRONMENT.load(Ordering::Acquire).cast_const().cast();
    if failed != 0 || env.is_null() {
        return 1;
    }
    let mut jni: Env = std::ptr::null();
    // SAFETY: the thread that attaches an agent is one of the JVM's, so `GetEnv` gives it its JNI environment. The other
    // types are those of the functions.
    unsafe {
        let get: unsafe extern "system" fn(Env, *mut Env, i32) -> i32 = function(vm, 7);
        if get(vm, &mut jni, VERSION_OF_JNI) != 0 {
            return 1;
        }
        // What was there before: there is no VMInit now, and the code that was compiled is told again.
        started(env, jni, std::ptr::null_mut());
        let generate: unsafe extern "system" fn(Env, u32) -> i32 = function(env, GENERATE_EVENTS);
        generate(env, COMPILED_METHOD_LOAD);
    }
    0
}

/// Ends the events and closes the file.
///
/// # Safety
///
/// Called by a thread of the JVM.
unsafe fn stop() {
    let env: Env = ENVIRONMENT.swap(std::ptr::null_mut(), Ordering::AcqRel).cast_const().cast();
    if !env.is_null() {
        // SAFETY: the environment was not disposed of yet, as it was taken out above.
        unsafe {
            let dispose: unsafe extern "system" fn(Env) -> i32 = function(env, DISPOSE_ENVIRONMENT);
            dispose(env);
        }
    }
    if let Ok(mut output) = OUTPUT.lock() {
        *output = None;
    }
}

/// # Safety
///
/// `vm` is the `JavaVM`.
unsafe fn load(vm: Env, options: &str) -> i32 {
    let Some((what, path)) = options.split_once(',') else { return 1 };
    let allocations = what == "alloc";
    let mut env: Env = std::ptr::null();
    // SAFETY: `GetEnv` is the seventh function of a `JavaVM`, the pointer for the answer is valid, and the types of the
    // functions below are theirs. The capabilities and callbacks are read before the calls return.
    unsafe {
        let get: unsafe extern "system" fn(Env, *mut Env, i32) -> i32 = function(vm, 7);
        if get(vm, &mut env, if allocations { VERSION_OF_ALLOCATIONS } else { VERSION_OF_CODE }) != 0 {
            return 1;
        }
        let wanted = if allocations { CAN_GENERATE_SAMPLED_OBJECT_ALLOC } else { CAN_GENERATE_COMPILED_METHOD_LOAD };
        let mut capabilities = [0u32; 4];
        if let Some(word) = capabilities.get_mut((wanted / 32) as usize) {
            *word |= 1 << (wanted % 32);
        }
        let add: unsafe extern "system" fn(Env, *const u32) -> i32 = function(env, ADD_CAPABILITIES);
        if add(env, capabilities.as_ptr()) != 0 {
            return 1;
        }
        // Only now: without the file asmway knows that this JVM cannot do what was asked.
        let Ok(file) = File::create(path) else { return 1 };
        if let Ok(mut output) = OUTPUT.lock() {
            *output = Some(Output { file, named: HashSet::new() });
        }
        ENVIRONMENT.store(env.cast_mut().cast(), Ordering::Release);
        let number: unsafe extern "system" fn(Env, *mut i32) -> i32 = function(env, GET_VERSION_NUMBER);
        let mut version = 0;
        number(env, &mut version);
        // Before Java 9 it is that of JVMTI, whose major part is 1.
        output(|output| output.write(&format!("V\t{}\n", (version >> 16) & 0xfff)));
        let mut callbacks = [std::ptr::null::<c_void>(); EVENTS];
        for (event, callback) in [
            (VM_INIT, started as *const c_void),
            (CLASS_PREPARE, prepared as *const c_void),
            (COMPILED_METHOD_LOAD, compiled as *const c_void),
            (DYNAMIC_CODE_GENERATED, generated as *const c_void),
            (SAMPLED_OBJECT_ALLOC, allocated as *const c_void),
        ] {
            if let Some(slot) = callbacks.get_mut((event - FIRST_EVENT) as usize) {
                *slot = callback;
            }
        }
        let set: unsafe extern "system" fn(Env, *const *const c_void, i32) -> i32 = function(env, SET_EVENT_CALLBACKS);
        set(env, callbacks.as_ptr(), size_of_val(&callbacks) as i32);
        // Its further arguments are not used, and the JVM passes them in registers that may hold anything.
        let enable: unsafe extern "C" fn(Env, i32, u32, Handle, ...) -> i32 =
            function(env, SET_EVENT_NOTIFICATION_MODE);
        if allocations {
            let interval: unsafe extern "system" fn(Env, i32) -> i32 = function(env, SET_HEAP_SAMPLING_INTERVAL);
            interval(env, INTERVAL);
            enable(env, 1, SAMPLED_OBJECT_ALLOC, std::ptr::null_mut());
        } else {
            enable(env, 1, COMPILED_METHOD_LOAD, std::ptr::null_mut());
            enable(env, 1, DYNAMIC_CODE_GENERATED, std::ptr::null_mut());
            enable(env, 1, VM_INIT, std::ptr::null_mut());
            enable(env, 1, CLASS_PREPARE, std::ptr::null_mut());
            // What was made before the agent was there.
            let generate: unsafe extern "system" fn(Env, u32) -> i32 = function(env, GENERATE_EVENTS);
            generate(env, DYNAMIC_CODE_GENERATED);
        }
    }
    0
}
