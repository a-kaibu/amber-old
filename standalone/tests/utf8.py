import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module, node = (str(Path(path).resolve()) for path in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
suffix = ".exe" if windows else ".elf"
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(
        command, input=request, capture_output=True, env=environment, timeout=90,
    )
    assert (result.returncode != 0) == fails, (result.args, result.stdout, result.stderr)
    return result


def call(app, function, *args, fails=False):
    request = json.dumps({"function": function, "args": args}).encode()
    result = invoke(app, request=request, fails=fails)
    return result if fails else json.loads(result.stdout)


def reference(data, offset):
    if offset == len(data):
        return "End"
    for width in range(1, 5):
        try:
            decoded = data[offset:offset + width].decode("utf-8", errors="strict")
        except UnicodeDecodeError:
            continue
        if len(decoded) == 1:
            return {"tag": "Scalar", "values": [ord(decoded), width]}
    return "Invalid"


cases = [
    (b"", 0), (b"\0", 0), (b"\x7f", 0),
    (bytes.fromhex("c280"), 0), (bytes.fromhex("dfbf"), 0),
    (bytes.fromhex("e0a080"), 0), (bytes.fromhex("ed9fbf"), 0),
    (bytes.fromhex("ee8080"), 0), (bytes.fromhex("efbfbf"), 0),
    (bytes.fromhex("f0908080"), 0), (bytes.fromhex("f48fbfbf"), 0),
    ("A雪😀Z", 1), ("A雪😀Z", 4), ("A雪😀Z", 8), ("A雪😀Z", 9), ("A雪😀Z", 2),
    (bytes.fromhex("c080"), 0), (bytes.fromhex("c1bf"), 0), (bytes.fromhex("80"), 0),
    (bytes.fromhex("e09fbf"), 0), (bytes.fromhex("eda080"), 0),
    (bytes.fromhex("f08fbfbf"), 0), (bytes.fromhex("f4908080"), 0),
    (bytes.fromhex("f5808080"), 0), (bytes.fromhex("ff"), 0),
    (bytes.fromhex("c2"), 0), (bytes.fromhex("e298"), 0), (bytes.fromhex("f09f98"), 0),
    (bytes.fromhex("e29841"), 0), (bytes.fromhex("f09f988041ff"), 0),
]


with tempfile.TemporaryDirectory(prefix="utf8-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "reader"
    project.mkdir()
    policy = project / "policy.json"
    policy.write_text(json.dumps({
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []}}, "stdlib": ["utf8"],
    }), encoding="utf-8")
    (project / "reader.amber").write_text("""module reader layer app;

fn next(value: String, offset: Int) -> utf8.Decoded effects {}
    requires offset >= 0;
    requires offset <= text.length(value);
{
    return utf8.decode(value, offset);
}
""", encoding="utf-8")

    proof = work / "reader.proof.json"
    invoke(native, "certify", project, proof)
    invoke(wasi, "audit", project, proof)
    binary = work / f"reader{suffix}"
    component = work / "reader.wasm"
    cross_binary = work / f"reader-from-preview3{suffix}"
    invoke(native, "build", project, "--aot", "--target", target, "-o", binary)
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", component)
    invoke(wasi, "build", project, "--aot", "--target", target, "-o", cross_binary)
    assert binary.read_bytes() == cross_binary.read_bytes()
    browser = work / "reader-browser.wasm"
    invoke(native, "build", project, "--aot", "--target", "wasm32-browser", "-o", browser)
    apps = (
        [str(binary.resolve())], [wasmtime, "run", str(component.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    for value, offset in cases:
        if isinstance(value, str):
            encoded, bytes_value = value, value.encode("utf-8")
        else:
            encoded, bytes_value = {"bytes": value.hex()}, value
        expected = reference(bytes_value, offset)
        for app in apps:
            assert call(app, "reader.next", encoded, offset) == expected, (value, offset, app)

    def valid(raw):
        try:
            raw.decode("utf-8", errors="strict")
            return True
        except UnicodeDecodeError:
            return False

    whole = {value.encode("utf-8") if isinstance(value, str) else value for value, _ in cases}
    whole.update(("A雪😀" * 2048).encode("utf-8") + suffix for suffix in (b"", b"\xe2\x82"))
    for raw in sorted(whole):
        for app in apps:
            assert call(app, "utf8.is_valid", {"bytes": raw.hex()}) is valid(raw)
    surrounded = b"\xff" + "A雪😀Z".encode("utf-8") + b"\x80"
    ranges = [(surrounded, 1, 10), (surrounded, 2, 5), (surrounded, 3, 5),
              (surrounded, 2, 4), (surrounded, 5, 8), (surrounded, 5, 9),
              (surrounded, 6, 6), (surrounded, -1, 4), (surrounded, 5, 4),
              (surrounded, 0, len(surrounded) + 1), (b"\xc2\x80", 0, 1)]
    for raw, first, last in ranges:
        expected = 0 <= first <= last <= len(raw) and valid(raw[first:last])
        for app in apps:
            assert call(app, "utf8.is_valid_range", {"bytes": raw.hex()}, first, last) is expected

    for point in (
        0, 9, 65, 127, 128, 0xA2, 0x7FF, 0x800, 0xD7FF, 0xE000,
        0x96EA, 0xFFFF, 0x10000, 0x1F600, 0x10FFFF,
    ):
        expected = chr(point)
        for app in apps:
            encoded = call(app, "utf8.encode", point)
            assert encoded == expected, (point, encoded, app)
            assert call(app, "reader.next", encoded, 0) == {
                "tag": "Scalar", "values": [point, len(expected.encode("utf-8"))],
            }

    for encoded, offset, raw in [("雪😀", 3, "雪😀".encode()), ({"bytes": "eda080"}, 0, bytes.fromhex("eda080"))]:
        args = json.dumps([encoded, offset])
        for compiler in (native, wasi):
            run = invoke(compiler, "run", project, "reader.next", "--args", args)
            assert json.loads(run.stdout)["result"] == reference(raw, offset)

    for compiler in (native, wasi):
        for point in (127, 128, 0x96EA, 0x10FFFF):
            run = invoke(compiler, "run", project, "utf8.encode", "--args", json.dumps([point]))
            assert json.loads(run.stdout)["result"] == chr(point)

    for app in apps:
        for offset in (-1, 2, 2**140):
            assert b"E_PRECONDITION" in call(app, "reader.next", "a", offset, fails=True).stderr
        for point in (-1, 0xD800, 0xDFFF, 0x110000, 2**140):
            assert b"E_PRECONDITION" in call(app, "utf8.encode", point, fails=True).stderr

    # Selecting the dependency explicitly produces the same input to the auditor.
    config = json.loads(policy.read_text(encoding="utf-8"))
    config["stdlib"].append("bytes")
    policy.write_text(json.dumps(config), encoding="utf-8")
    invoke(native, "audit", project, proof)

    altered = work / "altered"
    altered.mkdir()
    (altered / "policy.json").write_text(json.dumps({
        "layers": {"stdlib": {"depends_on": [], "effects": []}}, "stdlib": ["bytes"],
    }), encoding="utf-8")
    wrong = altered / "utf8.amber"
    source = Path("stdlib/utf8.amber").read_text(encoding="utf-8")
    assert "Decoded.Scalar(three, 3)" in source
    wrong.write_text(source.replace("Decoded.Scalar(three, 3)", "Decoded.Scalar(three + 1, 3)"), encoding="utf-8")
    rejected = invoke(native, "check", altered, "--json", fails=True)
    diagnostic, = json.loads(rejected.stdout)["diagnostics"]
    assert "obligation failed for utf8.decode" in diagnostic["message"], diagnostic
    model = diagnostic["counterexample"]
    value = model["a_value"]
    raw = value.encode("utf-8") if isinstance(value, str) else bytes.fromhex(value["bytes"])
    assert reference(raw, model["a_offset"])["values"][1] == 3, diagnostic

    ascii_case = "if point < 128 { bytes.from_byte(point % 128) }"
    assert ascii_case in source
    wrong.write_text(source.replace(ascii_case, 'if point < 128 { "A" }'), encoding="utf-8")
    rejected = invoke(native, "check", altered, "--json", fails=True)
    diagnostic, = json.loads(rejected.stdout)["diagnostics"]
    assert "obligation failed for utf8.encode" in diagnostic["message"], diagnostic
    point = diagnostic["counterexample"]["a_point"]
    assert 0 <= point < 128 and chr(point) != "A", diagnostic

    lead = "bytes.from_byte(240 + (high / 64) % 8)"
    assert lead in source
    wrong.write_text(
        source.replace(lead, "bytes.from_byte(241 + (high / 64) % 8)"), encoding="utf-8",
    )
    for compiler in (native, wasi):
        rejected = invoke(compiler, "check", altered, "--json", fails=True)
        diagnostic, = json.loads(rejected.stdout)["diagnostics"]
        assert "obligation failed for utf8.encode" in diagnostic["message"], diagnostic
        point = diagnostic["counterexample"]["a_point"]
        assert 0x10000 <= point <= 0x10FFFF, diagnostic
        assert chr(point).encode("utf-8")[0] != 241 + (point // 262144) % 8, diagnostic

print("Verified UTF-8 encoding and decoding agree with the reference, IR and AOT")
