# Changelog

All notable changes to this project are written here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.9.0] - 2026-12-30

### Added

- `show <file>` without a function lists the instructions, share and loops of each function, the largest first; of a shader by the function that the code was inlined from.

### Fixed

- `profile` of a shader says that it cannot be run, instead of asking for a `dotnet` command.

## [0.8.0] - 2026-12-30

### Added

- `profile <program> --pid <number>` watches a native, .NET or Java program that already runs, for `--seconds` or until Ctrl+C, and lets it go on (x86-64 Windows and Linux).
- A prototype reads the text that `dxc -dumpbin` writes of a DXIL shader (`dxc -Zi` for names and lines): `show` and `diff` see its loops and its reads of textures and buffers. `diff` of two shaders also says by inlined function what changed.
- A prototype reads SPIR-V modules (`.spv`) the same way; a module of `dxc -spirv -fspv-debug=vulkan-with-source` says which function the code was inlined from.
- The agent skill says how to use asmway on shaders; `asmway skill install` updates an installed one.

## [0.7.0] - 2026-12-29

### Added

- JVM bytecode is read, from `.class` and `.jar` files: `find`, `show`, `diff`, `refs`, `calls`, `def`, `why`, `export` and `unused`.
- `profile` shows the time of a Java program by method and loop, with what the JIT inlined, through an agent that asmway loads into the JVM: `asmway profile app.jar -- java -jar app.jar`.
- `profile` shows the time of a .NET program by method and loop, with the time of the native code that each method called and what the JIT inlined: `asmway profile App.dll -- dotnet App.dll`.
- `profile --allocations` shows what a Java or .NET program allocates, by method, type and line.
- `profile` shows the time of a WebAssembly module that wasmtime runs, and `unused` its results that no caller uses.
- .NET assemblies are read the same way, with the portable PDB beside them or in them.
- `profile` shows the loops and lines of .NET code that was compiled ahead of time (ReadyToRun) too, and follows calls through it on Linux.
- `profile --no-inline` has the .NET runtime inline nothing, so that each method has its own time.
- The debug files of stripped ELF files, such as `libc.so.6`, are used where the system has them, and `symbols` gets them from debuginfod.
- `symbols` also gets the debug files of .NET from Microsoft, and on Ubuntu those that only a debug package has, as of `libcoreclr.so` of the .NET of the distribution, without installing the package.
- `profile` writes the `symbols` commands for the files whose functions it could show by address only.

### Fixed

- `profile` of a .NET program follows calls through methods that the runtime compiled again while they ran (on-stack replacement), as a hot loop in `Main`, and through code that was made after it was copied; before, the callers were often unknown.
- On Linux, `profile` no longer loses a thread that got a signal while it was being stopped, after which it was never sampled again.

## [0.6.1] - 2026-12-28

### Changed

- The skill for coding agents says to read the object files or rlibs when a program has no function names, and also covers `.names` files, `--cores`, compiler remarks in `diff`, and `refs` over many files.

## [0.6.0] - 2026-12-27

### Added

- `skill install`, which adds a skill for coding agents to the repository, or with `--user` to your home folder, for Claude Code, Codex, Gemini CLI, Cursor, GitHub Copilot, OpenCode, pi and omp.

## [0.5.0] - 2026-12-27

### Added

- A `.names` file can say which build it is of, with a line `# file <hash>`. One of another build is left out.
- The `.names` files of other modules are used in `profile`.

### Fixed

- `waste` counts the bytes that AVX-512 instructions with a mask copy.

## [0.4.0] - 2026-12-27

### Added

- `unused`, which lists the variables and fields that are only written, and the functions whose result no caller uses.
- `waste`, which follows one call and lists the heap memory that it filled and nothing read or that was only copied, by the line that asked for it. `--threads` follows every thread, and `--alloc` and `--free` name the functions of an allocator that asmway does not know.

### Changed

- A function of an ELF file with several symbols has the shortest name, such as `malloc`.

## [0.3.0] - 2026-12-27

### Added

- `profile` names the functions of other modules that take the time, such as `RtlAllocateHeap` in `ntdll.dll`, and `--callers` takes their names.
- `symbols`, which gets the PDB of a file of Windows from Microsoft or from the servers of `_NT_SYMBOL_PATH`.
- The PDB of a file is also found in the folders of `_NT_SYMBOL_PATH`.

### Changed

- An exported function of an ELF file with several names has the one that programs call, such as `free` and not `__libc_free`.

## [0.2.0] - 2026-12-27

### Added

- `--profile <file>` for `show` and `diff`, which puts the share of the time of a saved profile beside loops, branches and findings. `diff` then has the findings with the most time first.
- `show --hot`, which leaves out the loops and branches that take less than 5 % of the time of the function.
- `find`, `def`, `refs` and `calls`, which go from a name or an address to where it is defined, called, read and written, over several files at once, as text or JSON, and as a flowchart for `calls`.
- `calls.txt` in the folder of `export`.
- `name`, which gives functions, data, loops, instructions and stack slots a name and a note that the other commands show. `--from` carries them to a new build.
- Types and variables from debug information: `types.txt` and `globals.txt` in the folder of `export`, the parameters and variables of a function in its file and in `show --full`, and the type of a variable in `def`.
- The field that an instruction uses, such as `store.items.len`, in `show`, `why` and `export`, and that of a variable in `refs`, where debug information gives the type.
- `refs` of a field, such as `app::Store.items`.
- `show`, `why` and `cache` take the address of a function that has no name.
- `profile --callers <function>`, which follows the time of a function up through its callers, for a run or a saved file.
- `show` and `profile` name the line and the function that a loop is from when it was inlined.
- `asmway help <command>`, `--help` after a command, and `--version`.

### Changed

- A file of `profile --save` has the samples by address too. `--profile` does not take a file of an earlier version.
- `asmway` alone shows what to start with, and an error says what to write instead, such as a name or a command that is close to a mistyped one.
- `show` and `why` name the variables that only the debug information names.
- Functions that no table of a PE file has are found by the calls and the pointers to them.
- Functions of a stripped ELF file come from `.eh_frame`, with the sizes it gives, and those it lacks are found by the calls to them.
- Many more fields are named in builds without optimization.
- `show`, `find` and `export` of a program with a large PDB take much less time.
- `cycles` compares the two runs of each turn, and the build that runs first alternates, so a busy machine hides less of a change.
- C++ names of the Itanium form, such as `_ZN3foo3barEv`, are shown demangled, and found by the shown name.

### Fixed

- `profile` on Windows no longer waits for each thread that is ready but not running before it stops the next one.

## [0.1.0] - 2026-12-26

### Added

- `diff`, which says what appeared in and went away from the functions and loops of two builds: checks, calls, divisions, spills, vector width, unrolling and more, as text or JSON.
- `show`, `why` and `export`, which show a function as loops and branches, where its values come from, and a whole build as a folder of files.
- `passes`, which shows what each LLVM pass did to a function, for `rustc`, `cargo rustc`, `clang`, `opt` and `llc`.
- `profile`, which puts the time of a run on functions, loops and their callers without administrator rights, and compares saved profiles; `--counters` adds cache misses and branch mispredictions. On x86-64 Windows and Linux.
- `cycles`, which compares the cycles of two builds. On x86-64 Windows and Linux.
- `cache`, which follows one call of a function and simulates its cache misses. On x86-64 Windows and Linux.
- x86-64 and AArch64 PE, COFF and ELF files, archives of objects, and WebAssembly modules.
