# asmway

Compares the machine code of two builds and says what the source change did to it. Design: [`docs/design.md`](docs/design.md).

- Code, docs, comments, output and commit messages are English.
- No `unsafe`, no new `unwrap`/`expect`/`panic`. No BSL, SSPL or AGPL dependencies.
- A finding says what it rests on: read from the machine code, read from the compiler's remarks, or inferred.
- A case of [`cases/`](cases/README.md) states what the machine code shows, checked by reading the assembly, never what the source was meant to do.
- Text a user reads says only what they need for the next step.
- Comments state reasons.
- Commit messages follow Conventional Commits.

## Issues

Tasks, bugs and put-off work are issues, kept with [`issueway`](https://github.com/NyxWays/issueway) on the `issues` branch as `ASM-N`.

- Before choosing work: `issueway ready`. Before adding an issue: `issueway search <words>`.
- Before working: create a branch, then `issueway start <N>`.
- Something found on the way: `issueway new` at once, not a note for later.
- A commit for an issue has the line `Refs: #ASM-N`; after the last one, `issueway move <N> done`.
