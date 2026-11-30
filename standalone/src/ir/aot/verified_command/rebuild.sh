#!/bin/sh
set -eu
cd "$(dirname "$0")"
temporary=$(mktemp -d)
trap 'rm -f "$temporary/entry.o" "$temporary/entry.elf"; rmdir "$temporary"' EXIT
gcc -m64 -std=c11 -Os -Wall -Wextra -Werror -ffreestanding -fpie -fno-builtin \
    -fno-stack-protector -fno-asynchronous-unwind-tables -fno-unwind-tables \
    -fno-ident -fno-tree-loop-distribute-patterns -ffunction-sections -fdata-sections \
    -c entry.c -o "$temporary/entry.o"
ld -m elf_x86_64 --build-id=none -T layout.ld "$temporary/entry.o" -o "$temporary/entry.elf"
test "$(nm "$temporary/entry.elf" | awk '$3 == "amber_entry" {print $1}')" = 0000000000000000
test -z "$(nm -u "$temporary/entry.elf")"
objcopy -O binary --only-section=.amber "$temporary/entry.elf" entry.bin
