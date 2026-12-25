---
title: Leave waiting threads alone while sampling
priority: 2
kind: feature
area: core
---

## Why

A program that keeps to one processor gave 15 samples instead of 1000, and a sleeping thread was shown as busy.

## Done when

A program on one processor gives as many samples as one on all.
