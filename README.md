# asmway

Compares the machine code of two builds and says what the source change did to it. It also shows one build and watches a run.

It reads x86-64 and AArch64 PE, COFF objects and ELF, archives of objects (`.rlib`, `.lib`, `.a`), WebAssembly modules, the bytecode of the JVM (`.class` and `.jar`, so Java and Kotlin), and the CIL of .NET assemblies. As a prototype it reads shaders too: SPIR-V modules (`.spv`), and the text that `dxc -dumpbin` writes of DXIL. The `pdb` of a PE file is taken from beside it, or from the folders of `_NT_SYMBOL_PATH`.

A compiler that gives rustc or LLVM names that say nothing can write the real ones beside the build, `app.names` for `app.exe`: a line for each symbol, with a space before the name to show. Lines that start with `#` are left out. Functions are then shown and found by those names, also those of other modules in `profile`.

```text
# file 5b1c0e77d2a94f36
__way_fn_044b196fdb49d25c v::main
```

The line `# file` is optional: the 64-bit FNV-1a hash of all bytes of `app.exe`, in hexadecimal. With it, asmway leaves out names that are of another build. Files that share the names, such as `app` and `app.debug`, have a line each.

Design: [`docs/design.md`](docs/design.md). How to get faster code with it: [`docs/reading.md`](docs/reading.md).

## Install

Linux and macOS:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/NyxWays/asmway/releases/latest/download/asmway-installer.sh | sh
```

Windows (PowerShell):

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/NyxWays/asmway/releases/latest/download/asmway-installer.ps1 | iex"
```

Or take an archive for your system from the [releases](https://github.com/NyxWays/asmway/releases) and put `asmway` on your `PATH`.

With Rust:

```sh
cargo install --git https://github.com/NyxWays/asmway --locked asmway
```

`profile`, `cycles` and `cache` run a program and work on x86-64 Windows and Linux. A Java program is profiled with `asmway profile app.jar -- java -jar app.jar`, with JDK 8 or newer (`--allocations` needs 11), and a .NET program with `asmway profile App.dll -- dotnet App.dll`, with .NET 5 or newer; `--no-inline` there gives the methods that the JIT inlines a time of their own (.NET 9 or newer). `--allocations` shows what such a program allocates in place of its time. A WebAssembly module is profiled with `asmway profile app.wasm -- wasmtime run app.wasm`. A native, .NET or Java program that already runs is watched with `asmway profile <file> --pid <number>` and goes on afterwards (Java 9 or newer, with `jcmd` on PATH). The other commands work on every system.

## First steps

Build with debug information, or most functions have no name. Then:

```sh
asmway find app.exe parse         # names with parse in them
asmway show app.exe               # instructions of each function, the largest first
asmway show app.exe parse_header  # one function, as loops and branches
asmway diff old.exe new.exe       # what differs between two builds
```

`asmway help` lists the commands, and `asmway help show` has the options of one and an example.

## Commands

The examples use the builds of [`cases/`](cases/README.md). In a clone, on Windows with clang, `sh tools/build-cases.sh` makes them.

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

From a name to where it is defined and used, across functions and files. `refs` lists the calls, the inlined copies, the reads and the writes; `calls` shows callers and callees, `--up 3` or `--down 3` more steps of them, and `--to` a way from one function to another. With `--chart` they are a Mermaid flowchart:

```sh
asmway find app.exe "parse*"
asmway def app.exe parse_header
asmway refs app.exe token_count
asmway calls app.exe parse_header --up 3
asmway calls app.exe main --to memcpy
asmway refs target/release/deps/*.rlib parse_header
```

```text
app::token_count: 2 references
read         app::parse_header+0x33  src/parse.rs:12
write +0x18  app::read_token+0x19    src/token.rs:5
```

A name can be an address such as `0x140001320`, or have an offset: `token_count+0x18`. A call through a pointer has no known target, so `refs` says how many there are when one of them may be to the function.

With debug information, `refs` also takes a field of a type, whichever variable or pointer it is reached through:

```sh
asmway refs app.exe app::Store.items
```

```text
app::Store.items: 3 references
read     app::total+0x1c  store.items.len    src/store.rs:31
write    app::load+0xd6   self.items.buf     src/store.rs:12
address  app::clear+0x7b  app.store.items    src/main.rs:40
210 instructions may be more: the type of what they read or write is not known
```

What the program makes and then does not use: variables and fields that are only written, and functions whose result every caller drops. Build with debug information:

```sh
asmway unused app.exe
```

```text
variables that are only written: 1
app::LAST_ERROR     8 bytes  3 writes  src/main.rs:12
fields that are only written: 1
app::Store.touched    4 writes  src/store.rs:40
results that no caller uses: 1
app::checksum       212 bytes  2 calls   src/hash.rs:7
```

Whatever may be a read counts as one, so not everything is found. `--profile <file>` puts the functions with the most time first, `--all` adds what libraries have.

What you find out can stay with the build. Give a place a name, a note or both, and the other commands show it:

```sh
asmway name app.exe 0x140001320 hash_block --note "FNV over one block"
asmway name app.exe token_count+0x8 token_count.used
asmway name app.exe parse_header@50 rest_loop
asmway name app.exe "parse_header[rsp+0x28]" length
asmway name app.exe
```

The last one lists them, and `--remove` takes one away. They are in `app.notes` beside `app.exe`, a text file that you can edit; whatever empties the folder of the build deletes it too. After another build, the names of functions and variables stay, and those of addresses and offsets are left out. With a copy of the older build and its `.notes`, they can be carried to the new one:

```sh
asmway name app.exe --from old/app.exe
```

What is not found again for sure is listed with the reason.

The names that a file of Windows or a stripped ELF file was built without, for all commands. This is the only command that uses the network. For Windows it asks the servers of `_NT_SYMBOL_PATH`, or Microsoft's without them; for ELF those of `DEBUGINFOD_URLS`, or `debuginfod.elfutils.org`. It prints where it keeps the file. For a file of .NET it asks Microsoft too. What no server has of a file of Ubuntu, such as `libcoreclr.so` of the .NET of the distribution, it takes from the debug package of the distribution: it downloads that package from launchpad.net and unpacks the debug files into its own folder, without installing it or needing root. For the `libjvm.so` of a JDK whose server has none, the debug package of the distribution has it, such as `openjdk-8-dbg`, which has to be installed. `profile` names the files to ask about when it shows addresses:

```sh
asmway symbols C:/Windows/System32/ntdll.dll
```

An index and a file for each function, with its outline and assembly, and `calls.txt` with every call, into a folder that is new or empty:

```sh
asmway export target/cases/spill/after/kernel.dll target/export
```

With debug information, a function with no line in your own source is only counted. Each file, and `show --full`, then starts with the parameters and variables, and `types.txt` and `globals.txt` have the types and the variables of your code; `--all` adds those of libraries:

```text
parameter  store  app::Store*  rcx
variable   item   app::Item*   rdx @d..1d
```

```text
app::Item  16 bytes  struct
app::Item+0x0  id  u32
app::Item+0x4  flag  bool
app::Item+0x8  at  app::Point
```

Where debug information gives the type of a pointer, `show`, `why` and `export` name the field that an instruction uses, and `refs` the field of a variable:

```text
mov rax, [rcx+0x10=store.items.len]
mov edx, [rax+rdx=store.items.buf.ptr[].id]
```

What each pass of the compiler did to a function. Give the raw symbol name and a command that compiles the file again; `rustc`, `cargo rustc`, `clang`, `opt` and `llc` work. `--save <file>` keeps the output, `--old <file>` compares with a kept one:

```sh
asmway passes kernel --save target/before.passes -- clang -O3 -march=x86-64-v3 -ffreestanding -c -o target/kernel.o cases/c-store-to-local/before.c
asmway passes kernel --old target/before.passes -- clang -O3 -march=x86-64-v3 -ffreestanding -c -o target/kernel.o cases/c-store-to-local/after.c
```

For any other language that uses LLVM, let its compiler write LLVM IR before the optimizer, and give that to `clang`, or to `opt` and then `llc`. Take tools of the same LLVM version and the CPU of the real build, or the passes do other things:

```sh
asmway passes kernel -- clang -O3 -march=x86-64-v3 -c -o target/kernel.o kernel.ll
asmway passes kernel -- opt -O3 -mcpu=x86-64-v3 -o target/kernel.bc kernel.ll
asmway passes kernel -- llc -O3 -mcpu=x86-64-v3 -filetype=obj -o target/kernel.o target/kernel.bc
```

The next ones run a program, on x86-64 Windows or Linux. `app.exe` stands for yours; arguments go after `--`.

Where the time of a run goes, and who called the functions that took it:

```sh
asmway profile app.exe -- input.bin
```

```text
measured: 2,673 samples, 3,790 ms of processor time
   self    total
 95.9 %   95.9 %  p::hash
    46 % of it called from p::Segment::open
    19 % of it called from p::Segment::inlined
    16 % of it called from p::store
   95.9 %  loop at 0x140001e90: x8, 8 bytes a turn
With what they call:
 44.4 %  p::Segment::open
 12.9 %  p::by_map
```

`total` is the time of a function with all that it calls. Inlined functions are found with debug information. Below another module, such as `ntdll.dll`, are its functions that the program called, with the time of all that they call in it.

Where the time of one function comes from, up to the start of the program. A caller without a share brought all that the one above it did. It takes the name of a module or of a function in it too, and a file of `--save` in place of the program:

```sh
asmway profile app.exe --callers p::hash -- input.bin
```

```text
95.9 %  3,635 ms  p::hash
   46 %  p::Segment::open
         p::load
         p::main
   19 %  p::Segment::inlined
         p::main
   16 %  p::store
     12 %  p::save
      4 %  p::main
   19 %  others
```

Heap memory that one call of a function, with all that it calls, fills and nothing reads before it is freed or written again:

```sh
asmway waste app.exe parse_file -- input.bin
```

```text
heap: 1,204 blocks, 3,204,112 bytes written, 1,101,480 of them never read

  never read  of written
   1,048,576     100.0 %  load.rs:40 in app::load
                           1 of 1 block never read
      52,904      12.5 %  parse.rs:88 in app::parse_line
```

A share below 100 % means that only a part of what was made is used. A byte that is copied counts as read only when something works with the copy. It goes through the call one instruction at a time, which is slow, so take a small input or a function further down; `--call 3` takes the third call. With `--threads` it follows the other threads too. The heap of the system, mimalloc and jemalloc are known; for another one, name its functions:

```sh
asmway waste app.exe parse_file --alloc app::arena::take:2 --free app::arena::give
```

`:2` says that the size is the second argument.

Which functions got slower, between two builds or two inputs. Use 5 runs or more:

```sh
asmway profile old/app.exe --runs 10 --save old.json -- input.bin
asmway profile new/app.exe --runs 10 --save new.json -- input.bin
asmway profile old.json new.json
```

```text
measured: 266 -> 288 ms of processor time, +8.2 % (+7.2 to +8.7 %)
In the functions themselves:
+21.3 ms  91.8 -> 92.2 %  p::hash
With what they call:
+21.4 ms  42.3 -> 46.6 %  p::Segment::open
```

The files are JSON, with the times of each run in microseconds.

`show` and `diff` take such a file of the (old) build. `show` writes the share of the time beside loops and branches, and leaves out the cold ones with `--hot`. `diff` puts the findings in the loops with the most time first:

```sh
asmway show old/app.exe parse_header --profile old.json --hot
asmway diff old/app.exe new/app.exe --profile old.json
```

`--counters` adds estimated cache misses and branch mispredictions for each function and loop, where the account may profile the system and the machine counts them. A hit lands some instructions after the one that missed (skid). Cache misses include what the processor fetched ahead, so they can be more than the loads. When the processor stopped counting on the way, the report says how much of the run was counted.

Whether a change made it faster:

```sh
asmway cycles old/app.exe new/app.exe --runs 30 -- input.bin
```

```text
measured: 1,000 -> 900 cycles, 10.0 % fewer (10.0 to 10.0 %)
```

The two builds run in turn, and the change is the median of the ratios of the turns.

`--cores 4-7,12` keeps the program of `profile` or `cycles` on these logical processors, with the numbers that the system gives them. Without it the program stays on the fastest kind of core.

The path of one call of a function and its simulated cache misses:

```sh
asmway cache app.exe kernel -- input.bin
```

## Coding agents

A skill that tells an agent when and how to use asmway:

```sh
asmway skill install --user                 # for you, in all repositories
asmway skill install                        # in this repository; commit it to share it
asmway skill install --agent claude,codex   # also for agents that are not found
asmway skill list
asmway skill uninstall
```

| `--agent` | In the repository | With `--user` |
|---|---|---|
| `claude` | `.claude/skills` | `~/.claude/skills` (`CLAUDE_CONFIG_DIR` if set) |
| `codex`, `gemini`, `cursor`, `pi` | `.agents/skills` | `~/.agents/skills` |
| `copilot`, `omp` | either of the two | `~/.agents/skills` |
| `opencode` | either of the two | either of the two |

Run `install` again after an update. A file you changed is kept unless you give `--force`.

## Exit codes

| Code | Meaning |
|---:|---|
| 0 | done; `diff` found nothing; `profile` of two files found nothing slower |
| 1 | `diff` has findings; `profile` of two files found something slower |
| 2 | the command failed |
| 3 | `diff` found nothing, but most functions of a build have no name to compare by; `profile` of two files has too few runs |

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
