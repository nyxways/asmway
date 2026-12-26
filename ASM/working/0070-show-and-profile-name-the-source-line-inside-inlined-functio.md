---
title: show and profile name the source line inside inlined functions
priority: 2
kind: feature
area: read
owner: Ore U
branch: feature/inlined-lines
---

## Why

show writes the outermost frame that is not in a library (source in show.rs). When a generic function of the user runs everything, such as a dispatcher by CPU features with the kernel inlined into it, all loops get the same line, that of the dispatcher. profile writes only the address of a loop. diff does name the inner line and function for the same code.

## Done when

For a loop whose code is inlined, show names the innermost line of the user too, with its function, as diff does. profile writes that line beside the address of a loop. A case has a dispatcher with two loops inlined into it, and their lines differ in the output.
