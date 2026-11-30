import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def invoke(*args, status=0):
    command = [*sys.argv[1:], *(a.as_posix() if isinstance(a, Path) else a for a in args)]
    result = subprocess.run(command, capture_output=True, env={**os.environ, "PATH": ""}, timeout=60)
    assert result.returncode == status, (command, result.stdout, result.stderr)
    return result


with tempfile.TemporaryDirectory(prefix="fmt-lint-", dir="build") as directory:
    root = Path(directory).resolve().relative_to(Path.cwd())
    source = root / "sample.amber"
    prefix = b"\xef\xbb\xbf"
    dirty = (
        b"module sample layer app;\r\n"
        b"fn sum(value:Int)->Int effects{}{\r\n"
        b"\tlet  scratch=1; // the word scratch in a comment\r\n"
        b"\tlet _intentional=0;\r\n"
        b"\treturn value+2; \r\n"
        b" }\r\n"
    )
    expected = (
        b"module sample layer app;\r\n"
        b"fn sum(value: Int) -> Int effects {} {\r\n"
        b"  let scratch = 1;  // the word scratch in a comment\r\n"
        b"  let _intentional = 0;\r\n"
        b"  return value + 2;\r\n"
        b"}\r\n"
    )
    source.write_bytes(prefix + dirty)
    policy = root / "policy.json"
    layers = {"app": {"depends_on": [], "effects": []}, "infra": {"depends_on": [], "effects": []}}
    policy.write_text(json.dumps({"layers": layers}), encoding="utf-8")
    test = root / "sample_test.amber"
    test.write_text("test runs effects {} {\n  assert sum(0)==2;\n}\n", encoding="utf-8")
    nested = root / "nested"
    nested.mkdir()
    token_source = nested / "tokens.amber"
    token_source.write_bytes(
        b"module tokens layer app;\n"
        b"type T=Index<8>;\n"
        b"fn answer(v:T)->String effects{} {\n"
        b'\t return if v < 2 { " // }\\"  hi" } else {"other"};\n'
        b"}\n"
    )
    control = nested / "control.amber"
    control.write_text(
        "module control layer app;\n"
        "enum Flag { On, Off }\n"
        "fn choose(a: Bool, b: Bool) -> Int effects {} {\n"
        "  return if if a { b } else { !b } { 1 } else { 2 };\n"
        "}\n"
        "fn pick(flag: Flag) -> Int effects {} {\n"
        "  return match flag { On => 3, Off => 4 };\n"
        "}\n"
        "fn multiline(a: Bool, b: Bool) -> Bool effects {} {\n"
        "  return if (a) &&  // keep this comment\n"
        "  b\n"
        "  { true } else { false };\n"
        "}\n", encoding="utf-8",
    )
    invoke("check", control)
    (root / "vendor").mkdir()
    vendor = root / "vendor" / "broken.amber"
    vendor.write_bytes(b"{")

    result = json.loads(invoke("lint", root, "--json", status=1).stdout)
    findings = result["diagnostics"]
    assert not result["ok"]
    assert [item.get("code") for item in findings] == ["L_FORMAT", "L_UNUSED_LOCAL", "L_FORMAT"], findings
    assert findings[1]["byte"] == len(prefix) + dirty.index(b"scratch")
    assert findings[1]["line"] == 3
    assert Path(findings[2]["path"]).name == test.name
    assert json.loads(invoke("check", root, "--json").stdout) == {"ok": True, "diagnostics": []}

    before = json.loads(invoke("run", root, "sample.sum", "--args", "[40]").stdout)["result"]
    invoke("fmt", "--check", root, status=1)
    assert source.read_bytes() == prefix + dirty
    broken = nested / "unclosed.amber"
    broken.write_bytes(b"{")
    invoke("fmt", root, status=1)
    assert source.read_bytes() == prefix + dirty
    broken.unlink()
    invoke("fmt", root)
    assert source.read_bytes() == prefix + expected
    assert vendor.read_bytes() == b"{"
    assert b'type T = Index<8>;' in token_source.read_bytes()
    assert b'" // }\\"  hi"' in token_source.read_bytes()
    assert b"if (v < 2)" in token_source.read_bytes()
    control_text = control.read_text(encoding="utf-8")
    assert "if (if (a) { b } else { !b }) { 1 } else { 2 }" in control_text
    assert "match (flag) {" in control_text
    assert "return if ((a) &&  // keep this comment\n    b)\n  {" in control_text
    invoke("check", control)
    invoke("fmt", root, "--check")
    after = json.loads(invoke("run", root, "sample.sum", "--args", "[40]").stdout)["result"]
    assert before == after == 42

    source.write_bytes((prefix + expected).replace(b"let scratch ", b"let _scratch "))
    assert json.loads(invoke("--json", "lint", root).stdout) == {"ok": True, "diagnostics": []}
    control_rule = root / "condition.amber"
    control_rule.write_bytes(b"module condition layer app;\nfn f(flag: Bool) -> Int effects {} {\n  return if flag { 0 } else { 1 };\n}\n")
    rules = json.loads(invoke("lint", root, "--json", status=1).stdout)["diagnostics"]
    assert [rule["code"] for rule in rules] == ["L_FORMAT"], rules
    invoke("fmt", control_rule)
    assert b"if (flag)" in control_rule.read_bytes()

    (root / "driver.amber").write_text(
        "module driver layer infra;\nfn wrong() -> Int effects {} { return sample.sum(40); }\n",
        encoding="utf-8",
    )
    violation = json.loads(invoke("lint", root, "--json", status=1).stdout)
    assert violation["diagnostics"][0]["code"] == "E_ARCHITECTURE", violation

print("Formatter and project lint preserve source behavior and enforce formatting, local usage and architecture")
