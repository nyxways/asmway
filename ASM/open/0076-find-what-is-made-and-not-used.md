---
title: Find what is made and not used
priority: 2
kind: tracking
area: read
---

## Why

A program can pay for values that nothing reads: fields that are only written, results that every caller drops, memory that is filled and freed. LLVM removes such work inside one function and not across functions or in the heap.

## Done when

asmway unused shows the fields, variables and results that nothing uses without running the program, and asmway waste the heap memory of a run that is written and not read.
