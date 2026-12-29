---
title: Unknown callers under .NET 8 after on-stack replacement; native names of the .NET runtime on Linux
priority: 3
kind: debt
area: run
owner: Ore U
branch: master
---

## Why

Checked on Linux with .NET 8. Code compiled ahead of time now has names, loops and lines. Left:

- Under .NET 8, the caller of a method is unknown when the method above it was compiled again while it ran (on-stack
  replacement), as a hot loop in Main: seen on Windows and Linux, not with .NET 10. The cause is inferred, not shown.
- Native names of libcoreclr.so and libclrjit.so show as addresses on Linux; whether debuginfod has their debug files
  was not looked at.

## Done when

A profile of a .NET 8 program with a hot loop in Main names the callers, and the runtime's own functions have names or
the report says how to get them.
