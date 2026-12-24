---
title: asmway show: the values of a loop, and what is carried to the next turn
priority: 2
kind: feature
area: view
owner: Ore U
branch: feat/views
---

## Why

Why a loop is not vectorized is mostly in the values that go from one turn to the next. Needs data flow over registers and stack slots.

## Done when

For each loop of the cases the carried and the constant values are right, and a question about one address (where does this value come from) is answered.
