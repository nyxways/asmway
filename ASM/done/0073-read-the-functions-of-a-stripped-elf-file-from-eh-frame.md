---
title: Read the functions of a stripped ELF file from .eh_frame
priority: 3
kind: feature
area: load
owner: Ore U
branch: feature/eh-frame
---

## Why

Without symbols only the entry of an ELF file is known, so the whole code is one function. .eh_frame lists the start and the size of almost every function, and run/frames.rs reads it for the callers of a profile already.

## Done when

find lists the functions of a stripped ELF file of x86-64 and AArch64 with the sizes that .eh_frame gives, and the functions that it lacks are found by the calls to them.
