---
title: Show fields and nested paths in the code of a function
priority: 2
kind: feature
area: read
parent: #ASM-55
waits-on: #ASM-57, #ASM-54
---

## Why

An access such as [rcx+0x18] is read faster as header.length.

## Done when

show, why and refs name a field where the type of the base register is known from debug information or from app.names, follow it through copies, and stop where it is not sure.
