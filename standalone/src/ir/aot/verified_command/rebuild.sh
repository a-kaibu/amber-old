#!/bin/sh
set -eu
cd "$(dirname "$0")"
temporary=$(mktemp -d)
trap 'rm -f "$temporary/entry.o" "$temporary/entry.elf"; rmdir "$temporary"' EXIT
case "${1:-x86_64-linux}" in
    x86_64-linux)
        set -- gcc -m64 -fno-tree-loop-distribute-patterns
        linker=ld machine=elf_x86_64 symbols=nm copy=objcopy output=entry.bin
        ;;
    aarch64-linux)
        set -- clang --target=aarch64-linux-gnu -mcmodel=tiny
        linker=ld.lld machine=aarch64linux symbols=llvm-nm copy=llvm-objcopy output=entry-aarch64.bin
        ;;
    *) printf 'Unsupported freestanding runner target %s\n' "$1" >&2; exit 1 ;;
esac
"$@" -std=c11 -Os -Wall -Wextra -Werror -ffreestanding -fpie -fno-builtin \
    -fno-stack-protector -fno-asynchronous-unwind-tables -fno-unwind-tables \
    -fno-ident -ffunction-sections -fdata-sections -c entry.c -o "$temporary/entry.o"
"$linker" -m "$machine" --build-id=none -T layout.ld "$temporary/entry.o" -o "$temporary/entry.elf"
test "$("$symbols" "$temporary/entry.elf" | awk '$3 == "amber_entry" {print $1}')" = 0000000000000000
test -z "$("$symbols" -u "$temporary/entry.elf")"
"$copy" -O binary --only-section=.amber "$temporary/entry.elf" "$output"
