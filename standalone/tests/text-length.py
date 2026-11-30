import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
environment = {**os.environ, "PATH": ""}
source = Path("standalone/tests/text-length.amber")


def execute(command, *args, data=None, fails=False):
    result = subprocess.run(
        [*command, *map(str, args)], input=data, env=environment,
        capture_output=True, timeout=90,
    )
    assert (result.returncode != 0) == fails, (result.args, result.stdout, result.stderr)
    return result


with tempfile.TemporaryDirectory(prefix="text-length-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())

    proof = work / "certificate.json"
    execute(native, "certify", source, proof)
    execute(wasi, "audit", source, proof)
    example = None
    for host in (native, wasi):
        assert execute(host, "eval", source, 'combined("雪", "😀")').stdout.strip() == b"7"
        raw = execute(host, "spec-check", source, "underdetermined").stdout
        analysis = json.loads(raw)["functions"]["underdetermined"]
        current = analysis["example"]
        assert len(current["arguments"]["value"].encode()) == 3, current
        assert current["results"][0] != current["results"][1], current
        if example is not None:
            assert current == example
        example = current

    application = work / ("text-length.exe" if sys.platform == "win32" else "text-length")
    wasm_output = work / "text-length.wasm"
    execute(native, "build", source, "--aot", "-o", application)
    execute(wasi, "build", source, "--aot", "-o", wasm_output)
    values = [
        ("size", ["雪😀\x00"], 8),
        ("combined", ["雪", "😀"], 7),
        ("four", ["", "a", "雪", "😀"], 8),
        ("blank", [""], True),
        ("blank", ["\x00"], False),
        ("select", [False, "a", "😀"], 4),
        ("same_count", ["雪", "雪"], 3),
        ("payload", [{"tag": "Some", "values": ["😀"]}], 4),
        ("payload", ["None"], 0),
        ("two", [2], 2),
    ]
    for host in ([str(application)], [wasmtime, "run", str(wasm_output)]):
        for function, args, expected in values:
            request = json.dumps({"function": function, "args": args}).encode()
            assert json.loads(execute(host, data=request).stdout) == expected
        for function, args in [("size", ["a"]), ("two", [3])]:
            request = json.dumps({"function": function, "args": args}).encode()
            failed = execute(host, data=request, fails=True)
            assert b"E_PRECONDITION" in failed.stderr, failed.stderr

    invalid = work / "invalid.amber"
    invalid.write_text("""module invalid layer app;
fn size(value: String) -> Int effects {}
    requires text.length(value) == 3;
    ensures result == 4;
{
    return text.length(value);
}
""", encoding="utf8")
    for host in (native, wasi):
        checked = execute(host, "check", invalid, "--json", fails=True)
        counterexample = json.loads(checked.stdout)["diagnostics"][0]["counterexample"]
        assert len(counterexample["a_value"].encode()) == 3

    go = work / "portable.go"
    execute(native, "emit-go", source, go)
    execute(wasi, "validate-go", source, go, "--strict")
    code = go.read_text(encoding="utf8")
    original = 'return amber.Length(a_value)'
    assert original in code
    go.write_text(code.replace(original, 'return amber.Integer("0")', 1), encoding="utf8")
    execute(native, "validate-go", source, go, "--strict", fails=True)

    access = Path("standalone/tests/text-access.amber")
    execute(native, "certify", access, proof)
    execute(wasi, "audit", access, proof)
    for host in (native, wasi):
        for function in ("unknown", "unknown_header"):
            analysis = json.loads(execute(host, "spec-check", access, function).stdout)
            example = analysis["functions"][function]["example"]
            value = example["arguments"]["value"].encode()
            assert len(value) == 2 and value[0] == 65, example
            assert example["results"][0] != example["results"][1], example
        assert execute(host, "eval", access, 'text.byte(text.slice("雪", 0, 1), 0)').stdout.strip() == b"233"

    execute(native, "build", access, "--aot", "-o", application)
    execute(wasi, "build", access, "--aot", "-o", wasm_output)
    cases = [
        ("read", ["雪", 1], 155),
        ("read", ["雪", -1], -1),
        ("read", ["雪", 2**160], -1),
        ("read", ["\x00", 0], 0),
        ("joined", ["雪", "😀", 3], 240),
        ("middle_byte", ["雪😀"], 155),
        ("from_octet", [0], "\0"),
        ("from_octet", [128], {"bytes": "80"}),
        ("from_octet", [255], {"bytes": "ff"}),
        ("take", ["雪😀", 3, 7], "😀"),
        ("take", ["雪😀", 7, 7], ""),
        ("rejoin", ["雪😀", 1], "雪😀"),
        ("all_bytes", ["雪😀"], "雪😀"),
        ("optional_head", [""], ""),
        ("optional_head", ["AB"], "A"),
        ("header", ["AB"], 65),
        ("limited", [64], 64),
    ]
    for host in ([str(application)], [wasmtime, "run", str(wasm_output)]):
        for function, args, expected in cases:
            request = json.dumps({"function": function, "args": args}).encode()
            assert json.loads(execute(host, data=request).stdout) == expected
        invalid_inputs = [
            ("from_octet", [-1]),
            ("from_octet", [256]),
            ("from_octet", [2**70]),
            ("take", ["雪", 0, 4]),
            ("take", ["AB", 2, 1]),
            ("limited", [65]),
            ("header", ["BA"]),
            ("header", [""]),
        ]
        for function, args in invalid_inputs:
            request = json.dumps({"function": function, "args": args}).encode()
            assert b"E_PRECONDITION" in execute(host, data=request, fails=True).stderr

    invalid_body = """module invalid layer app;
fn slice(value: String, index: Int) -> String effects {}
{
    return text.slice(value, index, index + 1);
}
"""
    invalid_contract = """module invalid layer app;
fn slice(value: String) -> Bool effects {}
    requires text.slice(value, 0, 1) == "A";
{
    return true;
}
"""
    invalid_octet = """module invalid layer app;
fn octet(value: Int) -> String effects {} {
  return text.octet(value);
}
"""
    certificate = json.loads(proof.read_bytes())
    for program, diagnostic in [(invalid_body, b"obligation failed"), (invalid_contract, b"E_CONTRACT_SAFETY"),
                                (invalid_octet, b"obligation failed")]:
        invalid.write_text(program)
        certificate["subject"] = hashlib.sha256(invalid.read_bytes()).hexdigest()
        proof.write_text(json.dumps(certificate))
        for host in (native, wasi):
            checked = execute(host, "check", invalid, "--json", fails=True)
            assert diagnostic in checked.stdout, checked.stdout
            execute(host, "certify", invalid, work / "invalid-proof.json", fails=True)
            execute(host, "audit", invalid, proof, fails=True)
            execute(host, "build", invalid, "--aot", "-o", work / "invalid-output", fails=True)

    execute(native, "emit-go", access, go)
    execute(wasi, "validate-go", access, go, "--strict")
    code = go.read_text(encoding="utf8")
    original = "return amber.Byte(a_value, a_index)"
    assert original in code
    go.write_text(code.replace(original, "return amber.Integer(\"-1\")", 1), encoding="utf8")
    execute(native, "validate-go", access, go, "--strict", fails=True)

    fragmented = work / "fragmented.amber"
    joined = " + ".join(["piece()"] * 17)
    fragmented.write_text(f"""module fragmented layer app;
private fn piece() -> String effects {{ Tcp }} {{
  return match (tcp.read(7, 1)) {{
    Some(bytes) => bytes,
    None => "",
  }};
}}

private fn measure_prefix(prefix: String) -> Int effects {{ Tcp }} {{
  return 8 * text.length(prefix + {joined}) + 136;
}}

fn measure(value: String, present: Bool) -> Int effects {{ Tcp }}
  ensures result >= 0;
{{
  let status = if (present) {{
    Result::<String, Int>.Ok("HTTP/1.1 X-Header: " + value)
  }} else {{
    Result::<String, Int>.Err(1)
  }};
  return match (status) {{
    Ok(prefix) => measure_prefix(prefix),
    Err(error) => 0,
  }};
}}
""", encoding="utf-8")
    execute(native, "certify", fragmented, proof)
    execute(wasi, "audit", fragmented, proof)

print("String byte operations agree across proofs, diagnostics and native / Preview 3 AOT")
