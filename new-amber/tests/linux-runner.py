"""Execute component entries from an RX mapping of the exact Linux ELF."""
import ctypes as C
import json
import mmap
import os
from pathlib import Path
import sys


elf, layout_file, input_file = map(Path, sys.argv[1:])
layout = json.loads(layout_file.read_bytes())["entries"]
libc = C.CDLL(None, use_errno=True)
libc.mmap.restype = C.c_void_p
libc.mmap.argtypes = [C.c_void_p, C.c_size_t, C.c_int, C.c_int, C.c_int, C.c_longlong]
libc.mprotect.argtypes = [C.c_void_p, C.c_size_t, C.c_int]
libc.munmap.argtypes = [C.c_void_p, C.c_size_t]
page = os.sysconf("SC_PAGE_SIZE")
with elf.open("rb") as file:
    size = os.fstat(file.fileno()).st_size
    address = libc.mmap(None, size, mmap.PROT_READ | mmap.PROT_EXEC, mmap.MAP_PRIVATE, file.fileno(), 0)
assert address != C.c_void_p(-1).value
add = C.CFUNCTYPE(C.c_uint64, C.c_uint64, C.c_uint64)(address + layout["add"][0])
copy = C.CFUNCTYPE(None, C.c_void_p, C.c_void_p, C.c_uint64)(address + layout["copy"][0])


def guarded(n, content, end):
    mapping = libc.mmap(None, 3 * page, 0, mmap.MAP_PRIVATE | mmap.MAP_ANON, -1, 0)
    assert mapping != C.c_void_p(-1).value
    assert libc.mprotect(mapping + page, page, mmap.PROT_READ | mmap.PROT_WRITE) == 0
    if end:
        base, width = mapping + 2 * page - n, n
    else:
        base, width = mapping + page + 1, 8
    C.memmove(base, bytes(content[:width]), width)
    return mapping, base, width


outputs = []
for case in json.loads(input_file.read_bytes())["cases"]:
    if case["input"] == "add":
        outputs.append({"value": str(add(int(case["a"]), int(case["b"])))})
        continue
    n = case["len"]
    source_map, src, src_width = guarded(n, case["source"], case["src"] >= 65528)
    output_map, dst, dst_width = guarded(n, case["prior_output"], case["dst"] >= 65528)
    try:
        assert libc.mprotect(source_map + page, page, mmap.PROT_READ) == 0
        copy(dst, src, n)
        assert list(C.string_at(src, src_width)) == case["source"][:src_width]
        outputs.append({"output": list(C.string_at(dst, dst_width)) + case["prior_output"][dst_width:]})
        if n == 0:
            copy(None, None, n)
    finally:
        assert libc.munmap(source_map, 3 * page) == 0
        assert libc.munmap(output_map, 3 * page) == 0
assert libc.munmap(address, size) == 0
print(json.dumps(outputs))
