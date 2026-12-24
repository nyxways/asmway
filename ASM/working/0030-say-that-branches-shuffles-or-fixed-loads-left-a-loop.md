---
title: Say that branches, shuffles or fixed loads left a loop
priority: 2
kind: feature
area: diff
owner: Ore U
branch: feat/views
---

## Why

The cases c-branch-to-select, cpp-struct-of-arrays and c-load-out-of-loop show better machine code, and diff says nothing about what went away.

## Done when

diff has a finding for each of the three, and the cases expect them.
