---
title: waste shows the heap memory of a call that is written and not read
priority: 2
kind: feature
area: run
parent: #ASM-76
owner: Ore U
branch: feature/waste
---

## Why

A buffer that is filled and freed, zeroed before it is filled, or read in a small part costs time that no view of the code shows.

## Done when

asmway waste app.exe function follows one call with all that it calls and says for each place that allocates how many bytes were written and how many of them nothing read, with what was overwritten first apart. On x86-64 Windows and Linux.
