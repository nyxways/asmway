# How often is an answer right on code the tool has not seen?

The 35 pairs that `cases/` had cannot tell: the rules were written while looking at them. ASM-37, 2026-12-24.

## Method

- Three sets of 30 pairs, each pair a kernel before and after one change of its source. Subagents wrote them from a list of themes, without knowledge of the tool's rules. They are compiled as the cases are: x86-64 for all, WebAssembly and AArch64 for a part of them, as the table counts.
- Other subagents read the machine code of both sides and wrote down what changed, without seeing the tool's answer.
- Others then compared the answer with the reading and with the machine code. Each finding is right, wrong or doubtful (the documents do not say what the word covers); a change of a kind that the tool knows and did not tell is missed.
- Set 1 was answered by the tool as it was. The causes of its errors were repaired, the repaired tool was frozen, and set 2 was made and answered by that one. Set 3 the same way, after the repairs from set 2 and those of ASM-38.

Both the readers and the judges are language models, so a count can be off by some. The first readings used the compiler's assembly output, which can differ from the linked file; sets 2 and 3 used the disassembly of the built files. One pair of set 2 was left out because its code was too long to read.

## Result

| Set | Target | Comparisons | Right | Wrong | Doubtful | Missed | Comparisons with nothing wrong or missed |
|---|---|---|---|---|---|---|---|
| 1, before the repairs | x86-64 | 30 | 34 | 31 | 9 | 6 | 15 |
| | WebAssembly | 18 | 18 | 14 | 3 | 2 | 11 |
| | AArch64 | 12 | 9 | 4 | 1 | 1 | 8 |
| | all | 60 | 61 | 49 | 13 | 9 | 34 |
| 2, after them | x86-64 | 29 | 60 | 12 | 9 | 9 | 17 |
| | WebAssembly | 18 | 20 | 5 | 5 | 1 | 12 |
| | AArch64 | 11 | 9 | 0 | 1 | 1 | 10 |
| | all | 58 | 89 | 17 | 15 | 11 | 39 |
| 3, after more | x86-64 | 30 | 67 | 9 | 5 | 1 | 22 |
| | WebAssembly | 15 | 28 | 1 | 0 | 0 | 14 |
| | AArch64 | 15 | 18 | 1 | 2 | 1 | 13 |
| | all | 60 | 113 | 11 | 7 | 2 | 49 |

Of the findings that were judged right or wrong, 61 of 110 were right in set 1, 89 of 106 in set 2 and 113 of 124 in set 3. The sets are different code, so not all of the difference is due to the repairs. In set 3 the judges were also told what ASM-38 had decided: versions of one source loop are one loop, and the path of a `continue` is none. The old tool was not judged on set 2; its answers differ from the new ones in 26 of the 72 that set 2 gives, of which 58 were read and judged.

## What was wrong

Set 1: several fields of one element taken for unrolled copies; a second test at the end of a loop taken for an early exit; loops put together or paired wrongly; spill slots dropped when read in part or when they lie above a slot whose address is given away; copies between registers counted as vector width.

Set 2: mostly one cause, a loop of its own taken for the loop that does what is left over from another. The rest: the ordinary end written as two tests (an early exit that is none), reloads that are no spills because an argument came on the stack or an array lies below, and a jump table whose base is made before the loop.

The causes of set 2 were repaired before set 3 was made. Where the answers of set 2 changed, the new lines were judged again, and the wrong ones repaired. Five of its pairs are now in `cases/`, from `depth-scan-stats` on.

Set 3: pairing, where the work of a loop had moved into a call or a loop was taken for the rest of its neighbour; reloads from the stack that were no spills because a vector load read the same slot, or that kept the path of a `continue` a loop of its own. Doubtful were mostly copies of one test or one division on several ways through a turn, which counted each.

These are repaired too, but no unseen set has measured that. The new answers for set 3 were read again, three of their lines were wrong, and those were repaired as well. Three of its pairs are in `cases/`, from `histogram-lanes` on.

A loop that a compiler wrote twice, once for a special case, counted as two, and so did the path of a `continue` that became a loop of its own. ASM-38 repaired both: the first where the source lines of both builds are known, the second where the inner loop only goes on from what it left.

## What stays wrong, and why

- The path of a `continue` stays a loop where the outer loop changes what it starts from: the machine code is that of a real inner loop (`dijkstra-zip-edges`, and `region-flood` for WebAssembly).
- In a function with calls, a slot above one whose address was given away is taken for a variable that others can reach, so its reloads are loads from a fixed address and no spills. A struct whose fields are stored one by one looks the same (`slab-outlined-helpers`, `voxel-faces`).
- On AArch64, a counter that is known to be zero because an inner loop ended with `cbnz` is not taken for a constant: the test can be of the lower 32 bits only, and no pair was found where it matters.
