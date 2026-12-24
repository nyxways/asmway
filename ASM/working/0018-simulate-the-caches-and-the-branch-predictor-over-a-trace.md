---
title: Simulate the caches and the branch predictor over a trace
priority: 3
kind: feature
area: run
parent: #ASM-14
waits-on: #ASM-17
owner: Ore U
branch: feat/views
---

## Why

Real miss counts need administrator rights, and a simulation also gives the cause: stride, working set, lines used in part.

## Done when

Hits and misses for each load at L1, L2 and L3 of a given CPU, marked as simulated, checked on access patterns whose misses can be counted by hand.
