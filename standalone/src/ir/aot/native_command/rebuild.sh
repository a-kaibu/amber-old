#!/bin/sh
set -eu
directory=$(cd "$(dirname "$0")" && pwd)
manifest=$(cd "$directory/../../../.." && pwd)/Cargo.toml
temporary=$(mktemp -d)
trap 'rm -f "$temporary/stub.o"; rmdir "$temporary"' EXIT
target_dir="${CARGO_TARGET_DIR:-$(dirname "$manifest")/target}"
case "${1:-x86_64-linux}" in
    x86_64-linux)
        target=x86_64-unknown-linux-musl
        artifact=runner.elf
        gcc -m64 -c "$directory/stub.S" -o "$temporary/stub.o"
        set -- -C link-arg=-Wl,--undefined=amber_dispatch -C link-arg=-Wl,--build-id
        ;;
    aarch64-linux)
        target=aarch64-unknown-linux-musl
        artifact=runner-aarch64.elf
        . "$directory/arm64-toolchain.sh"
        arm64_stub "$directory" "$temporary/stub.o"
        set -- -C "linker=$(arm64_linker)" -C linker-flavor=ld.lld \
            -C link-self-contained=yes -C link-arg=--undefined=amber_dispatch -C link-arg=--build-id
        ;;
    aarch64-macos)
        target=aarch64-apple-darwin
        artifact=runner-aarch64.macho
        cc -arch arm64 -c "$directory/stub-macos.S" -o "$temporary/stub.o"
        set -- -C link-arg=-Wl,-u,_amber_dispatch,-u,_amber_code_space \
            -C link-arg=-Wl,-segprot,__AMBER,rx,rx -C link-arg=-Wl,-adhoc_codesign
        ;;
    *)
        echo "unsupported native command target $1" >&2
        exit 1
        ;;
esac
cargo rustc --manifest-path "$manifest" --locked --release --target "$target" \
    --target-dir "$target_dir" --features command-runtime -- \
    -A dead_code -A unused_imports -C "link-arg=$temporary/stub.o" "$@"
cp "$target_dir/$target/release/amber-standalone" "$directory/$artifact"
