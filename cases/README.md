# Cases

Each folder is one source change, `before` to `after` in Rust, C (`c-`) or C++ (`cpp-`), whose exported function is `kernel`. `sh tools/build-cases.sh` builds them into `target/cases/`.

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
| `c-restrict` | the overlap tests before the loops, which are no finding | nothing |
| `c-store-to-local` | the store to `*total` in each step | one store after the loops |
| `c-early-exit-removed` | the exit from the middle of the loop | a loop of 4 x 32 bytes, a 16-byte loop and a scalar loop for the rest |
| `c-branch-to-select` | the branch and the store of one byte for each element | the 32-byte loop stores whole vectors and is unrolled by 4 |
| `c-load-out-of-loop` | the loads of `count` and `gain` in each step | an 8-lane loop, 4 vectors a turn, and loops for the rest |
| `c-loop-split` | the stack loads and stores in the loop | two loops in place of one |
| `c-end-pointer` | the unrolling by 8 with its loop for the rest | nothing |
| `cpp-virtual-to-direct` | the virtual call in the loop | the loop is unrolled by 8 |
| `cpp-struct-of-arrays` | the shuffles that gathered the fields, which are no finding | nothing: the same 8-lane loop, 4 vectors a turn |
| `cpp-quiet-span` | nothing | nothing: the same loops |

`expected.txt` has the findings that `asmway diff` must give for `kernel`, written from the assembly before the tool gave its first answer. Its first line is the number of instructions on each side that can be reached, the padding inside the function included, but not the `ud2` after a panic call: when that is not right, the compiler makes other code, and the file has to be written again. `sh tools/check.sh` compares them.

`bounds-check-already-hoisted`, `same-loop-new-shape` and `cpp-quiet-span` are there for false findings: the code differs and there is nothing to report about the loops.
