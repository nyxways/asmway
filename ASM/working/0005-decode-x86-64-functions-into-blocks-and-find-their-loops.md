---
title: Decode x86-64 functions into blocks and find their loops
priority: 1
kind: feature
area: analysis
parent: #ASM-2
owner: Ore U
branch: feat/diff
---

## Why

Every finding says in which loop it is.

## Done when

Blocks, dominators and nested loops of any function, with a loop of several entries reported as such; no panic on bytes that are not code.
