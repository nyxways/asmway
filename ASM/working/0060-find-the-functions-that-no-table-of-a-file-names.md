---
title: Find the functions that no table of a file names
priority: 3
kind: bug
area: load
owner: Ore U
branch: feature/hidden-functions
---

## Why

A leaf function without a public symbol has no unwind entry in a PE file, so its code is in no function: refs missed 36 of 25125 calls of asmway.exe. The addresses in Image::pointers and the targets of calls name such functions.

## Done when

def finds them by address and refs has their calls; the answers of the cases stay.
