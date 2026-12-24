---
title: Join the optimization remarks of rustc and clang with findings
priority: 2
kind: feature
area: reasons
parent: #ASM-11
waits-on: #ASM-12
owner: Ore U
branch: feat/views
---

## Why

The remarks give the reason for early-exit, float-sum-lanes, call-inlined and spill, and none for unwrap-in-loop and division-by-constant.

## Done when

A reason is marked as reported by the compiler or as inferred, and the two cases without a remark say that none was given.
