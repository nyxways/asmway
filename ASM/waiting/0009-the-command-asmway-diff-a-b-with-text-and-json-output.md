---
title: The command asmway diff A B, with text and JSON output
priority: 2
kind: feature
area: cli
parent: #ASM-2
waits-on: #ASM-4, #ASM-8
---

## Why

People read the text; an agent that edits, builds and compares reads the JSON.

## Done when

Both outputs give the same findings, and the exit code tells a difference from a failure.
