# Design

Status: layers 1 to 4 work. `diff`, `show`, `why` and `export` read x86-64 and AArch64 PE, COFF objects and ELF, archives of objects, WebAssembly modules, JVM classes and jars, and .NET assemblies.

## Purpose

Someone changes source code to get better machine code. asmway says what appeared, what went away, where in the source it comes from, why, and whether the change worked. The source is always at hand, so there is no decompiler.

## Layers

Each layer works without the ones after it.

1. **Static diff.** Pairs functions and loops of two builds and reports findings: checks, calls, divisions of integers and of floats, spills, loads and stores at a fixed address, branches, shuffles, scalar conversions, early exits, vector width, unrolling and the number of loops. A finding is in the main loop, in a loop for the rest, or outside the loops; outside them only checks, calls and tests for overlapping memory count. An overlap test is one where two compares in a block hold each of two addresses against the end of the other's range; that it appeared or is gone is not said when the other build compares a distance, which can be the same test in another form. Of a main loop that holds other loops in both builds, the width, unrolling, shuffles and branches are not reported; the inner loops are compared. Versions of one source loop, of which a test before them picks one, are one loop with the counts of the version that has the most; the path of a `continue` is no loop of its own. Divisions, branches, shuffles, conversions and early exits are counted as the most that one way through a turn passes. What it still reads wrongly is in [`experiments/unseen-pairs.md`](experiments/unseen-pairs.md). How far an address gets in one turn, which tells unrolling, the loops for the rest and fixed addresses, comes from following the registers through a turn as sums of what they held at its start (`turn.rs`). A spill is a value that is parked in the function's own frame, or an argument that is read again from where the caller put it on the stack.
2. **Reasons.** Joins findings with debug information (line, inlined function) and the compiler's optimization remarks.
3. **Profile.** Puts samples of a real run on functions and loops, with the callers of each function and its time with all that it calls, and compares saved profiles.
4. **Trace and cache.** Records the instructions and addresses of one call of one function, and simulates the caches on them: the path taken, hits and misses for each load and store, working set, stride.

## Bytecode

The loaders of the JVM and of .NET split each method into operations (`bytecode.rs`): what it does, what it takes from the stack and leaves there, where it jumps. One walker follows the stack over them.

A PE file is read as CIL where it holds CIL only, or also code that was compiled ahead of time from it; C++/CLI is read as native code. Lines and the names of locals come from the portable PDB, beside the file or in it. Lambdas, iterators and async methods stay under the names that the compiler gave them.

- An allocation is a call to `new T`, so `diff`, `calls` and `refs` see it without knowing of it. Boxing is a call too: `Integer.valueOf` in Java, `box T` in CIL.
- `newobj` of CIL calls the constructor where the build has it, and `new T` else. Whether `T` is a struct, which takes no memory of the heap, is not known there.
- A field of the build is a variable with a made-up address, which is how `refs` finds its readers and writers.
- What the runtime does with the code is not said: it inlines, leaves out bounds checks and removes allocations. A finding tells of the code that the compiler made, not of speed.
- Catch and finally blocks are not shown by `show`; their calls and fields are still found by `refs` and `calls`.
- `unused` lists fields that nothing reads, and results of static and private methods that no caller takes; a constant is left out, as its value is in the code that uses it. A member is found through the classes above the one that code names.
- `profile` of Java code loads an agent of its own into the JVM (`crates/asmway-jvm-agent`, over JVMTI). The agent writes where the JIT puts each method and what it inlined there, and the threads are stopped as for native programs. Calls are followed through compiled code and through the frames of the interpreter, which say where in the bytecode they are; the agent wrote where the bytecode of each method of each loaded class lies. Both depend on the layout that HotSpot has, which differs between Java 8 and 9.
- `profile` of a .NET program stops its threads itself, as for native programs, and takes from the runtime, over EventPipe, only where the JIT put each method and its offsets in the IL. The sampler of the runtime stops a thread only where the collector could, so it counts a loop that calls something as what runs after the loop. Calls are followed with the unwind data of the files and, through the code of the JIT, with what the first instructions of each method do to the stack; that code is copied from the process while it runs, and copied again when a call returns to where the copy has nothing yet. A method that was compiled again while it ran (on-stack replacement) lies on the frame of its first code, and is left by the first instructions of both. Time in a method that the JIT inlined is that of its caller, since no event says which code came of it; the report names what was inlined into the methods that take time (`MethodJitInliningSucceeded`), and `--no-inline` has the runtime inline nothing (`DOTNET_JitNoInline`, which .NET 8 ignores). Of code compiled ahead of time the events give the names only, so its offsets in the IL are read from the assembly (the DebugInfo section of ReadyToRun, packed otherwise since .NET 10), and it is left by the unwind data of that file.
- `profile --allocations` shows what the samples of the runtime say was allocated: the sampled allocations of JVMTI, one in about 256 KB, and `GCAllocationTick` of .NET, one in about 100 KB. Each is put on the method of the build that is nearest in its stack, so what a library allocated counts for the code that called it.
- `profile` of a WebAssembly module has wasmtime compile it to a file, runs that file and stops its threads as for native programs. Where the code of the file was loaded is found by its bytes in the copied memory, and `wasmtime objdump --addrmap` gives the map from the code to the module. The guest profiler of wasmtime samples only where a function starts or a loop turns.
- `unused` of WebAssembly lists the results that every direct call drops, of functions that are not exported and not in a table. Which parts of linear memory are read is not known, so no variables or fields.
- `cache` and `waste` are not for bytecode. Jars inside a jar and zip64 are not read.

## Every finding says what it rests on

| Basis | Source |
|---|---|
| read | the machine code |
| reported | the compiler's remarks |
| measured | samples or cycles of a run |
| simulated | a cache model over a trace |
| inferred | a pattern; may be wrong |

Measured and simulated are never mixed in one number. A cache model does not know the hardware prefetcher, the other cores or speculation, so it explains a miss; it does not state the time.

## Runs need no administrator rights

- No command needs administrator rights or opens an elevation prompt.
- asmway starts the program it looks at, and collects by itself. No other tool has to be installed.
- Programs can be watched on x86-64 Windows and Linux. On Linux asmway is the tracer (`ptrace`) of the program that it starts, which needs no root; where a container or `kernel.yama.ptrace_scope` 3 forbids that, `cycles` still works.
- The standard output of a watched program is discarded.
- `profile --counters` reads hardware cache misses and branch mispredictions, on Windows through ETW and on Linux with `perf_event_open`. It needs the right to profile the system, on Linux a `kernel.perf_event_paranoid` of 2 or less, and virtual machines often give none; without either, only the time is shown. A hit lands some instructions after the one that missed (skid).
- On Windows, with `--counters`, the program stays off the first core. On an i9-13900K with Windows 11 the counters of that core stopped 9 to 520 ms after the start, without a word from the system, so that a third of the events was counted. Off it, a loop that has to mispredict 200 million times in the mean gave 200.5 to 202.0 million in three runs.
- The counters of another core can stop too, so `--counters` says when less than 95 % of the run was counted. On Linux the system says for how long it counted; this was tried with its software clocks only, as the machine at hand had no counters under Linux. On Windows, `TotalCycles` is counted beside the events, and its hits on the threads of the program, times the median time between two hits on one processor, are compared with the processor time that Windows gives. Runs left to themselves gave 100 %; runs held on the first core gave 0 to 25 %, with as few mispredictions. Windows accepts the sources whose names end in `Fixed`, but on that machine the two that were tried sent nothing. Nothing is said for a run under 100 ms, or where the clock does not go.
- Cache misses are what the processor asked memory for, also ahead of the program: 10 million loads at random places in 256 MB gave 25 million.

| Need | How | Limit |
|---|---|---|
| time of each function and loop | stop the threads of the program at intervals and read where they are | time inside the kernel is not split up; stopping slows the program |
| did the change help | the cycles of a process, over repeated runs of both builds | a short function has to be repeated by the program |
| the path that ran, and the address of each load and store | the debugger interface, one instruction at a time | very slow: one call, at most 200,000 instructions of the function itself |
| heap memory that nothing reads | the same, with all calls | one thread, and only the usual allocators |
| L1, L2 and L3 misses | a simulation over that trace | a model; the cache sizes are those of the machine, or of a current desktop core where the system does not give them |

### Sampling

- A timer of high resolution ticks every millisecond. Each wait varies by a quarter each way, so that the ticks do not beat with a period of the program.
- A thread counts only when it ran for at least one part in 20 of the time since the last tick, by its cycle count. Stopping costs a thread some cycles, so a waiting one would otherwise look as if it ran.
- A thread that waits in a call of the system is not stopped. To be stopped it would have to run first, and where the program is busy on all the processors it may use, that took 100 ms and more.
- A thread is stopped, read and let go with nothing allocated or locked in between.
- On Linux a thread is asked to stop and stops when its turn comes, while the others go on. Four busy threads on one core gave 1,624 samples in 1,650 ms there.
- On Windows a thread that is ready but not running stops only when it runs, and reading it waits for that turn. So each stop is made by one of up to 64 helper threads, which suspend, read and resume the thread, and the sampler does not wait for them. In 3 s, four busy threads on one core give 2,224 samples and 45 without the helpers, 16 threads on four cores 8,762 and 64; one thread alone gives 2,216. The shares of the functions and the work that the program got done stay the same.
- On Linux a program is told that it ended before its last stretch is in its processor time, so asmway waits a millisecond. Without that, 768 of 1,000 short runs read too little.
- On Windows, threads are listed with `NtGetNextThread`: the documented way reads those of the whole system, which can take longer than many ticks. New ones are asked for at every tick, so that a thread that lives shortly is seen.
- Modules are listed while the program runs, again when an address is in none of them: once it has ended they cannot be listed.
- The time in another module is put on the function that the calls entered it by, not on the one that ran: what is called from outside is exported, so it has a name without a PDB, and it is what the user can change. `--callers` finds the inner ones too, by name or by address.
- A PDB that is not beside its file is looked for by the id in the file, in the folders where debuggers keep them; the debug file of a stripped ELF file by its build id, where distributions and the client of debuginfod put them. Of an ELF debug file only the names of the functions are used. Debug files of .NET are asked from Microsoft as well. What Ubuntu has in debug packages only, as its builds of .NET, comes from the package of the same name and version on launchpad.net, which serves them over HTTPS; it is unpacked with `dpkg-deb` and `tar`, not installed, and all its debug files are kept by build id, so one download serves the other libraries of the package. `profile` does not fetch anything; it writes the commands for the files whose functions it showed by address. Only `symbols` uses the network, by running `curl`: what is asked for tells the server which files a user looks at, and a client for HTTPS would be the largest dependency.

### Calls

- While a thread is stopped, its registers and up to 1 MB of its stack are copied. Another thread of asmway then follows the calls, with the unwind data that x86-64 programs have: `.pdata` on Windows (`unwind.rs`), `.eh_frame` on Linux (`frames.rs`). The program needs no special build. The C library musl is built without that data, so the paths of a static Linux program end where they reach it.
- With a limit of 64 KB, the calls of way's compiler were cut in 9 of 10 samples and those of rustc in 2 of 10; with 1 MB in almost none, and the processor time that was measured did not change. A path that is cut is said to be so, and never guessed.
- Inlined functions come from the debug information. A caller is the nearest function of the user; one of a library in between is named with `through`. A call in tail position leaves no trace, and functions that the linker folded into one have one name.
- `--callers` turns the paths around (`stacks.rs`): the callers of one function, their callers, and so on, with shares of the time of that function. Only functions of the user are steps; `through` names the library one that the function was called through. A recursive function counts for its outermost call, and a caller stands once on a way. What brings less than 2 % is summed up as `others`. A saved file has the paths by name, over all runs.
- A file of `--save` keeps the samples by offset from the start of the program, and the build id. `show` and `diff --profile` put the share of the time beside loops, the arms of branches and findings from it, and beside instructions in full detail. A share is of all samples of the run, and holds everything under its line. The time of a finding is that of the innermost loop around it in the old build, or of its block outside of loops: a processor stops some instructions after the slow one, and what is lost in a loop is lost in all of it. `--hot` leaves out a loop or an arm with less than 5 % of the time of the function, and says its size and share; with less than 100 samples in the function it leaves out nothing. Under 100 samples (`FEW`) the shares are said to be too few to tell: at 100 samples a share of one half is known to within about ten points (two standard errors), enough to say where most of the time is.
- Two saved profiles are compared by the median of the runs. A change counts when a 99 % range from resampling leaves out zero, and it is 1 % of the time of the program and 3 % of that of the function or more: the clock of the processor differs from one series of runs to the next. Between series of the same program, 1 of 28 pairs with 5 runs and 2 of 28 with 10 showed a change of one function.

### Heap memory that nothing reads

- `waste` follows one call and all that it calls, one instruction at a time (`asmway_watch::follow`), and keeps for each byte of the heap whether something read it since it was written (`run/heap.rs`). It counts what a block has unread when it is freed or shrunk, and what is written again before a read. `cache` uses the same way of following, and runs the calls at full speed.
- The functions of the allocator are run at full speed: `RtlAllocateHeap` and its like in `ntdll.dll`, `malloc` and its like in the C library or in the program, those of mimalloc and jemalloc, and what `--alloc` and `--free` name. Memory from another allocator, or straight from the system, is not seen.
- A move of a value from place to place is no read (`x86/memory.rs` says which instructions only move). Each byte of the registers and of the memory keeps which byte of the heap its value is from, and that one is read when something works with the value: a sum, a test, an address, or an instruction that is not known to move only.
- What is in memory or in a register of a result when the call ends can be used later, and counts as read. The stack below does not.
- All that a system call is given, and what that points to in its first 128 bytes, counts as read.
- What other threads read is not seen, so it is said when there are any. Threads that Windows makes for itself do not count. With `--threads` every thread goes by one instruction at a time from the start of the call, also through the allocator, as a breakpoint would stop all of them. On Windows a thread that raises an exception is not followed any more, which is said the same way.
- A block that is there when the call ends is not judged.
- A library that writes the ends of a block twice in one call, as `memset` does, wrote them once.
- 5,000,000 instructions are followed unless `--steps` says otherwise.

### Cycles

Cycles are those of the clock of the processor that goes at one pace: Windows counts them for each process, and on Linux they are the processor time at the pace of that clock.

The two builds run in turn, one after the other, in 15 turns unless `--runs` says otherwise; the build that runs first changes from turn to turn. The two runs of a turn are paired: the ratio of new to old cycles of a turn cancels a slowdown that hits both, such as a busier machine. The result is the median of the ratios and a 95 % range from resampling the turns, each with its two runs. The median, not the mean, so that one disturbed turn does not move it. Below 5 turns there is no comparison. Where the processor has kinds of cores, the program stays on the fastest; so it does in `profile` and `cache`. `--cores` replaces every choice that asmway makes itself, also that of leaving the first core.

## Definitions, references and calls

`find`, `def`, `refs` and `calls` ask one index (`index/`), which is made again for each command: 10,000 functions take 0.2 s.

- A symbol is a function, a variable, a name from outside, or a function that only has inlined copies. The files of one command are linked by raw name. Two symbols are one where the compiler made the name; a plain name of C can be a `static` of each file.
- Uses come from the instructions, from the places in data that hold an address, and from the inlined frames of the debug information. Those places are read from the relocations of the file. A program that is only loaded at a fixed address has none, so there each 8 bytes that are the address of a symbol count.
- The code that only the unwinder jumps to is read too. Between it can be tables that look like code, so only its calls to the start of a function count.
- A small function that calls nothing needs no unwind data, so without a symbol no table has it. `load/hidden.rs` finds it by the calls and the pointers to it, in code that belongs to nothing else. Without its PDB, asmway.exe gave 1,172 more functions; the PDB has 966 of them, and has no symbol for the rest. The end is that of the last instruction that can be reached. A stripped ELF file takes its functions from `.eh_frame` (`elf.rs`), and the calls find those without an entry. Without symbols a cold part of a function, which the compiler puts apart, has an entry of its own, so it is a function here: no table says that it belongs to another. In the standard library of Rust 1.98 without its symbols, 2,284 of 2,287 functions are found for x86-64 and 2,382 of 2,383 for AArch64, and nothing else.
- A read of a slot that the linker or the loader fills is shown as `address`: it gets the address of what the slot names.
- What is not known is said: the calls through a pointer, in `calls` for each function, and in `refs` when the address of the function is taken.
- Compared with `llvm-objdump` on asmway itself, the calls of the 100 most called functions were 25,125; 36 were missing, in functions that no table of the file names, and none was wrong.
- In WebAssembly only calls are followed: an address there is a number like any other.

## What is made and not used

`unused` (`index/unused.rs`, `index/results.rs`) says of the whole build what nothing reads. It leaves a thing out where a read cannot be ruled out, so what it lists can be trusted more than what it does not list.

- A variable: some instruction writes it, none reads it or takes its address, no data holds its address and no other file can use it. `inc [x]` is a write when neither its flags nor its old value go anywhere. A program that loads, adds and stores in three instructions reads it.
- A field: some code that knows the type writes it, none reads it, and another field of the type is read. A function with a variable whose type leads to this one must not read that far behind a pointer of which nothing is known. A type is left out too when a function in another file, one without lines, or one that is called through a register or memory gets a pointer to it or to something that leads to it: nobody sees what is read there.
- A result: an instruction works out what is in the return register at a return, for nothing else, and after no call of the function it is read. A caller that returns right after the call hands it on, and then its own callers count. The function must have a call and no use of its address. A build without optimization puts results in the stack frame: a value is followed through a slot that no other code can get to, and one that a caller puts in a slot which nothing reads is dropped. What the check of an overflow leaves in the register is no result.
- WebAssembly is not read.

## Names and notes of the user

`name` writes them to `app.notes` beside `app.exe` (`given.rs`). `app.names` is another file: a compiler writes that one again with every build. Its line `# file` has a hash of the whole file and not the id of the notes, as a compiler can work that out without reading its own output as a program.

```text
app::parse_header  read_header  called once for each file

build e5bde701a6b563bd
0x140001320  hash_block  FNV over one block
app::parse_header@50  rest_loop
app::parse_header[rsp+0x28]  -  the length
```

- A line is a place, a name and a note, with two spaces or more between them, and `-` for no name.
- A place that is a whole name is true for every build that has it. An address, an offset or a stack slot is something else in the next build, so it stands under the id of its build, a hash of the code, and is left out for any other, which is said on standard error.
- `name --from` carries them to a new build (`carry.rs`) by the pairs of `diff`. A function keeps its name when its code changed, and a loop when `diff` pairs it with one loop. Any other instruction and a stack slot are carried only when each instruction of the function is where it was; a constant or the target of a call may differ. A wrong name is worse than a lost one: where several have the name of a function that changed, or of a variable, nothing is carried. Data without a name in the file is never found again.
- The analysis and the pairs of `diff` go by the names of the file; the given ones are only put in the text at the end. So calling a function `panic` does not make it one. A profile that `--save` writes has the names of the file too.
- Under a text stands which of its names come from the user, with their places. The JSON of the index has the given name as `name`, and the one of the file as `symbol`.

## How a function is shown

| View | What it gives |
|---|---|
| structure | the blocks as nested loops, branches, checks and switches. What does not nest is a `goto`. Nesting stops at 64 levels, so that walking the tree can recurse. |
| values | for each loop, what one turn hands to the next: a step, or the longest chain of instructions, which bounds how fast the loop can go; and what is only read. `why` follows a value back to where it was written. |
| chart | the function as a Mermaid flowchart. Above 60 nodes only the loops and the ways between them. |

`show` prints the structure with the values: the outline. It has lines such as `check if <condition>: <kind>`, `memory: loads 4 bytes [..]` and `N spill loads and stores`. `--full` adds the instructions; in WebAssembly, stack code is folded into statements such as `l2 = rotl(l2, 7)`. `--chart` gives the chart instead. A loop's head names the innermost line of the user's own code, and for an inlined loop also its function and the outermost line, where it was inlined. `export` writes a file for each function with the outline and the assembly, and no chart; a short function without loops has only the assembly.

## Types and variables

Read from the PDB, the CodeView of an object file or the DWARF, and only when a command shows them, because they are most of the debug information. The text is written for a reader that searches: each line has all of its place.

```text
Header+0x18  length  u64
```

- `export` writes `types.txt` with the types that the written functions and the user's variables are made of, and `globals.txt`; `--all` adds the rest. The file of a function, and `show --full`, start with its parameters and variables: the type, the register or the stack slot, and from which offset to which.
- The variables of an inlined function are left out, and so is a place that takes a calculation. `not kept` is said for a variable without a place.
- `fields.rs` names the memory operand of an instruction. It starts from the variables that a register, the stack or a global holds, and follows a pointer through copies, sums, loads and indexes. Where two paths bring different pointers of one type, the type names them (`node.next`); where they differ in more, there is no name. An index is `[]` only when its step fits the element. Where a `union` or an `enum` can have several things at a place, the path stops before them.
- A whole register that is put in the stack frame is known there until something else can be in the slot: a store over it, a store with an index, or, from the lowest address of the frame that is given away, any call and any store through a pointer. Where nothing is known of a value, its copies are still known to be one value. Builds without optimization put a parameter in the frame before the debug information has it there, and this names the copies too.
- `refs` of a field (`types/reach.rs`, `index/field.rs`) goes by the type and the offset, not by the name, so a field is found inside another type and in a load of several fields. The code of an inlined function counts only where a variable of the function around it leads there. The address of the first field is the one of the whole, and is not listed.
- What a register holds is lost at a call that may overwrite it. A name can be missing where the debug information is wrong or silent; names given with `name` have no type, so no field comes from them.
- Formats that say less: a PDB has no line for the declaration of a variable, and that of rustc has no number for the forms of an `enum`. CodeView does not say when a constant is true, so the text says `at times`. The variables of WebAssembly that are in memory are not listed.

## Passes

`asmway passes` runs the compiler with `-print-changed=quiet` and `-filter-print-funcs=<symbol>`: rustc and `cargo rustc` through `-C llvm-args`, clang through `-mllvm`, opt and llc as they are. With the last three it takes LLVM IR of any language. It reads LLVM IR and machine IR, and counts after each pass:

| Counted | In |
|---|---|
| instructions, blocks, loops, widest vector, divisions, calls, loads, stores | IR and machine IR |
| stack loads and stores of the register allocator | machine IR only |

Only passes that change something worth saying get a line. With two builds, they are shown from the first pass where the builds part.

## Shape

- Rust. `asmway-core` is pure (bytes in, findings out); `asmway` does files and processes. `asmway-watch` calls the system to watch a program, and is the only crate that may use `unsafe`.
- The core is a row of stages that only share the types of `model.rs`: load, decode, blocks and loops, stack, shape, pairing, findings, report.
- The functions, variables, lines and types of a build are read at the same time (`load::parts`), and its functions are worked on by all cores (`parallel.rs`); the result does not depend on how many there are.
- `isa.rs` is the one place that asks which instruction set the code has: decoding, instruction text, the condition of a jump, what sets flags, register names. The stages after it know none. Each set keeps its own instruction meaning; control flow, loops, data flow and pairing are shared.
- Decoders from crates: `iced-x86`, `yaxpeax-arm`, `wasmparser`; `object` for the containers, `pdb` for the functions of a PDB, `addr2line` for DWARF. Vector instructions are decoded.
- Rust and clang (C and C++) come first. Another language, such as Zig, is added when it is needed or asked for. Names come as data, not as code: a language that writes a `.names` file beside its build needs nothing here for them (`renames.rs`). There are no plugins; a table is all that was needed so far. What a language needs of its own: how its names read when it writes no such file, which of its functions never return, and how its compiler is asked for remarks and passes.
- Output for people, and JSON (`diff --json`) for agents that edit, build and compare in a loop.

## Skill

[`skills/asmway/SKILL.md`](../skills/asmway/SKILL.md) is built into the binary, so it matches the commands; a test reads its command lines with the table of the commands. `skill` works as the one of [issueway](https://github.com/NyxWays/issueway/blob/master/docs/design.md#agent-skill), where the folders of each agent and their sources are. The last line of an installed file has the version that wrote it and a checksum, which tells a file that was changed from an older one.

## Not built

- Which load missed in hardware (Intel PEBS, AMD IBS) is not looked into.

## Not read

- 32-bit x86 and ARM, ARM64EC, big-endian ELF, Mach-O and WebAssembly components.
- Source lines of a PE file without its `pdb`.
- Compressed DWARF sections.

## Not now

Decompiling, firmware and app packages, a window, patching binaries, proofs of equivalence, drivers.

## Prior art

- zword: answers for agents, and what was read kept apart from what was inferred. Compared in [`experiments/zword-diff.md`](experiments/zword-diff.md).
- NoCompiler (Apache-2.0, https://github.com/nocompiler-dev/NoCompiler): decoders checked against LLVM's with no wrong answer allowed, and negatives in the test corpus (`benchmarks/equivalence/README.md`).
