---
title: Find the PDB of a system file in a folder of symbols
priority: 3
kind: feature
area: load
owner: Ore U
branch: feature/symbol-folders
---

## Why

The inner functions of a system file such as ntdll.dll have no name without its PDB, and asmway only looks beside the file, where a user cannot put one for a file of the system.

## Done when

asmway finds the PDB that belongs to a file, by its id, in the folders of _NT_SYMBOL_PATH and in a folder that an option names. It gets nothing from the network unless the user turns that on.
