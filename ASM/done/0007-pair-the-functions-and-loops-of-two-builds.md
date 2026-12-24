---
title: Pair the functions and loops of two builds
priority: 1
kind: feature
area: diff
parent: #ASM-2
owner: Ore U
branch: feat/diff
---

## Why

Unrolling, vectorizing and remainder loops turn one loop into several, and inlining removes functions; a wrong pair makes every finding after it wrong.

## Done when

In every case the loops that come from one source loop are in one group, and a pair says how sure it is.
