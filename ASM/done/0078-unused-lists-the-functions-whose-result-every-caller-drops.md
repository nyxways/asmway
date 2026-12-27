---
title: unused lists the functions whose result every caller drops
priority: 2
kind: feature
area: read
parent: #ASM-76
---

## Why

LLVM drops an unused result inside one unit of compilation only.

## Done when

asmway unused lists the functions that make a result which no direct caller reads. A function that is called through a pointer is left out. With --profile those with the most time come first.
