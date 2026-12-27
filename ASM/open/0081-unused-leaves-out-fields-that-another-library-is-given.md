---
title: unused leaves out fields that another library is given
priority: 2
kind: bug
area: index
parent: #ASM-76
---

## Why

A struct that is handed to the system is read there, and its fields are listed as only written.

## Done when

A type whose address is given to a function outside of the file is not listed.
