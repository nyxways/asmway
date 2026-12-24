---
title: Tell that elements are converted or clamped one by one
priority: 4
kind: feature
area: diff
owner: Ore U
branch: feat/findings
---

## Why

float-to-byte-unchecked loses 32 clamps and scalar conversions a turn, and diff says only that shuffles went from 15 to 3.

## Done when

diff names the scalar conversions and clamps that left a vector loop, on that case.
