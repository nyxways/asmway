---
title: Show the callers of a profiled function as a tree, up to where the time comes from
priority: 2
kind: feature
area: run
owner: Ore U
branch: feat/callers
---

## Why

profile names one level of callers, so the time of a function that many call, such as memcpy, does not lead to its cause. The profiler of Unity has this as Inverted Hierarchy.

## Done when

profile shows for a function the callers of its callers with the share of each, as deep as they matter, for a run and for a saved file.
