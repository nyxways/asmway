---
title: unused lists the variables and fields that are only written
priority: 2
kind: feature
area: read
parent: #ASM-76
owner: Ore U
branch: feature/unused
---

## Why

A counter or a field that nothing reads costs its writes and the work that makes the values. refs says it for one name only.

## Done when

asmway unused app.exe lists the variables, and with debug information the fields, that the program writes and never reads, and says how many instructions may be more.
