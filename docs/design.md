# Design

Status: layers 1 to 4 work; counting with `--counters` has only been run by an account without the right to it. `diff`, `show`, `why` and `export` read x86-64 and AArch64 PE, COFF objects and ELF, archives of objects, and WebAssembly modules.

## Purpose

Someone changes source code to get better machine code. asmway says what appeared, what went away, where in the source it comes from, why, and whether the change worked. The source is always at hand, so there is no decompiler.

## Layers

Each layer works without the ones after it.

1. **Static diff.** Pairs functions and loops of two builds and reports findings: checks, calls, divisions of integers and of floats, spills, loads and stores at a fixed address, branches, shuffles, scalar conversions, early exits, vector width, unrolling and the number of loops. A finding is in the main loop, in a loop for the rest, or outside the loops; outside them only checks, calls and tests for overlapping memory count. An overlap test is one where two compares in a block hold each of two addresses against the end of the other's range; that it appeared or is gone is not said when the other build compares a distance, which can be the same test in another form. Of a main loop that holds other loops in both builds, the width, unrolling, shuffles and branches are not reported; the inner loops are compared. Versions of one source loop, of which a test before them picks one, are one loop with the counts of the version that has the most; the path of a `continue` is no loop of its own. Divisions, branches, shuffles, conversions and early exits are counted as the most that one way through a turn passes. What it still reads wrongly is in [`experiments/unseen-pairs.md`](experiments/unseen-pairs.md). How far an address gets in one turn, which tells unrolling, the loops for the rest and fixed addresses, comes from following the registers through a turn as sums of what they held at its start (`turn.rs`). A spill is a value that is parked in the function's own frame, or an argument that is read again from where the caller put it on the stack.
2. **Reasons.** Joins findings with debug information (line, inlined function) and the compiler's optimization remarks.
3. **Profile.** Puts samples of a real run on functions and loops.
4. **Trace and cache.** Records the instructions and addresses of one call of one function, and simulates the caches on them: the path taken, hits and misses for each load and store, working set, stride.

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
- Programs can be watched on Windows only. A trace needs x86-64.
- The standard output of a watched program is discarded.
- `profile --counters` reads hardware cache misses and branch mispredictions through ETW. It needs the right to profile the system, and virtual machines often give none; without either, only the time is shown. A hit lands some instructions after the one that missed (skid).

| Need | How | Limit |
|---|---|---|
| time of each function and loop | stop the threads of the program at intervals and read where they are | time inside the kernel is not split up; stopping slows the program |
| did the change help | the cycles of a process, over repeated runs of both builds | a short function has to be repeated by the program |
| the path that ran, and the address of each load and store | the debugger interface, one instruction at a time | very slow: one call, at most 200,000 instructions of the function itself |
| L1, L2 and L3 misses | a simulation over that trace | a model; the cache sizes are those of the machine, or of a current desktop core where the system does not give them |

### Sampling

- A timer of high resolution ticks every millisecond. Each wait varies by a quarter each way, so that the ticks do not beat with a period of the program.
- A thread counts only when it ran for at least one part in 20 of the time since the last tick, by its cycle count. Stopping costs a thread some cycles, so a waiting one would otherwise look as if it ran.
- A thread is stopped, read and let go with nothing allocated or locked in between.
- Threads are listed with `NtGetNextThread`: the documented way reads those of the whole system, which can take longer than many ticks.
- Modules are listed while the program runs, again when an address is in none of them: once it has ended they cannot be listed.

### Cycles

The two builds run in turn, 15 times each unless `--runs` says otherwise, so that a machine that gets warmer or busier favours neither. The result is the change of the median and a 95 % range from resampling. Below 5 runs there is no comparison. Where the processor has kinds of cores, the program stays on the fastest.

## How a function is shown

| View | What it gives |
|---|---|
| structure | the blocks as nested loops, branches, checks and switches. What does not nest is a `goto`. Nesting stops at 64 levels, so that walking the tree can recurse. |
| values | for each loop, what one turn hands to the next: a step, or the longest chain of instructions, which bounds how fast the loop can go; and what is only read. `why` follows a value back to where it was written. |
| chart | the function as a Mermaid flowchart. Above 60 nodes only the loops and the ways between them. |

`show` prints the structure with the values: the outline. It has lines such as `check if <condition>: <kind>`, `memory: loads 4 bytes [..]` and `N spill loads and stores`. `--full` adds the instructions; in WebAssembly, stack code is folded into statements such as `l2 = rotl(l2, 7)`. `--chart` gives the chart instead. `export` writes a file for each function with the outline and the assembly, and no chart; a short function without loops has only the assembly.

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
- `isa.rs` is the one place that asks which instruction set the code has: decoding, instruction text, the condition of a jump, what sets flags, register names. The stages after it know none. Each set keeps its own instruction meaning; control flow, loops, data flow and pairing are shared.
- Decoders from crates: `iced-x86`, `yaxpeax-arm`, `wasmparser`; `object` and `pdb` for the containers, `addr2line` for DWARF. Vector instructions are decoded.
- Rust and clang (C and C++) come first. Another language, such as Zig, is added when it is needed or asked for. Names come as data, not as code: a language that writes a `.names` file beside its build needs nothing here for them (`renames.rs`). There are no plugins; a table is all that was needed so far. What a language needs of its own: how its names read when it writes no such file, which of its functions never return, and how its compiler is asked for remarks and passes.
- Output for people, and JSON (`diff --json`) for agents that edit, build and compare in a loop.

## Not built

- Watching programs on Linux. It has the same split: `ptrace` for the trace, and `perf_event_open` where the system allows it.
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
