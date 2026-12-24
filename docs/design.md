# Design

Status: a plan. Nothing here is built.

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
| measured | hardware counters of a run |
| simulated | a cache model over a trace |
| inferred | a pattern; may be wrong |

Measured and simulated are never mixed in one number. A cache model does not know the hardware prefetcher, the other cores or speculation, so it explains a miss; it does not state the time.

## Sources of dynamic data

| Need | Candidate | Limit |
|---|---|---|
| time per instruction | `samply`, ETW on Windows; `perf` on Linux | samples can land beside the instruction that was slow |
| L1, L2, L3 and TLB misses, branch misses | hardware counters through ETW or `perf` | few counters at once; virtual machines often give none; P and E cores of a hybrid CPU differ, so a run is pinned to one core |
| which load missed, and its latency | Intel PEBS, AMD IBS | the way to them on Windows is not looked into yet |
| the path that ran | Intel PT, or instrumentation such as DynamoRIO | PT has no data addresses; instrumentation slows the program and is for short runs |
| cache behaviour that repeats exactly | our own simulator over a trace | a model |
| wasm | an instrumented interpreter | the native code that an engine makes from it is another program |

asmway reads what these tools record. It does not write a profiler or a driver.

## Shape

- Rust. A pure core (bytes in, findings out) and a thin command that does files and processes.
- Decoders from crates: `iced-x86` (MIT), then `wasmparser`, then an AArch64 one; `object` for the containers. Vector instructions are decoded from the first version.
- x86-64 and wasm keep their own instruction meaning. Control flow, loops, data flow and pairing are shared.
- Output for people, and JSON for agents that edit, build and compare in a loop.

## Order

1. `asmway diff A B` on x86-64 COFF, PE and ELF, right on every case of [`cases/`](../cases/README.md), the two quiet ones first.
2. Lines and reasons.
3. Import of a `samply` profile, then counters.
4. Trace and cache simulation.
5. wasm, then AArch64.

## Not now

Decompiling, firmware and app packages, a window, patching binaries, proofs of equivalence.

## Prior art

- zword: answers for agents, and what was read kept apart from what was inferred. Compared in [`experiments/zword-diff.md`](experiments/zword-diff.md).
- NoCompiler (Apache-2.0, https://github.com/nocompiler-dev/NoCompiler): decoders checked against LLVM's with no wrong answer allowed, and negatives in the test corpus (`benchmarks/equivalence/README.md`).
