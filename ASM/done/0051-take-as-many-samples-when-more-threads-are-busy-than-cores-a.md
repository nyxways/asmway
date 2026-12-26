---
title: Take as many samples when more threads are busy than cores are chosen
priority: 3
kind: bug
area: run
owner: Ore U
branch: fix/busy-samples
---

## Why

Four busy threads on one core give 198 samples in 3 s instead of about 3000, because a thread that waits for its turn has to run before it is stopped. The shares stay right: 74 and 26 percent, where 75 and 25 are true.

## Done when

Four busy threads on one core give about one sample for each millisecond.
