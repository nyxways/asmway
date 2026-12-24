---
title: Take the loop that runs for most inputs as the main loop
priority: 3
kind: bug
area: diff
owner: Ore U
branch: feat/findings
---

## Why

c-loop-interchange on AArch64 has a vector loop before that runs only for one column. It is taken for the main loop, so there is no finding.

## Done when

diff says for that build that the main loop became a vector loop.
