#!/bin/sh
# Builds both sides of every case into target/cases/<case>/<side>/: kernel.dll, kernel.pdb, kernel.s, remarks.txt.
set -eu
cd "$(dirname "$0")/.."
for dir in cases/*/; do
    name=$(basename "$dir")
    for side in before after; do
        out=target/cases/$name/$side
        if [ "$out/kernel.dll" -nt "$dir$side.rs" ] && [ "$out/kernel.dll" -nt rust-toolchain.toml ] &&
            [ "$out/kernel.dll" -nt tools/build-cases.sh ]; then
            continue
        fi
        mkdir -p "$out"
        rustc --edition 2024 --crate-name kernel --crate-type cdylib \
            -C opt-level=3 -C codegen-units=1 -C target-cpu=x86-64-v3 -C debuginfo=2 -C remark=all \
            -A improper_ctypes_definitions \
            --emit "link=$out/kernel.dll,asm=$out/kernel.s" "$dir$side.rs" 2> "$out/remarks.txt" ||
            { cat "$out/remarks.txt" >&2; exit 1; }
    done
done
