# What zword's diff says about the cases

Question: is a general binary diff enough, so that asmway has no reason to exist?

zword 0.2.4 (Apache-2.0, https://github.com/sai2fast/zword), the Windows x64 release with SHA-256 `c05e379e4aa4bff5a2a45cf4117b1c5998e27c1670c566e9cf01c7ffcdbf9179`, run on 2026-12-24 on both sides of each case, each with its PDB loaded:

```sh
zword types-load <side>/kernel.dll <side>/kernel.pdb
zword diff before/kernel.dll after/kernel.dll --view pair --function kernel --limit 256
```

| Case | Similarity (of 1000) | Instructions | Pseudocode lines | Opaque statements in the diff |
|---|---|---|---|---|
| `bounds-check-already-hoisted` | 870 | 53 → 55 | +3 −3 | 0 |
| `bounds-check-in-remainder` | 210 | 77 → 75 | +43 −34 | 12 |
| `bounds-check-table` | 204 | 21 → 67 | +33 −13 | 0 |
| `call-inlined` | 157 | 24 → 52 | +29 −7 | 0 |
| `division-by-constant` | 52 | 74 → 77 | +83 −33 | 47 |
| `early-exit` | 197 | 13 → 78 | +75 −9 | 33 |
| `float-sum-lanes` | 207 | 39 → 67 | +45 −28 | 26 |
| `same-loop-new-shape` | 413 | 43 → 44 | +17 −20 | 0 |
| `spill` | 199 | 143 → 118 | +65 −90 | 0 |
| `store-in-loop` | 360 | 54 → 46 | +26 −35 | 0 |
| `unwrap-in-loop` | 181 | 20 → 90 | +146 −10 | 0 |
| `vec-growth` | 276 | 52 → 78 | +66 −32 | 16 |

An opaque statement is `__opaque("instruction semantics are not implemented")`.

## What it does well

- It paired `kernel` in all twelve cases and answered in under a second each.
- The scalar pseudocode is right to the eye: the removed check of `bounds-check-table` can be read from it.
- It says what was read and what was inferred.

## What it leaves to the reader

- **No finding.** The answer is blocks, calls, constants and pseudocode lines. That a check left a loop, that a loop became a vector loop or that a value is spilled is for the reader to see.
- **No quiet case.** `same-loop-new-shape` scores 413, about as different as cases where the loop changed for real.
- **AVX code is opaque**, which is the part an optimization is about.
- **The panic function has no name** in the diff (`fn_355`, `fn_unmatched`), with the PDB loaded.
- **No source line and no reason.** It reads binaries, so this is not its job.

## What the compiler's remarks add

`rustc -C remark=all -C debuginfo=2` on the `before` sides:

| Case | Remark |
|---|---|
| `early-exit` | `before.rs:4` loop not vectorized: Auto-vectorization of loops with potentially faulting load is not supported |
| `float-sum-lanes` | `before.rs:5` loop not vectorized: cannot prove it is safe to reorder floating-point operations |
| `call-inlined` | `before.rs:10` `mix` not inlined into `kernel` because it should never be inlined: noinline function attribute |
| `spill` | `before.rs:2` 14 spills, 17 reloads |

`unwrap-in-loop` and `division-by-constant` have no remark that names the cause, so remarks do not replace reading the machine code.

## Answer

asmway has a reason to exist if it names the change, stays quiet when nothing changed, reads vector code, and gives the line and the reason. A diff of blocks or pseudocode is not worth building again.

zword gave the error `diff features are unreadable after they were published` once, when three of its commands ran at the same time on one store. One after another, they all worked.
