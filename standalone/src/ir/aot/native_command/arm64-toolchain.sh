# The integrated assembler and musl sysroot are supplied with the Rust targets.
arm64_stub() {
    rustc --target aarch64-unknown-linux-musl --edition 2024 --crate-type lib \
        --emit=obj -O "$1/stub-arm64.rs" -o "$2"
}

arm64_linker() {
    host=$(rustc -vV | sed -n 's/^host: //p')
    printf '%s/lib/rustlib/%s/bin/rust-lld\n' "$(rustc --print sysroot)" "$host"
}
