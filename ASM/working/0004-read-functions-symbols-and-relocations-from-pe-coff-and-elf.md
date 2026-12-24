---
title: Read functions, symbols and relocations from PE, COFF and ELF, with names from a PDB
priority: 1
kind: feature
area: load
parent: #ASM-2
owner: Ore U
branch: feat/diff
---

## Why

Calls to panic functions are known by name, and a linked Windows DLL has those names only in its PDB.

## Done when

The functions of every case's kernel.dll have their range and name, and panic_bounds_check, slice_index_fail and unwrap_failed are named.
