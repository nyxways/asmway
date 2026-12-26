# Contributing

## Checks

`sh tools/check.sh` builds the cases, then runs the format check, clippy (warnings are errors) and the tests. It needs Windows, the toolchain named in `rust-toolchain.toml`, and clang 22.1.4 with `lld`: the answers in [`cases/`](cases/README.md) are for the machine code of exactly these compilers.

On Linux and macOS, run what does not need the cases:

```sh
cargo clippy --workspace --all-targets
cargo test --workspace --lib --bins
```

## A wrong or missing finding

Give both sources, or both builds, with the command that made them. The best report is a folder like those in [`cases/`](cases/README.md): `before`, `after`, and what the assembly shows.

## Commit messages

[Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/):

```text
<type>(<scope>): <description>
```

Types: `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `build`, `ci`, `chore`. The scope is optional, such as `diff` or `profile`.

## Changelog

A change a user notices adds a line to `CHANGELOG.md` under `[Unreleased]` in the same commit, in [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) style. Internal changes are not listed.

## License

Contributions are dual licensed under MIT OR Apache-2.0, as the project is, without further terms.
