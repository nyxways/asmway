#!/bin/sh
# Builds both sides of every case into target/cases/<case>/<side>/: kernel.dll, kernel.pdb, kernel.s, remarks.txt,
# wasm/kernel.wasm and wasm/kernel.s, and for C and C++ a64/kernel.o and a64/kernel.s.
# With two arguments, the cases of another folder into another one. Without, target/cases/shown/ too: a build without
# optimization, for the names of fields and types.
set -eu
cd "$(dirname "$0")/.."
for dir in "${1:-cases}"/*/; do
    name=$(basename "$dir")
    for source in "$dir"before.* "$dir"after.*; do
        [ -e "$source" ] || continue
        side=$(basename "${source%.*}")
        out=${2:-target/cases}/$name/$side
        if [ "$out/wasm/kernel.wasm" -nt "$source" ] && [ "$out/wasm/kernel.wasm" -nt rust-toolchain.toml ] &&
            [ "$out/wasm/kernel.wasm" -nt tools/build-cases.sh ]; then
            continue
        fi
        mkdir -p "$out/wasm"
        case $source in
        *.rs)
            flags="--edition 2024 --crate-name kernel --crate-type cdylib -C opt-level=3 -C codegen-units=1
                -C debuginfo=2 -A improper_ctypes_definitions"
            # shellcheck disable=SC2086
            rustc $flags -C target-cpu=x86-64-v3 -C remark=all \
                --emit "link=$out/kernel.dll,asm=$out/kernel.s" "$source" 2> "$out/remarks.txt" &&
                rustc $flags --target wasm32-unknown-unknown -C target-feature=+simd128 \
                    --emit "link=$out/wasm/kernel.wasm,asm=$out/wasm/kernel.s" "$source" 2>> "$out/remarks.txt"
            ;;
        *)
            flags="-O3 -ffreestanding -fno-exceptions -Wall -Werror"
            x64="$flags -march=x86-64-v3"
            a64="$flags --target=aarch64-linux-gnu -fno-rtti -D__declspec(x)="
            wasm="$flags --target=wasm32 -msimd128 -fno-rtti -D__declspec(x)=__attribute__((visibility(\"default\")))"
            mkdir -p "$out/a64"
            # shellcheck disable=SC2086
            clang $x64 -S -o "$out/kernel.s" "$source" 2> "$out/remarks.txt" &&
                clang $a64 -S -o "$out/a64/kernel.s" "$source" 2>> "$out/remarks.txt" &&
                clang $a64 -g -c -o "$out/a64/kernel.o" "$source" 2>> "$out/remarks.txt" &&
                clang $wasm -S -o "$out/wasm/kernel.s" "$source" 2>> "$out/remarks.txt" &&
                clang $x64 -g -shared -nostdlib -fuse-ld=lld -Wl,-noentry "-Wl,-pdb:$out/kernel.pdb" \
                    -o "$out/kernel.dll" -Rpass=.* -Rpass-missed=.* -Rpass-analysis=.* "$source" 2> "$out/remarks.txt" &&
                clang $wasm -g -nostdlib -Wl,--no-entry -Wl,--export-dynamic \
                    -o "$out/wasm/kernel.wasm" "$source" 2>> "$out/remarks.txt"
            ;;
        esac || { grep -v remark "$out/remarks.txt" | grep -A5 error >&2; exit 1; }
    done
done
if [ $# -eq 0 ]; then
    source=crates/asmway/tests/shown/shown.rs
    out=target/cases/shown
    if ! [ "$out/shown.dll" -nt "$source" ] || ! [ "$out/shown.dll" -nt rust-toolchain.toml ]; then
        mkdir -p "$out"
        rustc --edition 2024 --crate-type cdylib -C opt-level=0 -C debuginfo=2 -o "$out/shown.dll" "$source"
    fi
fi
