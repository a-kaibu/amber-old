import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, request=None, fails=False):
    result = subprocess.run(
        [*host, *map(str, args)], input=request, capture_output=True, env=environment, timeout=90,
    )
    assert (result.returncode != 0) == fails, (result.args, result.stdout, result.stderr)
    return result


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
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    project = work / "reader"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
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
    binary = work / "reader.elf"
    component = work / "reader.wasm"
    cross_binary = work / "reader-from-preview3.elf"
    invoke(native, "build", project, "--aot", "-o", binary)
    invoke(wasi, "build", project, "--aot", "-o", component)
    invoke(wasi, "build", project, "--aot", "--target", "x86_64-linux", "-o", cross_binary)
    assert binary.read_bytes() == cross_binary.read_bytes()
    apps = ([str(binary)], [wasmtime, "run", str(component)])

    for value, offset in cases:
        if isinstance(value, str):
            encoded, bytes_value = value, value.encode("utf-8")
        else:
            encoded, bytes_value = {"bytes": value.hex()}, value
        expected = reference(bytes_value, offset)
        request = json.dumps({"function": "reader.next", "args": [encoded, offset]}).encode()
        for app in apps:
            assert json.loads(invoke(app, request=request).stdout) == expected, (value, offset, app)

    for encoded, offset, raw in [("雪😀", 3, "雪😀".encode()), ({"bytes": "eda080"}, 0, bytes.fromhex("eda080"))]:
        args = json.dumps([encoded, offset])
        for compiler in (native, wasi):
            run = invoke(compiler, "run", project, "reader.next", "--args", args)
            assert json.loads(run.stdout)["result"] == reference(raw, offset)

    for app in apps:
        for offset in (-1, 2, 2**140):
            request = json.dumps({"function": "reader.next", "args": ["a", offset]}).encode()
            assert b"E_PRECONDITION" in invoke(app, request=request, fails=True).stderr

    wrong = work / "wrong.amber"
    source = Path("stdlib/utf8.amber").read_text(encoding="utf-8")
    assert "Decoded.Scalar(three, 3)" in source
    wrong.write_text(source.replace("Decoded.Scalar(three, 3)", "Decoded.Scalar(three + 1, 3)"), encoding="utf-8")
    rejected = invoke(native, "check", wrong, "--json", fails=True)
    diagnostic, = json.loads(rejected.stdout)["diagnostics"]
    assert "obligation failed for decode" in diagnostic["message"], diagnostic
    model = diagnostic["counterexample"]
    value = model["a_value"]
    raw = value.encode("utf-8") if isinstance(value, str) else bytes.fromhex(value["bytes"])
    assert reference(raw, model["a_offset"])["values"][1] == 3, diagnostic

print("Verified UTF-8 decoding agrees with the reference, IR and AOT")
