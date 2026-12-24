---
title: Tell overlap tests before a loop
priority: 4
kind: feature
area: diff
owner: Ore U
branch: feat/findings
---

## Why

c-restrict removes the tests for overlapping memory and the scalar loop behind them, and diff has no finding.

## Done when

diff on c-restrict says that the overlap tests are gone, and no other case gets a new finding.
