---
title: Keep line ranges, variables and types in columns
priority: 2
kind: perf
area: load
---

## Why

After ASM-65 about 38 % of show and find is still in ntdll.dll. Most of the allocations come from the line ranges, which have a list of frames each, and from the variables of functions, which have a name and a list of places each.

## Done when

Line ranges and variables are kept in columns with shared buffers, types too if the profile still shows them. Loops over bytes are written so that LLVM makes vectors of them, without intrinsics or a crate, and the machine code shows it. The tests pass, and show and find are measured once before and once after.
