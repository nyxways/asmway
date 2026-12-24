# Cases

Each folder is one source change, `before.rs` to `after.rs`, whose exported function is `kernel`. `sh tools/build-cases.sh` builds them into `target/cases/`.

The table is what the machine code shows with rustc 1.98.1 (LLVM 22.1.8), `-C opt-level=3 -C target-cpu=x86-64-v3`, on x86_64-pc-windows-msvc. It was read from the assembly. Another compiler version may give another answer, so a change of `rust-toolchain.toml` means reading them again.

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

`expected.txt` has the findings that `asmway diff` must give for `kernel`, written from the assembly before the tool gave its first answer. Its first line is the number of instructions on each side that can be reached, the padding inside the function included, but not the `ud2` after a panic call: when that is not right, the compiler makes other code, and the file has to be written again. `sh tools/check.sh` compares them.

`bounds-check-already-hoisted` and `same-loop-new-shape` are there for false findings: the code differs and there is nothing to report about the loops.
