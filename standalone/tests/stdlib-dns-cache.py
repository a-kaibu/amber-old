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
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=360)
    assert result.returncode == 0, (command, result.stdout[:600], result.stderr[:2200])
    return json.loads(result.stdout) if result.stdout else None


def wire(data):
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": data.hex()}


def tag(name, *values):
    return {"tag": name, "values": list(values)}


def call(host, name, *arguments):
    args = [wire(arg) if isinstance(arg, bytes) else arg for arg in arguments]
    request = json.dumps({"function": f"dns_cache.{name}", "args": args}).encode()
    return invoke(host, request=request)


zone = b"\x07example\x03com\x00"
qname = b"\x03www" + zone
zone_pointer = b"\xc0\x10"
question_pointer = b"\xc0\x0c"
alias = b"\x04mail" + zone_pointer
ipv4 = b"\xc0\x00\x02\x01"
old_id, new_id = 0x9A2F, 0xA11D


def record(owner, kind, ttl, data, cls=1):
    return owner + struct.pack("!HHIH", kind, cls, ttl, len(data)) + data


def packet(answers=(), authority=(), additional=(), ident=old_id, flags=0x8180, name=qname, kind=1, cls=1):
    header = struct.pack("!6H", ident, flags, 1, len(answers), len(authority), len(additional))
    return header + name + struct.pack("!HH", kind, cls) + b"".join((*answers, *authority, *additional))


def positive(answer=90, authority=30, glue=60, ident=old_id):
    return packet(
        [record(question_pointer, 1, answer, ipv4)],
        [record(zone_pointer, 2, authority, alias)],
        [record(alias, 1, glue, ipv4)],
        ident=ident,
    )


def soa_data(minimum, suffix=zone_pointer):
    return b"\x02ns" + suffix + b"\x0ahostmaster" + suffix + struct.pack("!5I", 17, 10, 20, 100, minimum)


def negative(flags, ttl, minimum=20, ident=old_id, answers=(), name=qname):
    owner = zone_pointer if name == qname else zone
    return packet(answers, [record(owner, 6, ttl, soa_data(minimum, owner))], ident=ident, flags=flags, name=name)


def check(host):
    def refreshed(data, age):
        return call(host, "refresh", data, new_id, age)

    assert refreshed(positive(), 0) == tag("Some", wire(positive(ident=new_id)))
    assert refreshed(positive(), 5) == tag("Some", wire(positive(85, 25, 55, new_id)))
    assert refreshed(positive(), 29) == tag("Some", wire(positive(61, 1, 31, new_id)))
    assert refreshed(positive(), 30) == "None"
    assert refreshed(positive(), -1) == "None"
    assert refreshed(positive(glue=0), 0) == "None"
    assert refreshed(positive(answer=1 << 31), 0) == "None"
    great = packet([record(question_pointer, 1, (1 << 31) - 1, ipv4)])
    tiny = packet([record(question_pointer, 1, 1, ipv4)], ident=new_id)
    assert refreshed(great, (1 << 31) - 2) == tag("Some", wire(tiny))
    assert refreshed(great, (1 << 31) - 1) == "None"

    for flags in (0x8180, 0x8183):
        assert refreshed(negative(flags, 45), 5) == tag("Some", wire(negative(flags, 15, ident=new_id)))
        assert refreshed(negative(flags, 9), 5) == tag("Some", wire(negative(flags, 4, ident=new_id)))
        assert refreshed(negative(flags, 45), 20) == "None"
        assert refreshed(negative(flags, 45, minimum=0), 0) == "None"
    cname = record(question_pointer, 5, 70, alias)
    target_answer = record(alias, 1, 35, ipv4)
    complete = packet([cname, target_answer])
    aged = packet([record(question_pointer, 5, 65, alias), record(alias, 1, 30, ipv4)], ident=new_id)
    assert refreshed(complete, 5) == tag("Some", wire(aged))
    nodata = negative(0x8180, 70, answers=[cname])
    aged = negative(0x8180, 15, answers=[record(question_pointer, 5, 15, alias)], ident=new_id)
    assert refreshed(nodata, 5) == tag("Some", wire(aged))
    two_soa = packet(authority=[record(zone_pointer, 6, 30, soa_data(20)), record(zone_pointer, 6, 25, soa_data(10))])
    assert refreshed(two_soa, 10) == "None"

    stale = [
        positive() + b"\x00",
        packet(flags=0x0180),
        packet([target_answer], flags=0x8380),
        packet([target_answer], flags=0x8182),
        packet(authority=[record(zone_pointer, 2, 30, alias)]),
        packet(authority=[record(zone_pointer, 6, 30, soa_data(20)[:-1])]),
        negative(0x8183, 30, name=b"\x0bfakeexample\x03com\x00"),
        packet([target_answer], additional=[record(b"\x00", 41, 0, b"", 1232)]),
        packet([target_answer], additional=[record(alias, 250, 30, b"")]),
    ]
    for data in stale:
        assert refreshed(data, 0) == "None"

    stored = call(host, "remember", 7, 1000, positive())
    assert stored == tag("Some", tag("Stored", 7, 1000, wire(positive(ident=0))))
    entry = stored["values"][0]
    key = [7, 1005, new_id, b"\x03WWW\x07ExAmPlE\x03COM\x00", 1, 1, True]
    assert call(host, "lookup", entry, *key) == tag("Some", wire(positive(85, 25, 55, new_id)))
    for position, wrong in [(0, 8), (1, 999), (1, 1030), (3, zone), (4, 28), (5, 3), (6, False)]:
        args = key.copy()
        args[position] = wrong
        assert call(host, "lookup", entry, *args) == "None"

    many = packet([record(question_pointer, 1, 80, ipv4)] * 2048)
    newer = packet([record(question_pointer, 1, 79, ipv4)] * 2048, ident=new_id)
    assert refreshed(many, 1) == tag("Some", wire(newer))


with tempfile.TemporaryDirectory(prefix="stdlib-dns-cache-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["dns_cache"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text(
        "module probe layer app;\nfn ready() -> Bool effects {} { return true; }\n", encoding="utf-8",
    )
    proof, cache = work / "dns-cache.proof", work / "cache"
    count = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count
    exe, guest = work / f"cache{suffix}", work / "cache.component.wasm"
    flags = ("build", project, "--aot", "--cache", cache, "--target")
    invoke(native, *flags, target, "-o", exe)
    invoke(wasi, *flags, "wasm32-wasip3", "-o", guest)
    assert b"amber-ir-v1" not in exe.read_bytes()
    assert b"amber-ir-v1" not in guest.read_bytes()
    check([str(exe.resolve())])
    check([wasmtime, "run", "--dir", ".", guest.as_posix()])
    print(f"verified {count} obligations, DNS TTL ageing and negative cache entries")
