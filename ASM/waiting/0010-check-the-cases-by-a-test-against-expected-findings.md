---
title: Check the cases by a test against expected findings
priority: 1
kind: feature
area: cases
parent: #ASM-2
waits-on: #ASM-3
refs: cases/README.md
---

## Why

The table in cases/README.md is prose. A change of the compiler can also change what is true, so the test must say which of the two moved.

## Done when

Each case has its expected findings in a file, and one command builds the cases and compares.
