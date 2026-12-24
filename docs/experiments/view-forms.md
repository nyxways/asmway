# Which form of a function agents understand

2026-12-24, ASM-26. Three forms of the same six functions (from `cases/`, x86-64): the outline and the flowchart of
`asmway show`, and the assembly of the compiler without its directives. Nine agents (Claude Sonnet), three for each form.
Each read one file and answered 18 questions; the right answers were read from the assembly before the agents ran.

| Form | Characters | Right of 18 | Wrong | "Not told" |
|---|---:|---|---:|---|
| Flowchart | 2272 | 6, 6, 6 | 0 | 12, 12, 12 |
| Outline | 2865 | 13, 12, 12 | 0 | 5, 6, 6 |
| Assembly | 7346 | 18, 18, 18 | 0 | 0 |

An answer with half of what was asked counts as "not told".

- No form misled an agent. They differ in what they tell.
- The flowchart told nothing that the outline does not tell.
- The outline did not tell: when a check fails (3 questions asked for a condition of a check or a call, 2 of them were of
  checks), what is returned (2), how wide a store to a fixed address is (1), and that "15 spills" are 15 instructions (2 of
  3 agents would not say so).
- The functions are small, up to 144 instructions. The experiment does not say how agents do with assembly of thousands of
  lines.

## What followed

- The outline now says the condition of a check, the constant that a carried value starts from, the size of what is loaded and stored, and "15 spill loads and stores".
- `asmway export` writes the outline and the assembly, and no flowchart. `asmway show --chart` stays, for documents.

## The outline after that

The same questions on the same day to three other agents (Claude Sonnet), with the changed outline of the same functions:

| Form | Characters | Right of 18 | Wrong | "Not told" |
|---|---:|---|---:|---|
| Outline, changed | 3238 | 16, 16, 16 | 0 | 2, 2, 2 |

- The two that are left ask what the function returns when the loop is skipped. "rax from 0" is the value at the start of the loop, and all three agents rightly did not take it for the returned value.
- The outline was changed for these questions, so the second table shows that the gaps are closed and not how the outline does with other questions.
