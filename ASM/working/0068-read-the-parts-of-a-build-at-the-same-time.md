---
title: Read the parts of a build at the same time
priority: 2
kind: perf
area: load
owner: Ore U
branch: perf/parallel
---

## Why

The functions, the variables, the lines and the types of a PDB are read one after another, and each walks the streams of all modules. In a profile of show on asmway's debug build after ASM-66, reading the files is 60 % of the processor time.

## Done when

What does not need the result of another part is read beside it, the output does not depend on which one ends first, and the time that show, find and export take is measured once before and once after.
