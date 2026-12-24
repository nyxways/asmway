#!/bin/sh
# Builds both sides of every case into target/cases/<case>/<side>/: kernel.dll, kernel.pdb, kernel.s, remarks.txt.
# With two arguments, the cases of another folder into another one.
set -eu
cd "$(dirname "$0")/.."
for dir in "${1:-cases}"/*/; do
    name=$(basename "$dir")
    for source in "$dir"before.* "$dir"after.*; do
        [ -e "$source" ] || continue
        side=$(basename "${source%.*}")
        out=${2:-target/cases}/$name/$side
        if [ "$out/kernel.dll" -nt "$source" ] && [ "$out/kernel.dll" -nt rust-toolchain.toml ] &&
            [ "$out/kernel.dll" -nt tools/build-cases.sh ]; then
            continue
        fi
        mkdir -p "$out"
        case $source in
        *.rs)
            rustc --edition 2024 --crate-name kernel --crate-type cdylib \
                -C opt-level=3 -C codegen-units=1 -C target-cpu=x86-64-v3 -C debuginfo=2 -C remark=all \
                -A improper_ctypes_definitions \
                --emit "link=$out/kernel.dll,asm=$out/kernel.s" "$source" 2> "$out/remarks.txt"
            ;;
        *)
            flags="-O3 -march=x86-64-v3 -ffreestanding -fno-exceptions -Wall -Werror"
            # shellcheck disable=SC2086
            clang $flags -S -o "$out/kernel.s" "$source" 2> "$out/remarks.txt" &&
                clang $flags -g -shared -nostdlib -fuse-ld=lld -Wl,-noentry "-Wl,-pdb:$out/kernel.pdb" -o "$out/kernel.dll" \
                    -Rpass=.* -Rpass-missed=.* -Rpass-analysis=.* "$source" 2> "$out/remarks.txt"
            ;;
        esac || { grep -v remark "$out/remarks.txt" | grep -A5 error >&2; exit 1; }
    done
done
