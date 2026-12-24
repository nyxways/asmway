---
title: Say which LLVM pass made a finding
priority: 2
kind: feature
area: reasons
owner: Ore U
branch: feat/views
---

## Why

rustc 1.98.1 prints each pass that changed the code with -C llvm-args="-print-changed=quiet -filter-print-funcs=kernel": tried on float-sum-lanes, IR passes and machine passes both come out. The binary alone does not hold this, so the source has to be built again. clang takes the same options after -mllvm.

## Done when

For a case built from source, each finding names the first pass after which it is there, and for two builds the first pass where they part. Works for rustc and clang.
