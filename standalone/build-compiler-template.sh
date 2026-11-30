#!/bin/sh
set -eu
if [ "$#" -lt 2 ] || [ "$#" -gt 3 ] || { [ "$#" -eq 3 ] && [ "$3" != "--compact" ]; }; then
    echo "usage: sh standalone/build-compiler-template.sh TARGET OUTPUT [--compact]" >&2
    exit 1
fi
directory=$(cd "$(dirname "$0")" && pwd)
temporary=$(mktemp -d)
trap 'rm -f "$temporary/stub.o"; rmdir "$temporary"' EXIT
target_dir=${CARGO_TARGET_DIR:-"$directory/target"}
features=compiler-runtime
if [ "${3:-}" = "--compact" ]; then
    features=compact-compiler
fi

case "$1" in
    x86_64-linux)
        target=x86_64-unknown-linux-musl
        gcc -m64 -c "$directory/src/ir/aot/native_command/stub.S" -o "$temporary/stub.o"
        set -- "$2" amber-standalone -C link-arg=-Wl,--undefined=amber_dispatch -C link-arg=-Wl,--build-id
        ;;
    aarch64-linux)
        target=aarch64-unknown-linux-musl
        native="$directory/src/ir/aot/native_command"
        . "$native/arm64-toolchain.sh"
        arm64_stub "$native" "$temporary/stub.o"
        set -- "$2" amber-standalone -C "linker=$(arm64_linker)" -C linker-flavor=ld.lld \
            -C link-self-contained=yes -C link-arg=--undefined=amber_dispatch -C link-arg=--build-id
        ;;
    aarch64-macos)
        target=aarch64-apple-darwin
        cc -arch arm64 -c "$directory/src/ir/aot/native_command/stub-macos.S" -o "$temporary/stub.o"
        set -- "$2" amber-standalone -C link-arg=-Wl,-u,_amber_dispatch,-u,_amber_code_space \
            -C link-arg=-Wl,-segprot,__AMBER,rx,rx -C link-arg=-Wl,-adhoc_codesign
        ;;
    wasm32-wasip3)
        target=wasm32-wasip3
        rustc --target "$target" --edition 2024 --crate-type lib --emit=obj -O \
            "$directory/src/ir/aot/wasi_command/stub.rs" -o "$temporary/stub.o"
        set -- "$2" amber-standalone.wasm -C link-arg=--export=amber_metadata \
            -C link-arg=--export=amber_invoke -C link-arg=--export=amber_command_effect
        ;;
    wasm32-browser)
        target=wasm32-unknown-unknown
        features="$features,browser"
        set -- "$2" amber-standalone.wasm
        ;;
    *)
        echo "unsupported AOT compiler template target $1" >&2
        exit 1
        ;;
esac
output=$1
artifact=$2
shift 2
if [ -f "$temporary/stub.o" ]; then
    set -- -C "link-arg=$temporary/stub.o" "$@"
fi
cargo rustc --manifest-path "$directory/Cargo.toml" --locked --release --target "$target" \
    --target-dir "$target_dir" --features "$features" -- "$@"
cp "$target_dir/$target/release/$artifact" "$output"
