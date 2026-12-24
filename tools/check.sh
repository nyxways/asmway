#!/bin/sh
# Format, clippy and every test, the cases included.
set -eu
cd "$(dirname "$0")/.."
sh tools/build-cases.sh
cargo fmt --check
cargo clippy --workspace --all-targets
cargo test --workspace
