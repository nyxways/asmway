---
title: asmway diff: what changed between two builds, by function and loop
priority: 1
kind: tracking
area: diff
refs: docs/design.md, cases/README.md
---

## Why

zword's diff pairs the functions of all twelve cases but names no change, is not quiet when the loops are the same, and does not read AVX code (docs/experiments/zword-diff.md).

## Done when

asmway diff is right on every case of cases/, and reports nothing about the loops of bounds-check-already-hoisted and same-loop-new-shape.
