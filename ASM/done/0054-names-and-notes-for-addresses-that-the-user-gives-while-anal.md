---
title: Names and notes for addresses that the user gives while analyzing
priority: 3
kind: feature
area: read
owner: Ore U
branch: feat/notes
---

## Why

What a reader finds out about a function, a global, a stack slot or a loop without a name is lost after each command. app.names has functions only, and by symbol.

## Done when

A name or note given to an address is shown by show, why, diff and profile, is carried to a new build by the pairing of diff, and is left out with a word where that is not sure.
