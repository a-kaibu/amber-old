#!/bin/sh
set -eu
directory=$(cd "$(dirname "$0")" && pwd)
manifest=$(cd "$directory/../../../.." && pwd)/Cargo.toml
temporary=$(mktemp -d)
trap 'rm -f "$temporary/stub.o"; rmdir "$temporary"' EXIT
target_dir="${CARGO_TARGET_DIR:-$(dirname "$manifest")/target}"
rustc --target wasm32-wasip3 --edition 2024 --crate-type lib --emit=obj -O \
    "$directory/stub.rs" -o "$temporary/stub.o"
build_runner() {
    cargo rustc --manifest-path "$manifest" --locked --release --target wasm32-wasip3 \
        --target-dir "$target_dir" --features "$1" -- \
        -A dead_code -A unused_imports -C "link-arg=$temporary/stub.o" \
        -C link-arg=--export=amber_metadata -C link-arg=--export=amber_invoke \
        -C link-arg=--export=amber_command_effect
    cp "$target_dir/wasm32-wasip3/release/amber-standalone.wasm" "$directory/$2.wasm"
}
build_runner wasi-command-runtime runner
build_runner wasi-command-network network
