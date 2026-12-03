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




def run_stream(operations):
    functions = {
        "requirements": C.CFUNCTYPE(C.c_uint32),
        "init": C.CFUNCTYPE(C.c_uint32, C.c_void_p, C.c_uint32, C.c_uint64),
        "reset": C.CFUNCTYPE(C.c_uint32, C.c_void_p),
        "step": C.CFUNCTYPE(C.c_uint32, C.c_void_p, C.c_void_p, C.c_uint32, C.c_void_p, C.c_uint32, C.c_uint32),
    }
    up = {name: prototype(address + layout[f"up_{name}"][0]) for name, prototype in functions.items()}
    packed = up["requirements"]()
    size, alignment = packed & 65535, packed >> 16
    assert (size, alignment) == (88, 8)
    wm, workspace, _ = guarded(size, [0xa5] * size, True)
    assert workspace % alignment == 0
    border = bytes([0x53]) * 16
    C.memmove(workspace - len(border), border, len(border))
    observations = []
    try:
        for op in operations:
            output = None
            if op["op"] == "init":
                bits = up["init"](workspace, op["width"], int(op["max_rows"]))
            elif op["op"] == "reset":
                bits = up["reset"](workspace)
            else:
                bits, output = stream_step(up["step"], workspace, op, border)
            assert C.string_at(workspace - len(border), len(border)) == border
            status = ["ok", "need_input", "need_output", "done", "error"][bits & 15]
            error = [None, "invalid_state", "invalid_argument", "truncated_row", "limit_reached"][(bits >> 4) & 15]
            consumed, written = (bits >> 8) & 255, (bits >> 16) & 255
            assert bits >> 24 == 0 and consumed == written <= len(output or [])
            row = {"status": status, "error": error, "consumed": consumed,
                   "written": written, "workspace": list(C.string_at(workspace, size))}
            if output is not None:
                row["output"] = output
            observations.append(row)
    finally:
        assert libc.munmap(wm, 3 * page) == 0
    return {"workspace_size": size, "workspace_alignment": alignment, "observations": observations}


def stream_step(step, workspace, op, border):
    source, output = op["input"], op["output"]
    regions = []

    def mapped(content):
        if not content:
            return None, None
        mapping, base, _ = guarded(len(content), content, True)
        regions.append(mapping)
        return mapping, base

    try:
        source_map, src = mapped(source)
        _, dst = mapped(output)
        if src is not None:
            assert libc.mprotect(source_map + page, page, mmap.PROT_READ) == 0
        if dst is not None:
            C.memmove(dst - len(border), border, len(border))
        bits = step(workspace, src, len(source), dst, len(output), op["final_input"])
        if dst is None:
            return bits, []
        assert C.string_at(dst - len(border), len(border)) == border
        return bits, list(C.string_at(dst, len(output)))
    finally:
        for mapping in regions:
            assert libc.munmap(mapping, 3 * page) == 0


inputs = json.loads(input_file.read_bytes())
if "operations" in inputs:
    outputs = run_stream(inputs["operations"])
else:
    outputs = []
    for case in inputs["cases"]:
        if case["input"] == "add":
            outputs.append({"value": str(add(int(case["a"]), int(case["b"])))})
        else:
            outputs.append(run_buffer(case))
assert libc.munmap(address, size) == 0
print(json.dumps(outputs))
