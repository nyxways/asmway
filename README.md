# asmway

Compares the machine code of two builds and says what the source change did to it. It also shows one build and watches a run.

It reads x86-64 and AArch64 PE, COFF objects and ELF, and WebAssembly modules. The `pdb` of a PE file is taken from beside it. Design: [`docs/design.md`](docs/design.md). How to get faster code with it: [`docs/reading.md`](docs/reading.md).

## Build

```sh
cargo build --release
```

The program is `target/release/asmway`. The examples below use the builds of [`cases/`](cases/README.md):

```sh
sh tools/build-cases.sh
```

## Commands

What two builds differ in:

```sh
asmway diff target/cases/bounds-check-table/before/kernel.dll target/cases/bounds-check-table/after/kernel.dll
```

The findings for `kernel` there:

```text
- 1 bounds check in the main loop
+ unrolled by 8 in the main loop (inferred)
```

`-` is gone, `+` is new, `~` is another amount. `--function <text>` picks functions by name, `--all` shows more than 20 of them, `--json` is for programs. `--old-remarks` and `--new-remarks` take what `rustc -C remark=all` or `clang -Rpass=.*` printed, or the file of `-fsave-optimization-record`.

One function, as loops and branches (`--full` with the instructions, `--chart` as a Mermaid flowchart):

```sh
asmway show target/cases/spill/after/kernel.dll kernel --full
```

Where the values that an instruction reads come from. The offset is one that `show --full` writes:

```sh
asmway why target/cases/spill/after/kernel.dll kernel @0
```

An index and a file for each function, with its outline and assembly, into a folder that is new or empty. With debug information, a function with no line in your own source is only counted:

```sh
asmway export target/cases/spill/after/kernel.dll target/export
```

What each pass of the compiler did to a function. Give the raw symbol name and a command that compiles the file again; `rustc`, `cargo rustc` and `clang` work. `--save <file>` keeps the output, `--old <file>` compares with a kept one:

```sh
asmway passes kernel --save target/before.passes -- clang -O3 -march=x86-64-v3 -ffreestanding -c -o target/kernel.o cases/c-store-to-local/before.c
asmway passes kernel --old target/before.passes -- clang -O3 -march=x86-64-v3 -ffreestanding -c -o target/kernel.o cases/c-store-to-local/after.c
```

The next three run a program, on Windows; `cache` needs x86-64. `app.exe` stands for yours; arguments go after `--`.

Where the time of a run goes:

```sh
asmway profile app.exe -- input.bin
```

`--counters` adds estimated cache misses and branch mispredictions for each function and loop, where the account may profile the system and the machine counts them. A hit lands some instructions after the one that missed (skid).

Whether a change made it faster:

```sh
asmway cycles old/app.exe new/app.exe --runs 30 -- input.bin
```

```text
measured: 1,000 -> 900 cycles, 10.0 % fewer (10.0 to 10.0 %)
```

The path of one call of a function and its simulated cache misses:

```sh
asmway cache app.exe kernel -- input.bin
```

## Exit codes

| Code | Meaning |
|---:|---|
| 0 | done; `diff` found nothing |
| 1 | `diff` has findings |
| 2 | the command failed |
