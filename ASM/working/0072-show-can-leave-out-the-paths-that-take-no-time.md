---
title: show can leave out the paths that take no time
priority: 3
kind: feature
area: read
owner: Ore U
branch: feature/hot
---

## Why

show of a large function is hundreds of lines, most of them on paths that rarely run: 279 lines for asmway_core::x86::decode::decode with its 908 instructions. A reader who looks for the cause of the time has to find the path by hand.

## Done when

With a saved profile, an option of show writes only the loops and branches that hold most of the time, and one line with the size and share of each part left out. Without a profile the option says what it needs.
