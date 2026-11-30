import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


amber, wasmtime, module, node = (str(Path(path).resolve()) for path in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
target, suffix = ("x86_64-windows", ".exe") if sys.platform == "win32" else ("x86_64-linux", ".elf")
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=120)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def call(host, function, *values):
    request = json.dumps({"function": function, "args": values}).encode()
    return invoke(host, request=request)


def some(value):
    return {"tag": "Some", "values": [value]}


valid_documents = (
    "false", "null", " \t\ntrue\r\n ", "-0.001E+2", '  "雪😀"', "[]", "{ \n }",
    ' [ ] ', '{"a":[[], {}, -0, true, false, null, "x"], "b":{"snow":"\\u96EA"}}\n',
    '{"same":1,"same":2}', "[" * 4096 + "null" + "]" * 4096,
    '{"x":[' * 2048 + "false" + "]}" * 2048,
    '["' + "雪😀" * 4096 + '"]',
)
invalid_documents = (
    "", " \r\n", "\vnull", "\u00a0null", "\ufeffnull", "true false", "nullx",
    "false!", "2 !", '""1', "tru", "nul", "01", "-0.00e+", "NaN", "Infinity",
    "{", "[", "[}", "{]", "[1,]", "[,1]", "[1 2]", "[truefalse]", "[1e+]",
    "[1]],", '{"a":}', '{"a" 1}', '{1:2}', '{"a":1,}', '{"a":1 "b":2}',
    '{"a":01}', '{"a":"\\uD800"}', '{"\\uDC00":5}', "[[0]", "{" * 4096,
    {"bytes": "5b22c2225d"}, {"bytes": "7b22ff223a307d"},
)


with tempfile.TemporaryDirectory(prefix="stdlib-json-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "codec"
    project.mkdir()
    policy = project / "policy.json"
    config = {
        "stdlib": ["json"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }
    policy.write_text(json.dumps(config), encoding="utf-8")
    (project / "codec.amber").write_text("""module codec layer app;
fn read_token(value: String, offset: Int) -> json.Quoted effects {}
    ensures match result {
        Token(decoded, end) => 0 <= offset && offset + 1 < end && end <= text.length(value),
        Invalid => true,
    };
{
    return json.read_string(value, offset);
}
""", encoding="utf-8")

    proof = work / "codec.proof"
    cache = work / "proof-cache"
    report = invoke(native, "certify", project, proof, "--cache", cache)
    obligations = report["proved"]
    assert obligations > 0
    assert invoke(wasi, "audit", project, proof)["certified"] == obligations

    config["stdlib"].extend(("utf8", "bytes"))
    policy.write_text(json.dumps(config), encoding="utf-8")
    assert invoke(native, "audit", project, proof)["certified"] == obligations

    executable = work / f"codec{suffix}"
    component = work / "codec.component.wasm"
    browser = work / "codec.wasm"
    for compiler, kind, output in (
        (native, target, executable),
        (wasi, "wasm32-wasip3", component),
        (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--cache", cache, "--aot", "--target", kind, "-o", output)
    hosts = (
        [str(executable.resolve())],
        [wasmtime, "run", str(component.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    plain = ("", '"\\/', "".join(map(chr, range(32))), "雪😀", "\u2028\u2029", "\U0010ffff",
             'A雪😀\n"' * 2048)
    escaped = (
        (r'"\u0000\u0008\u00ff"', "\0\b\xff"),
        (r'"\uD7fF\uE000"', "\ud7ff\ue000"),
        (r'"\ud800\uDC00\uDbfF\uDfFf"', "\U00010000\U0010ffff"),
        (r'"\"\\\/\b\f\n\r\t"', '"\\/\b\f\n\r\t'),
    )
    invalid_tokens = (
        "", '"', r'"unfinished\"', r'"\x00"', r'"\u123"', r'"\ug000"',
        r'"\uD800"', r'"\uDC00"', r'"\uD800\uD800"', r'"\uD800\u0000"',
        '"\n"', '"\0"', '""true', ' ""', '"" ', '"""',
    )
    invalid_bytes = ("80", "ff", "c2", "c080", "eda080", "f4908080")
    number = re.compile(r"-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?")
    number_tokens = (
        "0", "-0", "42", "-0.001E+9", "1e-000", "99.001", "9e" + "9" * 4096,
        "7" * 4096 + "." + "5" * 4096 + "E-" + "8" * 4096,
        "", "-", "012", "-01.0", "0.", "1e", "1e+", "1e++2", "0.1.0", "3e-٤",
        "+1", ".0", "1_2", "NaN", "-Infinity", "1 ", " 1",
    )
    for host in hosts:
        for value in plain:
            encoded = call(host, "json.encode_string", value)
            assert encoded["tag"] == "Some", encoded
            token, = encoded["values"]
            assert json.loads(token) == value
            for candidate in (token, json.dumps(value), json.dumps(value, ensure_ascii=False)):
                assert call(host, "json.decode_string", candidate) == some(value)
        for token, value in escaped:
            assert call(host, "json.decode_string", token) == some(value)
        for token in invalid_tokens:
            assert call(host, "json.decode_string", token) == "None", token
        for raw in invalid_bytes:
            assert call(host, "json.encode_string", {"bytes": raw}) == "None", raw
            assert call(host, "json.decode_string", {"bytes": "22" + raw + "22"}) == "None", raw

        # Only the byte range from opening to closing quote is part of this token.
        packet = {"bytes": "ff225c753936454122ff"}
        assert call(host, "codec.read_token", packet, 1) == {"tag": "Token", "values": ["雪", 9]}
        for offset in (-1, 0, 9, 10, 2**100):
            assert call(host, "json.read_string", packet, offset) == "Invalid", offset

        for token in number_tokens:
            valid = number.fullmatch(token) is not None
            assert call(host, "json.is_number", token) is valid, token[:40]
            if valid:
                assert call(host, "json.number_end", "雪" + token + ",", 3) == some(3 + len(token))
        for token in ("012", "-01", "0.", "1.2e-", "3E++7"):
            assert call(host, "json.number_end", "[" + token + ",", 1) == "None", token
        for offset in (-1, 1, 2**100):
            assert call(host, "json.number_end", "0", offset) == "None", offset

        for document in valid_documents:
            assert call(host, "json.is_value", document) is True, document[:60]
        for document in invalid_documents:
            assert call(host, "json.is_value", document) is False, repr(document)[:60]
        body = ' \t["雪",null]'.encode("utf-8")
        document = {"bytes": (b"\xff" + body + b"\xff").hex()}
        assert call(host, "json.value_end", document, 1) == some(1 + len(body))
        for offset in (-1, 0, 1 + len(body), 2 + len(body), 2**100):
            assert call(host, "json.value_end", document, offset) == "None", offset

    mutation = work / "discarded-byte"
    mutation.mkdir()
    config["stdlib"] = ["utf8"]
    (mutation / "policy.json").write_text(json.dumps(config), encoding="utf-8")
    source = Path("stdlib/json.amber").read_text(encoding="utf-8")
    plain_byte = "else { text.slice(value, offset, offset + 1) }"
    assert source.count(plain_byte) == 1
    (mutation / "json.amber").write_text(source.replace(plain_byte, 'else { "" }'), encoding="utf-8")
    diagnostic, = invoke(native, "check", mutation, "--json", fails=True)["diagnostics"]
    assert diagnostic["code"] == "E_MEASURE" and "json.escaped_byte" in diagnostic["message"], diagnostic

print("JSON strings, numbers and nested values agree on native, Preview 3 and browser AOT")
