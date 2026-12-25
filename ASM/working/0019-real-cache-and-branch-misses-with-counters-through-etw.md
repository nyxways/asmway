---
title: Real cache and branch misses with --counters, through ETW
priority: 4
kind: feature
area: run
parent: #ASM-14
owner: Ore U
branch: fix/first-core
---

## Why

The one part that needs a system profiling right on Windows.

## State

Built. Without the right, `profile --counters` gives the normal profile and one line that says the misses are left out. Counting with the right has never been run: it needs an elevated terminal, or an account with the right.

To check there: `asmway profile --counters <program>` shows misses for each loop, no ETW session is left behind (`logman query -ets`), and the sampling intervals are what they were, also after Ctrl+C. Known limits: killing asmway leaves the session and the intervals; a very short program may end before counting starts.

## Done when

With the right, misses for each loop; without it, that part is left out with one line that says so, and nothing asks for elevation.
