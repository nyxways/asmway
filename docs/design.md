# Design

Status: layer 1 works on x86-64 PE, COFF and ELF. The rest is a plan.

## Purpose

Someone changes source code to get better machine code. asmway says what appeared, what went away, where in the source it comes from, why, and whether the change worked. The source is always at hand, so there is no decompiler.

## Layers

Each layer works without the ones after it.

1. **Static diff.** Pairs functions and loops of two builds and reports findings: checks and panic branches, vector width, unrolling, calls, divisions, spills, loads and stores, each with "in a loop" or "outside".
2. **Reasons.** Joins findings with debug information (line, inlined function) and the compiler's optimization remarks.
3. **Profile.** Puts samples of a real run on the loops of layer 1, so the findings are in the order of the time they take.
4. **Trace and cache.** Records the instructions and addresses of a short run, and simulates the caches on them: hits and misses for each load, working set, stride, false sharing.

## Every finding says what it rests on

| Basis | Source |
|---|---|
| read | the machine code |
| reported | the compiler's remarks |
| measured | samples, cycles or hardware counters of a run |
| simulated | a cache model over a trace |
| inferred | a pattern; may be wrong |

Measured and simulated are never mixed in one number. A cache model does not know the hardware prefetcher, the other cores or speculation, so it explains a miss; it does not state the time.

## Runs need no administrator rights

- The default commands need no administrator rights and open no elevation prompt.
- asmway starts the program it looks at, and collects by itself. No other tool has to be installed.
- `--counters` is the one exception. Without the right, only its part is left out.

| Need | How, on Windows | Limit |
|---|---|---|
| time of each function and loop | stop the threads of the program at intervals and read where they are | time inside the kernel is not split up; stopping slows the program |
| did the change help | the cycle count of a thread, over repeated runs of both builds | a short function has to be repeated; P and E cores differ, so runs stay on one kind |
| the path that ran, and the address of each load and store | the debugger interface, one instruction at a time | very slow: one function, a short run |
| L1, L2, L3 and branch misses, and their cause | a simulation over that trace | a model |
| real cache and branch misses | `--counters`: hardware counters through ETW | needs the system profiling right; few counters at once; virtual machines often give none |

Linux has the same split: `ptrace` for the trace, and `perf_event_open` where the system allows it. Which load missed in hardware (Intel PEBS, AMD IBS) is not looked into yet.

## Shape

- Rust. `asmway-core` is pure (bytes in, findings out); `asmway` does files and processes. What calls the system to watch a program is a crate of its own, the only one that may use `unsafe`.
- The core is a row of stages that only share the types of `model.rs`: load, decode, blocks and loops, stack, shape, pairing, findings, report.
- Decoders from crates: `iced-x86` (MIT), then `wasmparser`, then an AArch64 one; `object` for the containers. Vector instructions are decoded from the first version.
- Rust and clang (C and C++) come first. Another language, such as Zig, is added when it is needed or asked for. What a language needs of its own: how its names read, which of its functions never return, and how its compiler is asked for remarks and passes.
- x86-64 and wasm keep their own instruction meaning. Control flow, loops, data flow and pairing are shared.
- Output for people, and JSON for agents that edit, build and compare in a loop.

## Order

1. `asmway diff A B` on x86-64 COFF, PE and ELF, right on every case of [`cases/`](../cases/README.md), the two quiet ones first.
2. Lines and reasons.
3. Sampling and cycle comparison.
4. Trace and cache simulation, then `--counters`.
5. wasm, then AArch64.

## Not now

Decompiling, firmware and app packages, a window, patching binaries, proofs of equivalence, drivers.

## Prior art

- zword: answers for agents, and what was read kept apart from what was inferred. Compared in [`experiments/zword-diff.md`](experiments/zword-diff.md).
- NoCompiler (Apache-2.0, https://github.com/nocompiler-dev/NoCompiler): decoders checked against LLVM's with no wrong answer allowed, and negatives in the test corpus (`benchmarks/equivalence/README.md`).
