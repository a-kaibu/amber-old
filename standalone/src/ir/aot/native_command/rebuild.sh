#!/bin/sh
set -eu
directory=$(cd "$(dirname "$0")" && pwd)
manifest=$(cd "$directory/../../../.." && pwd)/Cargo.toml
temporary=$(mktemp -d)
trap 'rm -f "$temporary/stub.o"; rmdir "$temporary"' EXIT
target_dir="${CARGO_TARGET_DIR:-$(dirname "$manifest")/target}"
gcc -m64 -c "$directory/stub.S" -o "$temporary/stub.o"
cargo rustc --manifest-path "$manifest" --locked --release --target x86_64-unknown-linux-musl \
    --target-dir "$target_dir" --features command-runtime -- \
    -A dead_code -A unused_imports -C "link-arg=$temporary/stub.o" \
    -C link-arg=-Wl,--undefined=amber_dispatch -C link-arg=-Wl,--build-id
cp "$target_dir/x86_64-unknown-linux-musl/release/amber-standalone" "$directory/runner.elf"
