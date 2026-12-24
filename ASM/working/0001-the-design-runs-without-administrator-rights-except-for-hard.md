---
title: The design runs without administrator rights except for hardware counters
priority: 1
kind: docs
area: design
refs: docs/design.md
owner: Ore U
branch: feat/diff
---

## Why

Owner, 2026-12-24: no administrator rights wherever that is possible. The design still names samply and says asmway writes no profiler.

## Done when

docs/design.md says: the default commands need no administrator rights and open no elevation prompt; asmway starts the program it looks at; sampling, cycles and the trace are collected by asmway itself; ETW is used only by --counters, and without the right only that part is left out. AGENTS.md allows unsafe in one collector crate only.
