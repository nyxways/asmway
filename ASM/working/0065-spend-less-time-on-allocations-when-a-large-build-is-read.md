---
title: Spend less time on allocations when a large build is read
priority: 2
kind: perf
area: load
owner: Ore U
branch: perf/read
---

## Why

In a profile of show on a debug build with a PDB of 143 MB, 45 % of the time was in ntdll.dll, and at least 38 % of that came from names::display, which makes the readable name of every type.

## Done when

The time of show, find and export on that build is measured before and after each step: names written into one buffer and only those that are shown, names kept once in an arena with ids, and large results not freed at the end. A step that does not pay is left out. The output is the same.
