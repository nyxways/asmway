---
title: The same function has two names: closure$0 of the PDB and {closure#0} of the symbol
priority: 1
kind: bug
area: diff
owner: Ore U
branch: feat/views
---

## Why

The names of functions without a public symbol come from the procedures of the PDB, in another spelling than the demangled symbol. Between opt-level 2 and 3 of asmway itself, asmway::compare::{closure#0}::{closure#0} and asmway::compare::closure$0::closure$0 are reported as one call gone and one new.

## Done when

Both spellings give one names::key, and the diff of asmway at opt-level 2 and 3 has no such pair of findings.
