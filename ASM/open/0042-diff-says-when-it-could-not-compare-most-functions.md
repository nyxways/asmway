---
title: diff says when it could not compare most functions
priority: 2
kind: feature
area: core
---

## Why

Two builds without names read as No findings, with exit code 0 (WAY-2766).

## Done when

The number of compared functions is shown, No findings is not said when most have no name, and the exit code tells it.
