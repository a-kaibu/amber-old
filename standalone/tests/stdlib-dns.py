import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(argument).resolve()) for argument in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
environment = {**os.environ, "PATH": ""}
target, suffix = ("x86_64-windows", ".exe") if sys.platform == "win32" else ("x86_64-linux", "")


def invoke(host, *args, request=None):
    command = [*host, *(argument.as_posix() if isinstance(argument, Path) else argument for argument in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=240)
    assert result.returncode == 0, (command, result.stdout[:600], result.stderr[:2000])
    return json.loads(result.stdout) if result.stdout else None


def wire(value):
    try:
        return value.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": value.hex()}


def tag(name, *values):
    return {"tag": name, "values": list(values)}


def some(value):
    return tag("Some", value)


def call(host, function, *arguments):
    args = [{"bytes": argument.hex()} if isinstance(argument, bytes) else argument for argument in arguments]
    return invoke(host, request=json.dumps({"function": f"dns.{function}", "args": args}).encode())


def header(ident, flags, questions, answers, authority, additional):
    return struct.pack("!HHHHHH", ident, flags, questions, answers, authority, additional)


def record(owner, kind, ttl, data, cls=1):
    return owner + struct.pack("!HHIH", kind, cls, ttl, len(data)) + data


def check(host):
    example = b"\x07example\x03com\x00"
    assert call(host, "dotted_name", "example.com") == some(wire(example))
    assert call(host, "dotted_name", "example.com.") == some(wire(example))
    assert call(host, "dotted_name", ".") == some("\x00")
    for invalid in ("", ".a", "a..b", "a..", "a" * 64, ".".join(["a" * 63] * 4)):
        assert call(host, "dotted_name", invalid) == "None"
    max_labels = [b"a" * 63, b"b" * 63, b"c" * 63, b"d" * 61]
    full_name = b"".join(bytes([len(label)]) + label for label in max_labels) + b"\x00"
    assert call(host, "dotted_name", b".".join(max_labels)) == some(wire(full_name))
    assert call(host, "name_at", full_name, 0, len(full_name)) == some(tag("Expanded", wire(full_name), 255))
    too_long = full_name[:-63] + b"\x3e" + b"d" * 62 + b"\x00"
    assert call(host, "name_at", too_long, 0, len(too_long)) == "None"

    ident = 0xA1B2
    question = example + struct.pack("!HH", 1, 1)
    query = header(ident, 0x0100, 1, 0, 0, 0) + question
    assert call(host, "query", ident, example, 1, 1, True) == some(wire(query))
    root_query = header(ident, 0, 1, 0, 0, 0) + b"\x00" + struct.pack("!HH", 28, 1)
    assert call(host, "query", ident, b"\x00", 28, 1, False) == some(wire(root_query))
    for invalid in (b"", b"\x00\x00", b"\xc0\x0c", b"\x40", b"\x03hi"):
        assert call(host, "query", ident, invalid, 1, 1, True) == "None"
    assert call(host, "question_at", query, 12) == some(tag("Item", wire(example), 1, 1, len(query)))
    assert call(host, "message", query) == some(tag("Sections", tag("Fields", ident, 0x100, 1, 0, 0, 0), *([len(query)] * 3)))

    # An alias uses a compressed suffix, and a later owner points to that alias.
    start = 12 + len(question)
    alias_wire = b"\x05alias" + example
    alias = record(b"\xc0\x0c", 5, 300, b"\x05alias\xc0\x0c")
    alias_data = start + 12
    alias_end = start + len(alias)
    ipv4 = record(struct.pack("!H", 0xC000 + alias_data), 1, 4294967295, b"\xc0\x00\x02\x01")
    authority = alias_end + len(ipv4)
    ipv6 = record(b"\xc0\x0c", 28, 42, bytes.fromhex("20010db8000000000000000000000001"))
    additional = authority + len(ipv6)
    opt = record(b"\x00", 41, 0, b"", cls=1232)
    response = header(ident, 0x8180, 1, 2, 1, 1) + question + alias + ipv4 + ipv6 + opt
    assert call(host, "header", response) == some(tag("Fields", ident, 0x8180, 1, 2, 1, 1))
    assert call(host, "message", response) == some(
        tag("Sections", tag("Fields", ident, 0x8180, 1, 2, 1, 1), start, authority, additional),
    )
    item = tag("Data", wire(example), 5, 1, 300, alias_data, alias_end)
    assert call(host, "record_at", response, start) == some(item)
    assert call(host, "name_data", response, item) == some(wire(alias_wire))
    assert call(host, "record_at", response, alias_end) == some(
        tag("Data", wire(alias_wire), 1, 1, 4294967295, alias_end + 12, authority),
    )
    for bad in (response[:11], response[:-1], response + b"\x00",
                header(ident, 0, 0, 65535, 0, 0), bytes(65536)):
        assert call(host, "message", bad) == "None"
    assert call(host, "name_at", response, alias_data, alias_end - 1) == "None"
    assert call(host, "name_at", response, -1, len(response)) == "None"
    assert call(host, "name_at", response, alias_data, len(response) + 1) == "None"
    assert call(host, "name_data", response, tag("Data", "", 5, 1, 0, alias_data, alias_end + 1)) == "None"

    prefix = bytes(12)
    for malformed in (b"\xc0\x0c", b"\xc0\x01", b"\xc0\x0e\x00", b"\x01a\xc0\x0c", b"\x80", b"\x02a"):
        packet = prefix + malformed
        assert call(host, "name_at", packet, 12, len(packet)) == "None"
    chain = bytearray(prefix + b"\x00")
    previous = 12
    for _ in range(8000):
        source = len(chain)
        chain.extend(struct.pack("!H", 0xC000 + previous))
        previous = source
    assert call(host, "name_at", bytes(chain), previous, len(chain)) == some(
        tag("Expanded", "\x00", len(chain)),
    )
    many = header(ident, 0x8180, 0, 2048, 0, 0) + record(b"\x00", 16, 0, b"") * 2048
    assert call(host, "message", many) == some(
        tag("Sections", tag("Fields", ident, 0x8180, 0, 2048, 0, 0), 12, len(many), len(many)),
    )


with tempfile.TemporaryDirectory(prefix="stdlib-dns-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        json.dumps({"stdlib": ["dns"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}}}),
        encoding="utf-8",
    )
    (project / "probe.amber").write_text(
        "module probe layer app;\nfn ready() -> Bool effects {} { return true; }\n",
        encoding="utf-8",
    )
    proof = work / "dns.proof"
    cache = work / "cache"
    count = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count
    machine, guest = work / f"dns{suffix}", work / "dns.component.wasm"
    invoke(native, "build", project, "--aot", "--target", target, "--cache", cache, "-o", machine)
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "--cache", cache, "-o", guest)
    for entry in ([str(machine.resolve())], [wasmtime, "run", "--dir", ".", guest.as_posix()]):
        check(entry)
    print(f"verified {count} obligations, DNS wire encoding, compression and section boundaries")
