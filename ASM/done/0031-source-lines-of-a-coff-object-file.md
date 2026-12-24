---
title: Source lines of a COFF object file
priority: 3
kind: feature
area: reasons
owner: Ore U
branch: feat/views
---

## Why

An object of clang or rustc on Windows has its lines in .debug$S, and show and diff leave them out.

## Done when

asmway show target/x.obj names the lines, as it does for the linked file.
