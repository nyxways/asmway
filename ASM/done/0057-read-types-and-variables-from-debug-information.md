---
title: Read types and variables from debug information
priority: 2
kind: feature
area: load
parent: #ASM-55
owner: Ore U
branch: feat/types
---

## Why

Without them a field is an offset and a parameter a register.

## Done when

types.txt and globals.txt are in export with the types that the written functions use, or all of them with --all; each function file starts with its parameters and locals; def says where a variable is declared.
