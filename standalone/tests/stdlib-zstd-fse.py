import json
import os
import random
from pathlib import Path
import subprocess
import sys
import tempfile

amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
environment = {**os.environ, "PATH": ""}


def run_tool(command, request=None):
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=360)
    assert result.returncode == 0, (command, result.stdout[:300], result.stderr[:300])
    return json.loads(result.stdout) if result.stdout else None


def invoke(host, name, *args):
    wire = json.dumps({
        "function": "zstd_fse." + name,
        "args": [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in args],
    }).encode()
    return run_tool(host, wire)


def raw_string(wire):
    return wire.encode() if isinstance(wire, str) else bytes.fromhex(wire["bytes"])


def encode_header(log, counts):
    encoded = log - 5
    length = 4

    def write(value, width):
        nonlocal encoded, length
        encoded |= value << length
        length += width

    pending = 1 << log
    index = 0
    while index < len(counts):
        probability = counts[index]
        code = probability + 1
        bits = (pending + 1).bit_length() - 1
        split = 1 << bits
        cutoff = 2 * split - pending - 2
        if code < cutoff:
            write(code, bits)
        else:
            write(code if code < split else code + cutoff, bits + 1)
        pending -= abs(probability)
        index += 1
        if probability == 0:
            run = 0
            while index < len(counts) and counts[index] == 0:
                index += 1
                run += 1
            while run >= 3:
                write(3, 2)
                run -= 3
            write(run, 2)
    assert pending == 0
    return encoded.to_bytes((length + 7) // 8, "little")


def expected_table(log, probabilities):
    size = 1 << log
    step = size // 2 + size // 8 + 3
    rare = [symbol for symbol, probability in enumerate(probabilities) if probability == -1]
    reserved = len(rare)
    permutation = [(n * step) % size for n in range(size)]
    regular_slots = iter(slot for slot in permutation if slot < size - reserved)
    groups = [[] for _ in probabilities]
    for index, symbol in enumerate(rare):
        groups[symbol].append(size - index - 1)
    for symbol, probability in enumerate(probabilities):
        if probability > 0:
            groups[symbol].extend(sorted(next(regular_slots) for _ in range(probability)))
    entries = [None] * size
    for symbol, states in enumerate(groups):
        if not states:
            continue
        # RFC 8878 assigns narrower ranges first, starting at the higher states.
        cells = len(states)
        span = 1 << (log - (cells - 1).bit_length())
        long = size // span - cells
        position = 0
        for state_index in (*range(long, cells), *range(long)):
            width = span * (2 if state_index < long else 1)
            entries[states[state_index]] = bytes((symbol, width.bit_length() - 1)) + position.to_bytes(2, "little")
            position += width
        assert position == size
    return b"".join(entries)


fixtures = [
    (5, [1, 2, 3, 4, 5, 6, 11]),
    (5, [2, -1, 0, 0, 0, 0, 9, -1, 19]),
    (5, [-1] * 32),
    (5, [0] * 253 + [-1, 31]),
    (9, [257, -1, 0, 254]),
]
rng = random.Random(8878)
for log in range(5, 10):
    for i in range(5):
        values = [0] * (i * 4 + 10)
        for j in range(1 << log):
            values[rng.randrange(len(values))] += 1
        while values[-1] == 0:
            values.pop()
        values = [-1 if p == 1 and rng.randrange(2) == 0 else p for p in values]
        fixtures.append((log, values))
def check_fixture(host, log, probabilities):
    header = encode_header(log, probabilities)
    stream = b"abc" + header + b"XYZ"
    after = 3 + len(header)
    params = (3, len(stream), len(probabilities), log)
    distribution = invoke(host, "distribution", stream, *params)["values"][0]
    assert distribution["tag"] == "Counts"
    assert distribution["values"][::2] == [log, after]
    words = raw_string(distribution["values"][1])
    assert [int.from_bytes(words[i:i + 2], "little") - 1 for i in range(0, len(words), 2)] == probabilities
    table = invoke(host, "decode_table", stream, *params)["values"][0]
    assert table["tag"] == "Decode"
    assert table["values"][::2] == [log, after]
    entries = raw_string(table["values"][1])
    assert entries == expected_table(log, probabilities), (log, probabilities)
    sequence = b"\x73\xab"
    for slot in (0, (1 << log) // 2, (1 << log) - 1):
        symbol, width, lo, hi = entries[4 * slot:4 * slot + 4]
        cursor = 16 - width
        updated = lo + 256 * hi + (int.from_bytes(sequence, "little") >> cursor)
        assert invoke(host, "step", entries, log, slot, sequence, 0, 16) == {
            "tag": "Some", "values": [{"tag": "Decoded", "values": [symbol, updated, cursor]}],
        }
        assert invoke(host, "step", entries, log, slot, sequence, cursor + 1, 16) == "None"
    assert invoke(host, "decode_table", stream, 3, after - 1, len(probabilities), log) == "None"
    assert invoke(host, "decode_table", stream, 3, len(stream), min(2, len(probabilities) - 1), log) == "None"


windows = sys.platform == "win32"
with tempfile.TemporaryDirectory(prefix="stdlib-zstd-fse-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["zstd_fse"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8"
    )
    (project / "probe.amber").write_text("module probe layer app;\nfn marker() -> Bool effects {} { return true; }\n",
                                        encoding="utf-8")
    wasi = [wasmtime, "run", "--dir", ".", component]
    certificate = (work / "fse.proof").as_posix()
    source = project.as_posix()
    obligations = run_tool([amber, "certify", source, certificate])["proved"]
    assert obligations > 0 and run_tool([*wasi, "audit", source, certificate])["certified"] == obligations

    exe = work / ("fse.exe" if windows else "fse")
    p3 = work / "fse.component.wasm"
    browser = work / "fse.wasm"
    target = "x86_64-windows" if windows else "x86_64-linux"
    for command, platform, artifact in (
        ([amber], target, exe), (wasi, "wasm32-wasip3", p3), ([amber], "wasm32-browser", browser),
    ):
        run_tool([*command, "build", source, "--aot", "--target", platform, "-o", artifact.as_posix()])
    hosts = (
        ([str(exe.resolve())], fixtures),
        ([wasmtime, "run", str(p3.resolve())], fixtures[:5]),
        ([node, "standalone/tests/browser-command.mjs", str(browser.resolve())], fixtures[:5]),
    )
    for host, checks in hosts:
        for log, probabilities in checks:
            check_fixture(host, log, probabilities)
        assert invoke(host, "decode_table", bytes([0x4F]), 0, 1, 15, 9) == "None"

print(f"{len(fixtures)} FSE distributions matched the RFC table layout ({obligations} audited obligations).")
