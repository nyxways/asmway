---
title: profile shows who calls a function
priority: 2
kind: feature
area: core
---

## Why

A slow hash function was found, but its callers had to be guessed from the source.

## Done when

Each function in a profile names the functions that call it, with their share of its time, inlined callers included, and says when paths are cut.
