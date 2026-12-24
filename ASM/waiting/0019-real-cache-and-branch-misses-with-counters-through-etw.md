---
title: Real cache and branch misses with --counters, through ETW
priority: 4
kind: feature
area: run
parent: #ASM-14
waits-on: #ASM-15
---

## Why

The one part that needs a system profiling right on Windows.

## Done when

With the right, misses for each loop; without it, that part is left out with one line that says so, and nothing asks for elevation.
