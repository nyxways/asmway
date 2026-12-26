---
title: show and diff mark where the time goes, from a saved profile
priority: 2
kind: feature
area: run
owner: Ore U
branch: feature/profile-in-show
---

## Why

show and diff name what looks slow in a loop, but not whether the time is there. In a loop of about 1,800 instructions with a fifth of the time of a program, diff said that the spill loads and stores went from 129 to 61 after rare branches were moved to a function of their own. The program ran as fast as before. profile already has the samples by address, but prints only the share of a loop.

## Done when

show and diff take a file of profile --save. show writes the share of the time beside loops and branches, and with --full beside instructions. diff writes the share of the old build beside a finding and puts the findings with the most time first. Both say so when the profile is of another build, or when there are too few samples to tell. If the saved file does not keep enough to do this, it is extended.
