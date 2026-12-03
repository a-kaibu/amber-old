import os
import subprocess
import sys
import tempfile
from pathlib import Path


amber, wasmtime, component = sys.argv[1:]
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
targets = (
    "x86_64-linux",
    "aarch64-linux",
    "x86_64-windows",
    "aarch64-windows",
    "aarch64-macos",
    "wasm32-wasip3",
    "wasm32-browser",
)
flags = [part for target in targets for part in ("--target", target)]
env = dict(os.environ, PATH="")


def build(host, source, path, *options):
    subprocess.run(
        [*host, "build", source, "--aot", *flags, "--out-dir", path, *options],
        env=env,
        check=True,
        timeout=30,
    )
    result = {item.name: item.read_bytes() for item in path.iterdir()}
    assert len(result) == len(targets), result.keys()
    return result


with tempfile.TemporaryDirectory(prefix="amber-object-test-", dir="build") as directory:
    project = Path(directory).relative_to(Path.cwd())
    source = project / "counter.amber"
    cache = project / "entries"
    flags_cached = ["--artifact-cache", cache]
    code = """module counter layer app;
fn retained(value: Int) -> Int effects {} requires true; {
    return if value > 0 { value + 9 } else { value - 11 };
}
fn edited(value: Int) -> Int effects {} {
    return if value > 0 { value + 3 } else { value - 5 };
}
fn main() -> Bool effects {} {
    return retained(2) == 11 && edited(2) > 0;
}
"""
    source.write_text(code, encoding="utf-8")
    original = build(native, source, project / "original", *flags_cached)
    assert original == build(wasi, source, project / "uncached-original")
    previous = set(cache.glob("*.object"))
    assert len(previous) == 11, sorted(previous)
    for entry in previous:
        os.utime(entry, (1, 1))

    source.write_text(code.replace("value + 3", "value + 7"), encoding="utf-8")
    changed = build(wasi, source, project / "changed", *flags_cached)
    assert all(original[name] != changed[name] for name in original)
    assert changed == build(native, source, project / "uncached-changed")
    updated = set(cache.glob("*.object")) - previous
    assert len(updated) == 3, sorted(updated)
    assert all(entry.stat().st_mtime == 1 for entry in previous)

    checked = min(updated)
    valid = checked.read_bytes()
    checked.write_bytes(min(previous).read_bytes())
    for output in cache.glob("*.artifact"):
        output.unlink()
    assert changed == build(native, source, project / "repaired", *flags_cached)
    assert checked.read_bytes() == valid

    missing_entry = project / "missing-entry.amber"
    missing_entry.write_text(
        "module compiler layer bootstrap;\nfn helper() -> Bool effects {} { return true; }\n",
        encoding="utf-8",
    )
    output = project / "invalid.wasm"
    result = subprocess.run(
        [*native, "build", missing_entry, "--target", "wasm32-wasip3", "--artifact-cache", cache,
         "--runtime-template", project / "missing-template", "-o", output],
        env=env, capture_output=True, timeout=30,
    )
    assert result.returncode != 0 and b"unknown function a_main" in result.stderr, result.stderr
    assert not output.exists()
