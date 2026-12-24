---
title: Name thread-local variables that are at a fixed offset from the thread’s pointer
priority: 4
kind: feature
area: aarch64
owner: Ore U
branch: feat/held-out
---

## Why

In an AArch64 ELF program, or an object made without -fPIC, the address is the thread’s pointer and an offset in two adds, which show writes as #0 in objects. Accesses to different variables look alike.

## Done when

show names the variable at the adds, on an object that clang makes with -fno-pic.
