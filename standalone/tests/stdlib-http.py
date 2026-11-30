import http.client
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def invoke(host, *arguments, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True,
                            env={**os.environ, "PATH": ""}, timeout=240)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def wire(value):
    try:
        return value.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": value.hex()}


def tag(name, *values):
    return {"tag": name, "values": list(values)}


def call(host, name, *values):
    args = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in values]
    return invoke(host, request=json.dumps({"function": f"probe.{name}", "args": args}).encode())


def check(host):
    def request(data, header_limit=1024, body_limit=1024):
        return call(host, "read_request", data, header_limit, body_limit)

    def response(data, method="GET", eof=False, header_limit=1024, body_limit=1024):
        return call(host, "read_response", data, method, eof, header_limit, body_limit)

    def accepted_request(method, target, fields, body, used):
        return tag("Ok", tag("Message", method, target, wire(fields), wire(body), used))

    def accepted_response(status, fields, body, used):
        return tag("Ok", tag("Message", status, wire(fields), wire(body), used))

    fields = b"Host: localhost\r\nConnection: close\r\nContent-Length: 0\r\n"
    message = b"GET /health HTTP/1.1\r\n" + fields + b"\r\n"
    assert call(host, "encode_and_read_request") == accepted_request(
        "GET", "/health", fields, b"", len(message))

    start = b"POST /items?q=1 HTTP/1.1\r\n"
    fields = b"hOsT: example.org\r\nContent-Length: 4\r\nX-Binary:\t\x80 \t\r\n"
    head = start + fields + b"\r\n"
    fixed = head + b"A\x00\xffZ"
    assert request(fixed + b"GET /next HTTP/1.1\r\nHost: example.org\r\n\r\n") == accepted_request(
        "POST", "/items?q=1", fields, b"A\x00\xffZ", len(fixed))
    assert request(fixed, header_limit=len(head), body_limit=4)["tag"] == "Ok"
    assert request(fixed, header_limit=len(head) - 1) == tag("Err", "HeaderLimit")
    assert request(fixed, body_limit=3) == tag("Err", "BodyLimit")
    for i in (0, 1, len(start) - 1, len(start), len(head) - 2, len(head) - 1, len(head), len(fixed) - 1):
        assert request(fixed[:i]) == tag("Err", "Incomplete"), i

    names = [(b"hOsT", b"example.org"), (b"Content-Length", b"4"), (b"X-Binary", b"\x80")]
    offset = 0
    for name, data in names:
        end = fields.index(b"\r\n", offset) + 2
        assert call(host, "header_at", fields, offset) == tag(
            "Some", tag("Header", wire(name), wire(data), end))
        offset = end
    assert call(host, "header_at", fields, offset) == "None"

    no_body_fields = b"Host: example.org\r\n"
    empty = b"GET / HTTP/1.1\r\n" + no_body_fields + b"\r\n"
    assert request(empty + b"pipelined", body_limit=0) == accepted_request(
        "GET", "/", no_body_fields, b"", len(empty))
    rejected = (
        b"GET / HTTP/1.1\nHost: example.org\n\n",
        b"GET / HTTP/1.1\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost:\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: one\r\nHOST: two\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost: one,two\r\n\r\n",
        b"GET / HTTP/1.1\r\nHost : one\r\n\r\n",
        b"GE(T / HTTP/1.1\r\nHost: one\r\n\r\n",
        b"GET /fragment#invalid HTTP/1.1\r\nHost: one\r\n\r\n",
        b"GET  / HTTP/1.1\r\nHost: one\r\n\r\n",
        b"GET / HTTP/1.0\r\nHost: one\r\n\r\n",
        start + no_body_fields + b"X-Name: a\r\n continuation\r\n\r\n",
        start + no_body_fields + b"X-Name: a\x00\r\n\r\n",
        start + no_body_fields + b"Content-Length: +4\r\n\r\n",
        start + no_body_fields + b"Content-Length: 4, 4\r\n\r\n",
        start + no_body_fields + b"Content-Length: 4\r\ncontent-length: 4\r\n\r\n",
        start + no_body_fields + b"Content-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n",
        start + no_body_fields + b"Transfer-Encoding: chunked\r\nContent-Length: 4\r\n\r\n",
        start + no_body_fields + b"Transfer-Encoding: chunked\r\ntransfer-encoding: chunked\r\n\r\n",
    )
    for candidate in rejected:
        assert request(candidate) == tag("Err", "Malformed"), candidate
    assert request(start + no_body_fields + b"Content-Length: " + b"9" * 100 + b"\r\n\r\n") == tag("Err", "BodyLimit")
    assert request(start + no_body_fields + b"Transfer-Encoding: gzip, chunked\r\n\r\n") == tag("Err", "UnsupportedCoding")

    fields = b"Host: example.org\r\nTransfer-Encoding: ChUnKeD\r\n"
    head = start + fields + b"\r\n"
    encoded = b'3 ; x = "one\\\"two" ; flag\r\nA\xffB\r\n2\r\n\x00Z\r\n00;last=yes\r\nX-Checksum: test\r\n\r\n'
    chunked = head + encoded
    assert request(chunked + b"next", body_limit=5) == accepted_request(
        "POST", "/items?q=1", fields, b"A\xffB\x00Z", len(chunked))
    assert request(chunked, body_limit=4) == tag("Err", "BodyLimit")
    for cut in (1, 8, 29, 30, 33, len(encoded) - 2, len(encoded) - 1):
        assert request(head + encoded[:cut]) == tag("Err", "Incomplete"), cut
    for bad_chunk in (
        b"G\r\n", b"1\r\nxZZ", b"1;=oops\r\nx\r\n",
        b'1;bad="unclosed\r\nx\r\n', b"0\r\nContent-Length: 0\r\n\r\n",
        b"0\r\nHost: extra\r\n\r\n", b"0\r\n invalid\r\n\r\n",
    ):
        assert request(head + bad_chunk) == tag("Err", "Malformed"), bad_chunk
    assert request(head + b"1;x=" + b"a" * 200, header_limit=100) == tag("Err", "HeaderLimit")
    assert request(head + b"0\r\nX-Trailer: " + b"x" * 200, header_limit=100) == tag("Err", "HeaderLimit")
    chunks = head + b"1\r\nx\r\n" * 128 + b"0\r\n\r\n"
    assert request(chunks, body_limit=128) == accepted_request(
        "POST", "/items?q=1", fields, b"x" * 128, len(chunks))

    class Socket:
        def __init__(self, data):
            self.data = data

        def makefile(self, _mode):
            return io.BytesIO(self.data)

    for header_fields, body_wire, body in (
        (b"Content-Length: 5\r\nX-Test: ok\r\n", b"b\x00\xffdy", b"b\x00\xffdy"),
        (b"Transfer-Encoding: chunked\r\n", encoded, b"A\xffB\x00Z"),
        (b"Connection: close\r\n", b"until close", b"until close"),
    ):
        data = b"HTTP/1.1 200 OK\r\n" + header_fields + b"\r\n" + body_wire
        reference = http.client.HTTPResponse(Socket(data))
        reference.begin()
        assert reference.status == 200 and reference.read() == body
        assert response(data, eof=True) == accepted_response(200, header_fields, body, len(data))
    close_fields = b"Connection: close\r\n"
    close_head = b"HTTP/1.1 200 OK\r\n" + close_fields + b"\r\n"
    assert response(close_head + b"until close") == tag("Err", "Incomplete")
    assert response(close_head + b"abc", body_limit=2) == tag("Err", "BodyLimit")
    assert response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort", eof=True) == tag("Err", "Malformed")
    assert response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n", eof=True) == tag("Err", "Malformed")
    assert response(b"HTTP/1.1 999 Bad\r\n\r\n") == tag("Err", "Malformed")

    for method, status, header_fields in (
        ("HEAD", 200, b"Content-Length: 999\r\n"),
        ("GET", 100, b""),
        ("GET", 101, b"Upgrade: websocket\r\n"),
        ("GET", 204, b""),
        ("GET", 304, b"Content-Length: 999\r\n"),
        ("CONNECT", 200, b""),
    ):
        head = f"HTTP/1.1 {status} \r\n".encode() + header_fields + b"\r\n"
        assert response(head + b"following octets", method=method, body_limit=0) == accepted_response(
            status, header_fields, b"", len(head))

    def rendered(result):
        assert result["tag"] == "Ok", result
        data, = result["values"]
        return data.encode() if isinstance(data, str) else bytes.fromhex(data["bytes"])

    body = b"binary:\xff\0"
    extra = b"Content-Type: application/octet-stream\r\n"
    length = f"Content-Length: {len(body)}\r\n".encode()
    data = rendered(call(host, "encode_request", "POST", "/upload", "example.org", extra, body))
    fields = b"Host: example.org\r\n" + extra + length
    assert data == b"POST /upload HTTP/1.1\r\n" + fields + b"\r\n" + body
    assert request(data) == accepted_request("POST", "/upload", fields, body, len(data))
    for header in (b"Host: duplicate\r\n", b"Content-Length: 0\r\n", b"Transfer-Encoding: chunked\r\n",
                   b"X-No-Line-End: test", b"\r\n"):
        assert call(host, "encode_request", "POST", "/", "example.org", header, body) == tag("Err", "Malformed")
    assert call(host, "encode_request", "POST", "/", b"example.org\r\nX: extra", extra, body) == tag("Err", "Malformed")
    assert call(host, "encode_request", "POST", "/bad target", "example.org", extra, body) == tag("Err", "Malformed")

    for method, status, offered, emitted, declared in (
        ("GET", 200, body, body, length),
        ("HEAD", 200, body, b"", length),
        ("GET", 204, b"", b"", b""),
        ("GET", 205, b"", b"", b"Content-Length: 0\r\n"),
        ("GET", 304, b"", b"", b""),
        ("CONNECT", 200, b"", b"", b""),
    ):
        data = rendered(call(host, "encode_response", status, method, extra, offered))
        assert data == f"HTTP/1.1 {status} \r\n".encode() + extra + declared + b"\r\n" + emitted
        reference = http.client.HTTPResponse(Socket(data), method=method)
        reference.begin()
        assert reference.status == status and reference.read() == emitted
        assert response(data, method=method, eof=True) == accepted_response(status, extra + declared, emitted, len(data))
    for method, status in (("GET", 99), ("GET", 204), ("GET", 205), ("GET", 304), ("CONNECT", 200)):
        assert call(host, "encode_response", status, method, extra, body) == tag("Err", "Malformed")
    assert call(host, "encode_response", 200, "GET", b"Content-Length: 0\r\n", body) == tag("Err", "Malformed")


source = """module probe layer app;

fn read_request(value: String, head: Int, body: Int) -> Result<http.Request, http.Error> effects {} {
  return http.read_request(value, head, body);
}

fn read_response(value: String, method: String, eof: Bool, head: Int, body: Int) -> Result<http.Response, http.Error> effects {} {
  return http.read_response(value, method, eof, head, body);
}

fn header_at(value: String, first: Int) -> Option<http.Field> effects {} {
  return http.header_at(value, first);
}

fn encode_request(method: String, target: String, host: String, fields: String, body: String) -> Result<String, http.Error> effects {} {
  return http.encode_request(method, target, host, fields, body);
}

fn encode_response(status: Int, method: String, fields: String, body: String) -> Result<String, http.Error> effects {} {
  return http.encode_response(status, method, fields, body);
}

fn encode_and_read_request() -> Result<http.Request, http.Error> effects {} {
  return match (http.encode_request("GET", "/health", "localhost", "Connection: close\\r\\n", "")) {
    Ok(data) => http.read_request(data, 256, 256),
    Err(error) => Result::<http.Request, http.Error>.Err(error),
  };
}
"""


amber, wasmtime, component, node = (str(Path(argument).resolve()) for argument in sys.argv[1:5])
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"

with tempfile.TemporaryDirectory(prefix="stdlib-http-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["http"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "http.proof"
    obligations = invoke([amber], "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations

    exe = work / ("http.exe" if windows else "http")
    preview = work / "http.component.wasm"
    browser = work / "http.wasm"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", preview)
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", "wasm32-browser", "-o", browser)
    for host in ([str(exe.resolve())], [wasmtime, "run", str(preview.resolve())],
                 [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]):
        check(host)

print(f"HTTP/1.1 framing and encoding passed on native, Preview 3 and browser AOT ({obligations} audited obligations)")
