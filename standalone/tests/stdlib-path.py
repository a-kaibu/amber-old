import json
import os
import posixpath
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module, node = (str(Path(path).resolve()) for path in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
target, suffix = ("x86_64-windows", ".exe") if sys.platform == "win32" else ("x86_64-linux", ".elf")
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=120)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def call(host, function, *args):
    request = json.dumps({"function": function, "args": args}).encode()
    return invoke(host, request=request)


def wire(value):
    try:
        return value.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": value.hex()}


def clean(value):
    normal = posixpath.normpath(value)
    return b"/" + normal.lstrip(b"/") if normal.startswith(b"//") else normal


def option(index):
    return "None" if index == -1 else {"tag": "Some", "values": [index]}


def unc(prefix):
    return {"tag": "UNC", "values": [len(prefix.encode("utf-8"))]}


windows_paths = (
    ("", "Relative", ".", False),
    (r"a/../C:b", "Relative", r".\C:b", False),
    (r"a\..\D:/b", "Relative", r".\D:\b", False),
    ("d:", "DriveRelative", "d:.", False),
    (r"C:a\..\..\b", "DriveRelative", r"C:..\b", False),
    ("c:/a/../../log", "DriveAbsolute", r"c:\log", True),
    (r"c:\..\..", "DriveAbsolute", "c:\\", True),
    (r"\a\..\..\log", "CurrentDrive", r"\log", False),
    ("/", "CurrentDrive", "\\", False),
    (r"\\server\share\a\..\..\b", unc(r"\\server\share"), r"\\server\share\b", True),
    (r"\\server\share\..\..", unc(r"\\server\share"), r"\\server\share", True),
    ("//雪/share/a/..", unc("//雪/share"), r"\\雪\share", True),
    (r"\\?\C:\a\..\b", "Device", r"\\?\C:\a\..\b", True),
    (r"\\?\UNC\server\share\a\..", "Device", r"\\?\UNC\server\share\a\..", True),
    (r"\\.\pipe\name", "Device", r"\\.\pipe\name", True),
    ("//?/C:/a", "Invalid", None, False),
    ("\\\\?\\", "Invalid", None, False),
    (r"\\server", "Invalid", None, False),
    ("\\\\server\\", "Invalid", None, False),
    (r"\\server\\share", "Invalid", None, False),
)


with tempfile.TemporaryDirectory(prefix="stdlib-path-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = project / "policy.json"
    config = {
        "stdlib": ["winpath"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }
    policy.write_text(json.dumps(config), encoding="utf-8")
    (project / "probe.amber").write_text("""module probe layer app;
fn reconstruct(value: String) -> Bool effects {}
  ensures result == true;
{
  return match (path.split(value)) {
    Both(directory, name) => directory + name == value,
  };
}
""", encoding="utf-8")
    proof = work / "certificate.json"
    cache = work / "proof-cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0
    assert invoke(wasi, "audit", project, proof)["certified"] == obligations

    config["stdlib"].extend(("path", "strings"))
    policy.write_text(json.dumps(config), encoding="utf-8")
    assert invoke(native, "audit", project, proof)["certified"] == obligations

    exe = work / f"paths{suffix}"
    component = work / "paths.component.wasm"
    browser = work / "paths.wasm"
    for compiler, kind, output in (
        (native, target, exe),
        (wasi, "wasm32-wasip3", component),
        (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--cache", cache, "--aot", "--target", kind, "-o", output)
    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(component.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    paths = (b"", b"/", b"///", b".", b"../..", b"//a///b/./../",
             b"/../../x", b"../../x/../y/../..", b"a/..//b", b"a.ext/f", b".hidden",
             b"/a/file.tar.gz", b"/a/file.tar.gz/", b"dir/file.", b"C:\\dir\\file.txt",
             "雪/./😀/../月\u0301.txt".encode("utf-8"), b"/\xff/./\x00.tar")
    for host in hosts:
        for value in paths:
            argument = wire(value)
            expected = clean(value)
            assert call(host, "path.clean", argument) == wire(expected)
            assert call(host, "path.clean", wire(expected)) == wire(expected)
            assert call(host, "path.is_absolute", argument) is value.startswith(b"/")
            parent, sep, final = value.rpartition(b"/")
            assert call(host, "path.split", argument) == {"tag": "Both", "values": [wire(parent + sep), wire(final)]}
            assert call(host, "path.dir", argument) == wire(clean(parent + sep))
            trimmed = value.rstrip(b"/")
            base = trimmed.rpartition(b"/")[2] if trimmed else (b"/" if value else b".")
            assert call(host, "path.base", argument) == wire(base)
            dot = final.rfind(b".")
            assert call(host, "path.extension", argument) == wire(final[dot:] if dot >= 0 else b"")
        assert call(host, "probe.reconstruct", "/雪//月") is True
        assert call(host, "probe.reconstruct", {"bytes": "2f00ffff"}) is True
        for left, right, expected in (("", "", ""), ("", "/雪", "/雪"), ("/a", "", "/a"),
                                      ("/a//", "../b", "/b"), ("a", "/b", "a/b"), ("..", "../c", "../../c")):
            assert call(host, "path.join", left, right) == expected
        assert call(host, "path.clean", "/a" * 4096 + "/..") == "/a" * 4095
        assert call(host, "path.base", "x" + "/" * 8192) == "x"
        assert call(host, "path.clean", "a/" + "../" * 4096) == "/".join([".."] * 4095)

        raw = b"\x00//\xc3\xa9/\xff"
        argument = wire(raw)
        for needle, offset in ((0, 0), (0, 1), (47, 0), (47, 3), (47, 6), (47, len(raw)),
                               (195, 1), (255, len(raw)), (255, 6)):
            byte = bytes([needle])
            assert call(host, "strings.find_byte", argument, needle, offset) == option(raw.find(byte, offset))
            assert call(host, "strings.rfind_byte", argument, needle, offset) == option(raw.rfind(byte, 0, offset))
        for offset in (-1, len(raw) + 1, 2**80):
            assert call(host, "strings.find_byte", argument, 47, offset) == "None"
            assert call(host, "strings.rfind_byte", argument, 47, offset) == "None"
        assert call(host, "strings.find_byte", "a" * 32768 + "/", 47, 0) == option(32768)
        assert call(host, "strings.rfind_byte", "/" + "a" * 32768, 47, 32769) == option(0)

        for value, root, expected, absolute in windows_paths:
            assert call(host, "winpath.root", value) == root
            assert call(host, "winpath.is_absolute", value) is absolute
            normalized = "None" if expected is None else {"tag": "Some", "values": [expected]}
            assert call(host, "winpath.clean", value) == normalized
            if expected is not None:
                assert call(host, "winpath.clean", expected) == normalized
                assert call(host, "winpath.root", expected) == root
        deep = "C:/" + "a\\" * 4096 + ".."
        assert call(host, "winpath.clean", deep) == {"tag": "Some", "values": ["C:\\" + "\\".join(["a"] * 4095)]}

print("Slash and Windows paths and byte searches agree on native, Preview 3 and browser AOT")
