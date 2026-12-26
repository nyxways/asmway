---
title: Search the references of a field
priority: 3
kind: feature
area: read
owner: Ore U
branch: feature/field-refs
---

## Why

refs finds a global or an offset in it, but not who reads Store.items through a pointer.

## Done when

refs app.exe app::Store.items lists the reads and writes of the field in all functions whose debug information gives the type.
