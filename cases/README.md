# Cases

Each folder is one source change, `before` to `after` in Rust, C (`c-`) or C++ (`cpp-`), whose exported function is `kernel`. `sh tools/build-cases.sh` builds them into `target/cases/`, for x86-64, wasm32 and, where they are C or C++, AArch64.

The table is what the machine code shows with rustc 1.98.1 (LLVM 22.1.8), `-C opt-level=3 -C target-cpu=x86-64-v3`, and clang 22.1.4, `-O3 -march=x86-64-v3 -ffreestanding`, on x86_64-pc-windows-msvc. It was read from the assembly. Another compiler version may give another answer, so a change of `rust-toolchain.toml` or of clang means reading them again.

| Case | Gone | New |
|---|---|---|
| `bounds-check-table` | the bounds check in the loop | the loop is unrolled by 8 |
| `bounds-check-in-remainder` | two bounds checks in the scalar remainder loop | two slice checks before the loops, a 4-lane loop for the remainder |
| `bounds-check-already-hoisted` | nothing in a loop | nothing in a loop: the one check was before the loop already |
| `call-inlined` | the call in the loop | the loop is unrolled by 8 |
| `division-by-constant` | `div` in the loops, the zero check | 8-lane loops that multiply and shift |
| `early-exit` | the exit from the middle of the loop | a loop of 4 x 32 bytes, an 8-byte loop for the remainder |
| `float-sum-lanes` | | an 8-lane loop in place of scalar adds; the lanes go through the stack once, after the loop |
| `spill` | the stack loads and stores in the loop | two loops in place of one |
| `store-in-loop` | the store to `total` in each step | one store after the loop |
| `unwrap-in-loop` | the panic branch in the loop | the loop is unrolled by 8, with a branch for each element |
| `vec-growth` | the capacity check and the call that grows the vector in the loop | one allocation before the loops, an 8-lane loop |
| `same-loop-new-shape` | nothing | nothing: other registers and other loop control, the same loops |
| `c-restrict` | the overlap tests before the loops | nothing |
| `c-store-to-local` | the store to `*total` in each step | one store after the loops |
| `c-early-exit-removed` | the exit from the middle of the loop | a loop of 4 x 32 bytes, a 16-byte loop and a scalar loop for the rest |
| `c-branch-to-select` | the branch and the store of one byte for each element | the 32-byte loop stores whole vectors and is unrolled by 4 |
| `c-load-out-of-loop` | the loads of `count` and `gain` in each step | an 8-lane loop, 4 vectors a turn, and loops for the rest |
| `c-loop-split` | the stack loads and stores in the loop | two loops in place of one |
| `c-end-pointer` | the unrolling by 8 with its loop for the rest | nothing |
| `cpp-virtual-to-direct` | the virtual call in the loop | the loop is unrolled by 8 |
| `cpp-struct-of-arrays` | the shuffles that gathered the fields | nothing: the same 8-lane loop, 4 vectors a turn |
| `cpp-quiet-span` | nothing | nothing: the same loops |
| `arc-clone-in-loop` | the two atomic steps of the count, its overflow check and the drop call in the loop | an 8-lane loop, 4 vectors a turn |
| `checked-sum-widened` | the exit from the loop at an overflow | an 8-lane load widened to 64 bits, 4 vectors a turn; one range test after the loops |
| `flat-matrix` | the check of the row index and the load of the row pointer in the loop for the rest | 32-byte vectors in place of 16-byte ones, one division before the loops |
| `float-to-byte-unchecked` | the clamps, the conversions one by one, and most of the shuffles that took each lane out and put it back | whole vectors are converted |
| `option-nonzero` | the branch on the tag for each element | an 8-lane loop, 4 vectors a turn |
| `split-halves` | the bounds check in the loop for the rest | a 16-byte loop for the rest |
| `string-with-capacity` | nothing in the loop: its two capacity checks for each word stay | a loop that adds up the lengths, one allocation before the loops |
| `copy-loop-to-copy-from-slice` | nothing | nothing: `memcpy` on both sides |
| `max-by-hand` | nothing | nothing: the same `vpmaxud` loops |
| `widen-before-divide` | nothing | nothing: the division had 32 bits already |
| `c-float-reassociate` |  | an 8-lane loop with 4 sums in place of a chain of scalar steps |
| `c-loop-interchange` | the scalar inner loop that steps over a row each time | an 8-lane inner loop |
| `c-prefetch-blocks-vectors` | the 8-lane loop | nothing: a scalar loop with a prefetch |
| `depth-scan-stats` | | four stores of the totals in each step of a loop that jumps through a table |
| `levenshtein-row` | the bounds check of the inner loop, the store to `row[0]` in the outer one | the inner loop is unrolled by 2 on x86-64 |
| `banded-alignment` | one of two bounds checks in the inner loop | the test of the band |
| `bfs-seen-bits` | | a bounds check and more stack loads for each edge, a second `memset` before the loops |
| `bitmap-filter` | the test of each bit | a loop over the words around one over their set bits |
| `histogram-lanes` | | a loop that adds up the four tables, a second `memset` and a stack probe before the loops |
| `helper-not-inlined` | the vector loop over the cells | a call for each cell |
| `c-interval-merge` | nothing | nothing: the same loops, one of them over a pointer in place of an index |
| `dispatch-two-inlined-loops` | nothing | nothing: the same instructions. Two loops from two inlined functions, called in one line |

`expected.txt` has the findings that `asmway diff` must give for `kernel`, written from the assembly before the tool gave its first answer. For the 13 cases from `arc-clone-in-loop` on, the file was made from the answer of the tool, and then compared with a reading of the assembly by one who did not know that answer. Its first line is the number of instructions on each side that can be reached, the padding inside the function included, but not the `ud2` after a panic call: when that is not right, the compiler makes other code, and the file has to be written again. `sh tools/check.sh` compares them.

`tools/build-cases.sh` also builds [`shown.rs`](../crates/asmway/tests/shown/shown.rs), whose names of fields and types from a real PDB are compared with `expected.txt` beside it. `ASMWAY_WRITE=1 cargo test -p asmway --test shown` writes that file again.

The eight from `depth-scan-stats` on are from the pairs of [`docs/experiments/unseen-pairs.md`](../docs/experiments/unseen-pairs.md), whose rules the tool did not have when it first saw them. Their files are its answers after the repairs, compared with the assembly by others.

`expected-wasm.txt` and `expected-a64.txt` have the findings for wasm32 with `simd128` and, of the C and C++ cases, for aarch64-linux-gnu. They were made and compared in the same way. Where the reading and the file say different things, it is this:

- `cpp-struct-of-arrays`, wasm: loads of one lane count as shuffles, as inserts from memory do on x86-64.
- `cpp-virtual-to-direct`: the load of the function from the vtable is not counted, because its address is itself loaded in the turn.

`bounds-check-already-hoisted`, `same-loop-new-shape`, `cpp-quiet-span`, `copy-loop-to-copy-from-slice`, `max-by-hand`, `widen-before-divide` and `c-interval-merge` are there for false findings: the code differs and there is nothing to report about the loops.
