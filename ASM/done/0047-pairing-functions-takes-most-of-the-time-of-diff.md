---
title: Pairing functions takes most of the time of diff
priority: 2
kind: feature
area: core
owner: Ore U
branch: perf/pair-functions
---

## Why

The profile of diff on two builds of way (5.7 s) has 41 % of the time in Debug formatting below pair::functions.

## Done when

diff of those two builds takes half the time, with the same findings.
