---
title: Loops that are still read wrongly on unseen code
priority: 3
kind: bug
area: core
owner: Ore U
branch: feat/loops-read-right
---

## Why

Left over from the two sets of unseen pairs (docs/experiments/unseen-pairs.md).

- An irreducible loop for the rest (entered in the middle) is not taken as one (set 1, x86-64).
- A second way back to the header of one loop is taken for an inner loop, also when it is the path of a `continue` (sets 1 and 2).
- A second version of a loop for a special case counts as a loop of its own.
- With a call in the function, every slot above an array on the stack that is indexed counts as shared, so its reloads are fixed loads and no spills.
- AArch64 has no value for a register that an inner loop leaves at 0.
- An unrolled search loop that is not unrolled any more is not told where its pair was new (palette match).

## Done when

Each point is repaired with a test, or the documents say why it stays.
