---
title: waste follows copies
priority: 2
kind: feature
area: run
parent: #ASM-76
---

## Why

A copy counts as a read, so what is copied and then dropped is not found.

## Done when

A byte counts as read when it or a copy of it is used for something else than a move.
