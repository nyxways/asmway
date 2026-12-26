---
title: Carry the names and notes of the user to a new build
priority: 2
kind: feature
area: read
parent: #ASM-55
owner: Ore U
branch: feature/carry
---

## Why

Addresses differ in each build, so what a reader found out would be lost with the next one.

## Done when

The pairing of diff carries names of functions and loops; those of stack slots and instructions only where the code of the function is the same. What was not carried is counted and stays in the old file.
