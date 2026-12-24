---
title: Relocations of thread-local variables in AArch64 ELF objects
priority: 4
kind: feature
area: aarch64
owner: Ore U
branch: feat/findings
---

## Why

The loader leaves these instructions as they are, so the address of a thread-local variable is not named.

## Done when

show on such an object names the variable.
