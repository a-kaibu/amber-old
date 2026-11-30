import json
import os
import pathlib
import subprocess
import sys

root = pathlib.Path.cwd()
project = root / "build" / "editor test"
project.mkdir(parents=True, exist_ok=True)
math = project / "lib.amber"
use = project / "app.amber"
source = (
    "module lib layer domain;\r\n"
    "fn twice(x: Int) -> Int effects {} ensures result == x + x; { return x + x; }\r\n"
)
application = (
    "module use layer app;\r\n"
    "// ドメイン 😀 lib.twice()\r\n"
    "fn call(x: Int) -> Int effects {} ensures result == x + x; { return lib.twice(x); }\r\n"
)
math.write_bytes(source.encode())
use.write_bytes(application.encode())
(project / "policy.json").write_text(
    '{"layers":{"app":{"depends_on":["domain"],"effects":[]},"domain":{"depends_on":[],"effects":[]}}}',
    encoding="utf-8",
)
scratch = project / "scratch.amber"
scratch_uri = scratch.as_uri()
math_uri = math.as_uri()
use_uri = use.as_uri()
messages = []


def send(method, params=None, message_id=None):
    request = {"jsonrpc": "2.0", "method": method}
    if params is not None:
        request["params"] = params
    if message_id is not None:
        request["id"] = message_id
    body = json.dumps(request, ensure_ascii=False).encode()
    messages.append(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)


def opened(uri, text):
    send("textDocument/didOpen", {"textDocument": {"languageId": "amber", "uri": uri, "version": 1, "text": text}})


def change(uri, version, text):
    send("textDocument/didChange", {"textDocument": {"uri": uri, "version": version}, "contentChanges": [{"text": text}]})


def at(line, character, method, message_id):
    send(method, {"textDocument": {"uri": use_uri}, "position": {"line": line, "character": character}}, message_id)


send("initialize", {"capabilities": {}}, 1)
send("initialized", {})
opened(math_uri, source)
opened(use_uri, application)
call_at = application.splitlines()[2].index("lib.twice") + 4
at(2, call_at, "textDocument/hover", 2)
at(2, call_at, "textDocument/definition", 3)
at(1, 16, "textDocument/hover", 4)
send("textDocument/documentSymbol", {"textDocument": {"uri": math_uri}}, 7)
change(math_uri, 2, source.replace("return x + x", "return ?finish"))
change(math_uri, 3, source)
change(math_uri, 2, source.replace("return x + x", "return 1"))
change(math_uri, 4, source + "fn wrong(x: Int) -> Int effects {} ensures result == x; { return x + 1; }")
change(math_uri, 5, source)
scratch_text = (
    "module scratch layer app;\r\n"
    "fn draft() -> Int effects {} ensures result == 0; {\r\n"
    "\treturn ?later;  \r\n"
    " }\r\n"
)
opened(scratch_uri, scratch_text)
send("textDocument/formatting", {"textDocument": {"uri": scratch_uri}, "options": {"tabSize": 4, "insertSpaces": True}}, 6)
send("textDocument/didClose", {"textDocument": {"uri": scratch_uri}})
change(math_uri, 6, source + "enum Flag { On, Off }\r\n")
send("textDocument/documentSymbol", {"textDocument": {"uri": math_uri}}, 8)
change(math_uri, 7, source.replace("ensures result", "requires x >= 0; ensures result"))
change(math_uri, 8, source)
at(2, call_at, "textDocument/definition", 10)
same_length = source.replace("return x + x", "return x - x")
assert len(same_length.encode()) == len(source.encode())
change(math_uri, 9, same_length)
at(2, call_at, "textDocument/hover", 11)
change(math_uri, 10, source)
at(2, call_at, "textDocument/definition", 12)
send("textDocument/didClose", {"textDocument": {"uri": math_uri}})
single_uri = (root / "build" / "solo.amber").as_uri()
opened(single_uri, "module solo layer app;\r\nfn answer() -> Int effects {} ensures result == 42; { return 42; }\r\n")
send("textDocument/documentSymbol", {"textDocument": {"uri": single_uri}}, 9)
send("shutdown", message_id=5)
send("exit")

result = subprocess.run(sys.argv[1:] + ["lsp"], input=b"".join(messages), capture_output=True, env={**os.environ, "PATH": ""}, timeout=60)
if result.returncode != 0:
    raise AssertionError(result.stderr.decode())
frames = []
remaining = result.stdout
while remaining:
    header, remaining = remaining.split(b"\r\n\r\n", 1)
    size = int(header.removeprefix(b"Content-Length: "))
    frames.append(json.loads(remaining[:size]))
    remaining = remaining[size:]

responses = {frame["id"]: frame.get("result") for frame in frames if "id" in frame}
assert responses[1]["capabilities"]["positionEncoding"] == "utf-16"
assert responses[1]["capabilities"]["documentSymbolProvider"] is True
assert "fn lib.twice(x: Int) -> Int effects {}" in responses[2]["contents"]["value"], frames
assert "ensures" in responses[2]["contents"]["value"]
assert responses[3] == {
    "uri": math_uri,
    "range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 8}},
}, frames
assert responses[4] is None
assert responses[5] is None
assert responses[6] == [{
    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 4, "character": 0}},
    "newText": scratch_text.replace("\treturn ?later;  ", "    return ?later;").replace(" }", "}"),
}]
assert responses[7] == [{"name": "twice", "kind": 12, "location": responses[3]}], frames
assert responses[8] == responses[7] + [{
    "name": "Flag",
    "kind": 10,
    "location": {"uri": math_uri, "range": {"start": {"line": 2, "character": 5}, "end": {"line": 2, "character": 9}}},
}], frames
assert responses[9] == [{
    "name": "answer",
    "kind": 12,
    "location": {"uri": single_uri, "range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 9}}},
}], frames
assert responses[10] == responses[3], frames
assert responses[11] is None, frames
assert responses[12] == responses[3], frames
diagnostics = [frame["params"] for frame in frames if frame.get("method") == "textDocument/publishDiagnostics"]
math_reports = [report for report in diagnostics if report["uri"] == math_uri]
failed, = [report for report in math_reports if report.get("version") == 2]
error, = failed["diagnostics"]
assert error["code"] == "E_HOLE" and "expected type: Int" in error["message"], failed
assert error["range"]["start"] == {"line": 1, "character": source.splitlines()[1].index("x + x; }")}
assert not [report for report in math_reports if report.get("version") == 3 and report["diagnostics"]]
mismatch, = [report for report in math_reports if report.get("version") == 4]
assert isinstance(mismatch["diagnostics"][0]["data"]["counterexample"]["a_x"], int)
caller_diagnostics = [report["diagnostics"] for report in diagnostics if report["uri"] == use_uri]
assert any("counterexample" in item.get("data", {}) for report in caller_diagnostics for item in report), diagnostics
assert caller_diagnostics[-1] == [], diagnostics
assert math_reports[-1] == {"uri": math_uri, "diagnostics": []}
assert math.read_bytes() == source.encode()
assert not scratch.exists()
scratch_reports = [report for report in diagnostics if report["uri"] == scratch_uri]
assert scratch_reports[0]["diagnostics"][0].get("code") == "E_HOLE", scratch_reports
assert scratch_reports[-1]["diagnostics"] == []
print("Amber LSP passed")
