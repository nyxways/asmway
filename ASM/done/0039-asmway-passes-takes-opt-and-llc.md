---
title: asmway passes takes opt and llc
priority: 3
kind: feature
area: run
---

## Why

A language whose compiler asmway does not know can still give LLVM IR; with opt and llc its passes can be shown without its toolchain.

## Done when

passes works on a .ll file with opt, llc and clang, with a test of the flags, and the README says how.
