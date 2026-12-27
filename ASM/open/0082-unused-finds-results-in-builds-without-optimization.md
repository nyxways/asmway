---
title: unused finds results in builds without optimization
priority: 2
kind: feature
area: index
parent: #ASM-76
---

## Why

There a result goes through a stack slot, where it is not told from an argument.

## Done when

The value in the slot is followed to what made it.
