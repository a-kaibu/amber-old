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
        base, width = mapping + page + 1, len(content)
    C.memmove(base, bytes(content[:width]), width)
    return mapping, base, width


up = {
    role: C.CFUNCTYPE(None, C.c_void_p, C.c_void_p, C.c_void_p, C.c_uint64)(address + layout[role][0])
    for role in ("up_span", "up_commit") if role in layout
}


def restored(base, width, content):
    return list(C.string_at(base, width)) + content[width:]


def run_buffer(case):
    n = case["len"]
    is_up = case["input"] == "up"
    source = case["filtered"] if is_up else case["source"]
    output = case["prior_output"]
    regions = []

    def reserve(key, content, writable):
        mapping, base, width = guarded(n, content, case[key] + len(content) >= 65536)
        regions.append(mapping)
        if not writable:
            assert libc.mprotect(mapping + page, page, mmap.PROT_READ) == 0
        return base, width

    try:
        src, src_width = reserve("src", source, False)
        dst, dst_width = reserve("dst", output, True)
        if is_up:
            previous = case["previous"]
            prev, prev_width = reserve("prev", previous, case["commit"])
            fn = up["up_commit" if case["commit"] else "up_span"]
            fn(dst, src, prev, n)
            if n == 0:
                fn(None, None, None, n)
            result = {"previous": restored(prev, prev_width, previous)}
        else:
            copy(dst, src, n)
            if n == 0:
                copy(None, None, n)
            result = {}
        assert restored(src, src_width, source) == source
        result["output"] = restored(dst, dst_width, output)
        return result
    finally:
        for mapping in regions:
            assert libc.munmap(mapping, 3 * page) == 0


outputs = []
for case in json.loads(input_file.read_bytes())["cases"]:
    if case["input"] == "add":
        outputs.append({"value": str(add(int(case["a"]), int(case["b"])))})
    else:
        outputs.append(run_buffer(case))
assert libc.munmap(address, size) == 0
print(json.dumps(outputs))
