---
name: asmway
description: "Analyzes compiled code with the asmway command: the machine code of native builds (exe, dll, ELF, object, rlib, wasm), the bytecode of Java and Kotlin (class, jar) and of C# and other .NET languages (dll with IL), and GPU shaders (SPIR-V modules, DXIL disassembly). Compares two builds, follows who calls a function or reads a field, finds unused code, and shows where a native, Java, .NET or wasmtime program spends its time. Use when making a program faster, when checking what a source change did to the compiled code, when asking why a loop is slow or not vectorized, when looking for allocations, boxing, garbage or wasted memory, and when looking into a jar, a mod or a .NET assembly, and when checking what a change did to a shader."
---

# asmway

Build with optimization and debug information, or most functions have no name (Rust: `CARGO_PROFILE_RELEASE_DEBUG=2 cargo build --release`). Keep a copy of the old build before a change, with its `.pdb` beside it.

An object file or rlib keeps the names of its functions without debug information: when a program has none, read those, not the assembly text (`.s`). Where a build's names say nothing, a `.names` file beside it (`app.names` for `app.exe`) gives the real ones: copy and keep it with the build.

`asmway help <command>` has the options and an example.

## Shaders

A SPIR-V module (`.spv`) is read as it is; of DXIL give the text of `dxc -dumpbin a.dxil -Fc a.ll`. `find`, `show` and `diff` work: loops, reads of textures and buffers, and calls of functions that were not inlined. This is a prototype.

```sh
dxc -spirv -fspv-debug=vulkan-with-source -T ps_6_0 -E main -Fo a.spv a.hlsl   # lines, and which function was inlined
dxc -Zi -Qembed_debug -T ps_6_0 -E main -Fo a.dxil a.hlsl && dxc -dumpbin a.dxil -Fc a.ll
asmway diff old.spv new.spv       # what changed; with inlined functions, also a table by function
asmway show a.spv                        # instructions by the function they were inlined from
asmway show a.spv <function> --full
```

Without debug information there are names of functions only where the compiler kept them, and no lines. The driver compiles this further: say nothing of speed or registers from it, measure on the GPU. Do not compare counts of SPIR-V with those of DXIL.

## Java, Kotlin and C#

A jar, a class or a .NET assembly is read as it is, no debug information is needed for names; `javac -g` adds those of variables, and a portable `.pdb` beside a .NET assembly adds them and the lines. Give the `.dll` of a .NET program, not the `.exe` beside it, which only starts it. `find`, `show`, `diff`, `refs`, `calls`, `def`, `why`, `export` and `unused` work, and `profile` for Java and .NET.

```sh
asmway diff old.jar new.jar                  # calls, allocations (`new T`) and boxing that appeared in loops
asmway refs mod.jar Player.health            # who reads and writes a field
asmway unused mod.jar                        # fields that nothing reads; reflection is not seen
asmway profile app.jar --save p.json -- java -jar app.jar   # where the time goes; JDK 8 or newer
asmway show app.jar <method> --profile p.json --hot
asmway profile App.dll -- dotnet App.dll     # .NET 5 or newer
asmway profile app.wasm -- wasmtime run app.wasm   # the time of a module; wasm also has unused results
asmway profile app.jar --allocations -- java -jar app.jar   # what is allocated, by method, type and line; Java needs JDK 11
asmway calls mod.jar Level.tick --down 2
asmway diff old/Game.dll new/Game.dll        # .NET: build with -c Release both times
```

This is the code the compiler made, not what the JIT runs: say nothing of speed from it. For that, measure the running program.

## Make a program faster

```sh
asmway profile old/app.exe --save old.json -- <arguments>     # functions and loops that take the time
asmway profile app.exe --pid <number> --seconds 10            # one that already runs, which goes on afterwards
asmway profile old.json --callers <function>                  # who brought that time
asmway show old/app.exe <function> --profile old.json --hot   # the hot loops and branches
asmway why old/app.exe <function> @1f                         # where the values of an instruction come from
asmway diff old/app.exe new/app.exe --profile old.json        # what the change did, hot loops first
asmway cycles old/app.exe new/app.exe --runs 30 -- <arguments>  # whether it is faster
```

- Java: give `profile` the file that the command runs, and the whole `java` command after `--`. The program has to end by itself.
- A server or a game that already runs: `--pid` in place of a command, for native, .NET and Java (9 or newer, with `jcmd` of a JDK on PATH) programs, not wasmtime. Give the file of the build that the process runs. On Linux it may need `sudo`. Java says on the program's standard error that an agent was loaded.
- .NET: a method that the JIT inlined has its time in its caller; the report lists what was inlined where, and `profile --no-inline` (.NET 9 or newer) gives each its own, in a slower run that is not the program as it is. Build before profiling: `dotnet run` is refused.
- Names of `coreclr.dll`, `ucrtbase.dll` and other files of Microsoft, or of `libc.so.6` and other stripped libraries of Linux: `asmway symbols <that file>` once; `profile` writes these commands under a report that has addresses. It gets those of .NET (`libcoreclr.so`, `libclrjit.so`) too, of Ubuntu from its debug package, which is not installed. Addresses in `libjvm.so` that it finds nothing for: install the debug package of the JDK, such as `openjdk-8-dbg`.
- `profile` first: work on what takes the time. It counts the time of the program itself, not of processes it starts or waits for; when a command is slow and its profile is small, look there.
- `diff` says what is different, `cycles` whether it is faster. A finding with `(inferred)` can be wrong: check it with `show --full`. Say that something is faster only with a measurement.
- When other work runs on the machine, keep `profile` and `cycles` on the same processors with `--cores 4-7`.
- `profile --counters` adds cache misses and branch mispredictions where the account may read them.
- Which functions got slower: `profile --runs 10 --save` for each build, then `asmway profile old.json new.json`.

## Find and follow

```sh
asmway find app.exe "parse*"
asmway show app.exe                          # instructions of each function, the largest first
asmway show app.exe <function> --full        # with the instructions
asmway def app.exe <name>
asmway refs app.exe <function, variable or app::Type.field>   # fields need debug information
asmway refs target/release/deps/*.rlib <name>  # across many files
asmway calls app.exe <function> --up 3       # or --down 3, --to <function>
asmway export app.exe <new folder>           # the whole build as text files to search
asmway name app.exe <place> <name> --note <text>   # keep what you found out
```

## Waste

```sh
asmway unused app.exe                             # only written, or a result no caller uses; needs debug information
asmway waste app.exe <function> -- <arguments>    # heap memory filled and never read; slow, take a small input
asmway cache app.exe <function> -- <arguments>    # simulated cache misses of one call
```

## Why the compiler did it

```sh
# the compiler's words under each finding: what `rustc -C remark=all` or `clang -Rpass=.*` printed
asmway diff old/app.exe new/app.exe --old-remarks old.txt --new-remarks new.txt
asmway passes <raw symbol> --save before.passes -- <compile command>
asmway passes <raw symbol> --old before.passes -- <compile command>
```

The command is one of `rustc`, `cargo rustc`, `clang`, `opt` and `llc`.

## Rules

- `profile`, `cycles`, `cache` and `waste` run the program, with what it does to files and the network. They work on x86-64 Windows and Linux.
- `symbols` is the only command that uses the network.
- `--json` works on `find`, `def`, `refs`, `calls`, `unused` and `diff`.
- `diff` ends with 1 when it has findings, and `profile` of two files when something is slower; 2 is a failure, 3 means too little to compare.
- How to read what it shows and get faster code: https://github.com/NyxWays/asmway/blob/master/docs/reading.md
