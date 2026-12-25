---
title: Show the names that a compiler wrote beside a build
priority: 2
kind: feature
area: core
---

## Why

way gives rustc hashes as names; the real ones are in app.names beside app.exe (WAY-2766).

## Done when

Every command that reads a build shows and finds functions by those names, in calls and generic arguments too.
