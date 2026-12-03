import ctypes as c
import struct
import sys


def run(path, operations, output):
    library = c.CDLL(path)
    word, address = c.c_uint32, c.c_void_p
    for fn, args in (
        (library.amber_up_requirements, []),
        (library.amber_up_init, [address, word, c.c_uint64]),
        (library.amber_up_step, [address, address, word, address, word, word]),
        (library.amber_up_reset, [address]),
    ):
        fn.argtypes = args
        fn.restype = word

    layout = library.amber_up_requirements()
    size, alignment = layout & 65535, layout >> 16
    if not size or alignment != c.alignment(c.c_uint64):
        raise ValueError("unsupported workspace")
    workspace = (c.c_uint64 * ((size + 7) // 8))()
    output.write(struct.pack("<I", layout))

    def exact(length):
        if length > 1 << 20:
            raise ValueError("test buffer exceeds fixture limit")
        data = operations.read(length)
        if len(data) != length:
            raise ValueError("truncated operation")
        return data

    ready = False
    while op := operations.read(1):
        dst = None
        if op == b"\0":
            width, max_rows = struct.unpack("<IQ", exact(12))
            result = library.amber_up_init(workspace, width, max_rows)
            ready |= result & 15 == 0
        elif ready and op == b"\1":
            final, in_len, out_len = struct.unpack("<BII", exact(9))
            src = (c.c_ubyte * in_len).from_buffer_copy(exact(in_len)) if in_len else None
            dst = (c.c_ubyte * out_len).from_buffer_copy(exact(out_len)) if out_len else None
            result = library.amber_up_step(workspace, src, in_len, dst, out_len, final)
        elif ready and op == b"\2":
            result = library.amber_up_reset(workspace)
        else:
            raise ValueError("unexpected operation or uninitialized workspace")
        output.write(struct.pack("<I", result))
        if dst is not None:
            output.write(bytes(dst))


if __name__ == "__main__":
    run(sys.argv[1], sys.stdin.buffer, sys.stdout.buffer)
