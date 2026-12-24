---
title: Turn paired loops into findings, and stay quiet when nothing changed
priority: 1
kind: feature
area: diff
parent: #ASM-2
waits-on: #ASM-5, #ASM-6, #ASM-7
refs: cases/README.md
---

## Why

The two quiet cases differ in their bytes but not in their loops.

## Done when

The Gone and New columns of cases/README.md come out as findings, each with its basis and its place in or outside a loop.
