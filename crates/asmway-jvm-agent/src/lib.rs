//! The agent that `asmway profile` loads into a JVM with `-agentpath:<this>=<file>`. It writes to the file, line by
//! line with tabs between the parts:
//!
//! - `C address size`: code of a compiled method,
//! - `P offset method:bci ...`: the methods, the inlined one first, of the code before this offset in it,
//! - `D address size name`: other code that the JVM made,
//! - `M method class name descriptor`: the names of a method, before the first line that has its number,
//! - `A bytes class method:bci ...`: a sampled allocation, with the calls, the innermost first.
//!
//! WHY: compiled by `asmway-watch` from this one file and put into the program, so it uses the standard library only.
//! The tables of functions are those of `jvmti.h`, by their numbers there.

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_void};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write as _;
use std::sync::{Mutex, OnceLock};

/// A pointer to a pointer to a table of functions, as both `JavaVM` and `jvmtiEnv` are.
type Env = *const *const *const c_void;
type Handle = *mut c_void;

/// Bytes of allocation between two samples, on average.
const INTERVAL: i32 = 256 * 1024;
const DEPTH: usize = 64;
/// `JVMTI_VERSION_11`, which has the sampled allocations.
const VERSION: i32 = 0x300B_0000;

const SET_EVENT_NOTIFICATION_MODE: usize = 2;
const DEALLOCATE: usize = 47;
const GET_CLASS_SIGNATURE: usize = 48;
const GET_METHOD_NAME: usize = 64;
const GET_METHOD_DECLARING_CLASS: usize = 65;
const GET_STACK_TRACE: usize = 104;
const SET_EVENT_CALLBACKS: usize = 122;
const GENERATE_EVENTS: usize = 123;
const ADD_CAPABILITIES: usize = 142;
const SET_HEAP_SAMPLING_INTERVAL: usize = 156;

const FIRST_EVENT: u32 = 50;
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

/// `jvmtiCompiledMethodLoadInlineRecord`.
#[repr(C)]
struct InlineRecord {
    kind: i32,
    major: i32,
    minor: i32,
    pcs: i32,
    info: *const PcStack,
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

static OUTPUT: OnceLock<Mutex<Output>> = OnceLock::new();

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
    if let Some(Ok(mut output)) = OUTPUT.get().map(Mutex::lock) {
        with(&mut output);
    }
}

unsafe extern "system" fn compiled(
    env: Env,
    method: Handle,
    size: i32,
    code: *const u8,
    _map_length: i32,
    _map: *const c_void,
    info: *const InlineRecord,
) {
    output(|output| {
        // SAFETY: the method is being reported as loaded.
        unsafe { output.name(env, method) };
        let mut lines = format!("C\t{}\t{size}\n", code as usize);
        // SAFETY: the record is null or one of the kind that it says, and lives through the event.
        let record = unsafe { info.as_ref() }.filter(|record| record.kind == INLINE_INFO && !record.info.is_null());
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
    let Some((what, path)) = options.split_once(',') else { return 1 };
    let allocations = what == "alloc";
    let Ok(file) = File::create(path) else { return 1 };
    let _ = OUTPUT.set(Mutex::new(Output { file, named: HashSet::new() }));
    let mut env: Env = std::ptr::null();
    // SAFETY: `GetEnv` is the seventh function of a `JavaVM`, the pointer for the answer is valid, and the types of the
    // functions below are theirs. The capabilities and callbacks are read before the calls return.
    unsafe {
        let get: unsafe extern "system" fn(Env, *mut Env, i32) -> i32 = function(vm, 7);
        if get(vm, &mut env, VERSION) != 0 {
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
        let mut callbacks = [std::ptr::null::<c_void>(); EVENTS];
        for (event, callback) in [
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
            // What was made before the agent was there.
            let generate: unsafe extern "system" fn(Env, u32) -> i32 = function(env, GENERATE_EVENTS);
            generate(env, DYNAMIC_CODE_GENERATED);
        }
    }
    0
}
