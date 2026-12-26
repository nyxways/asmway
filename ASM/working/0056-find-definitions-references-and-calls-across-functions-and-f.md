---
title: Find definitions, references and calls across functions and files
priority: 2
kind: feature
area: read
parent: #ASM-55
owner: Ore U
branch: feat/references
---

## Why

A reader asks who calls a function, who writes a global and how one function reaches another. The answers are in the machine code, the relocations and the debug information.

## Done when

asmway has def, refs, calls and find. They take several files, so that a call from one rlib into another is followed, and say how many calls go to a target that is not known. export writes calls.txt.
