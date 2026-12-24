---
title: The workspace and the data types between the stages of diff
priority: 1
kind: design
area: core
parent: #ASM-2
owner: Ore U
branch: feat/diff
---

## Why

The stages are written at the same time by different agents, so the types they exchange come first.

## Done when

A workspace with a pure core and a thin command; types for an image, a function, a block, a loop, instruction facts, a pair and a finding with its basis; each stage has a signature and a module of its own.
