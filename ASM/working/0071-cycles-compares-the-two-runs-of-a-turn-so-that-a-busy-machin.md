---
title: cycles compares the two runs of a turn, so that a busy machine hides less
priority: 3
kind: feature
area: run
owner: Ore U
branch: feature/paired-cycles
---

## Why

cycles runs the two builds in turn, but then compares the medians of all old and all new runs, resampled apart from each other. What slows both runs of a turn is not taken out. While other builds ran on the machine, a program compared with itself gave -10.6 to +20.4 % with 10 runs of each on one core, so changes of 2 to 5 % could not be seen.

## Done when

The change is computed from the ratio of the two runs of a turn, and which build runs first changes from turn to turn. A test with made-up runs that share a slow drift finds a change of 3 % that the present way does not. The same program compared with itself still gives no difference. If the ratio does not narrow the range on a busy machine, the issue says so with the numbers.
