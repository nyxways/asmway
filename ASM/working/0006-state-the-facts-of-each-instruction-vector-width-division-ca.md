---
title: State the facts of each instruction: vector width, division, call, panic exit, stack and memory access
priority: 1
kind: feature
area: analysis
parent: #ASM-2
owner: Ore U
branch: feat/diff
---

## Why

Findings are differences of these facts. A stack access is a spill only if it is not a local array, as in float-sum-lanes.

## Done when

The facts of the loops of all cases agree with their assembly, AVX and AVX2 included.
