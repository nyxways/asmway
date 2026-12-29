---
title: Native names of the .NET runtime on Linux show as addresses
priority: 3
kind: debt
area: run
owner: Ore U
branch: master
---

## Why

The callers under .NET are fixed (d3f4bda): a method compiled again while it ran (on-stack replacement) is left by its
frame and that of its first code, and code made after it was copied is copied again. .NET 8, 9 and 10 were all
affected; checked on Windows with each and on Linux with .NET 8.

Left: on Linux the functions of libcoreclr.so and libclrjit.so show as addresses. debuginfod.ubuntu.com has no debug
file of these builds (checked with Ubuntu's .NET 8.0.34). ddebs.ubuntu.com has dotnet-runtime-8.0-dbgsym of the same
version (40.8 MB); whether it gives asmway the names was not tried.

## Done when

The runtime's own functions have names on Linux, or the report says how to get them, after it was tried that the
package does give them.
