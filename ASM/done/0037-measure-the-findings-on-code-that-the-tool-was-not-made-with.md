---
title: Measure the findings on code that the tool was not made with
priority: 2
kind: feature
area: diff
owner: Ore U
branch: feat/held-out
---

## Why

The 35 cases were used while the tool was changed, so they do not tell how often it is right on other code.

## Done when

New pairs, written and read without knowledge of the tool, are compared with its findings, and docs/experiments has the count of right, missing and wrong findings.
