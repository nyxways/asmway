---
title: waste knows other allocators
priority: 2
kind: feature
area: run
parent: #ASM-76
owner: Ore U
branch: feature/limits
---

## Why

Memory of mimalloc, jemalloc or an allocator of the program itself is not seen.

## Done when

The functions of mimalloc and jemalloc are known by name, and --alloc and --free name others.
