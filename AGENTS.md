# asmway

Compares the machine code of two builds and says what the source change did to it. Design: [`docs/design.md`](docs/design.md).

- Code, docs, comments, output and commit messages are English.
- No `unsafe`, no new `unwrap`/`expect`/`panic`. No BSL, SSPL or AGPL dependencies.
- A finding says what it rests on: read from the machine code, read from the compiler's remarks, or inferred.
- A case of [`cases/`](cases/README.md) states what the machine code shows, checked by reading the assembly, never what the source was meant to do.
- Text a user reads says only what they need for the next step.
- Comments state reasons.
- Commit messages follow Conventional Commits.
