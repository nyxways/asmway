---
title: profile names the functions of other modules
priority: 2
kind: feature
area: run
owner: Ore U
branch: feature/functions-of-modules
---

## Why

profile gives the time in another module as one line, such as 40 % ntdll.dll, so it does not say whether that is the heap, a file or a lock. The path of calls of each sample already has the place in the module.

## Done when

profile shows below a module the functions that the program entered it by, with their share of the time. --callers takes the name of a function of a module. The exports are enough for this, without a PDB.
