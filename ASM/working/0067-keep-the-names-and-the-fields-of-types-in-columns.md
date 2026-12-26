---
title: Keep the names and the fields of types in columns
priority: 4
kind: perf
area: load
owner: Ore U
branch: perf/type-columns
---

## Why

What is left of ASM-66. Each type has a name and a list of fields of its own, each field a name. In a profile of show on asmway's debug build, making them is about 8 % and dropping them about 3 % of the 33 % in ntdll.dll, so about 4 % of the whole.

## Done when

Types and fields share buffers, and show is measured once before and once after. Dropped if it does not pay.
