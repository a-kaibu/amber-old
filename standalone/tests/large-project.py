import json
import os
import pathlib
import subprocess
import sys
import tempfile


def invoke(command, *args, success=True):
    result = subprocess.run(
        [*map(str, command), *map(str, args)],
        env={**os.environ, "PATH": ""},
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=180,
    )
    if (result.returncode == 0) != success:
        raise AssertionError((command, args, result.stdout, result.stderr))
    return result


native = [sys.argv[1]]
wasi = [sys.argv[2], "run", "--dir", ".", sys.argv[3]]
with tempfile.TemporaryDirectory(prefix="large-project-", dir="build") as temporary:
    workspace = pathlib.Path(temporary)
    if workspace.is_absolute():
        workspace = workspace.relative_to(pathlib.Path.cwd())
    project = workspace / "project"
    project.mkdir()
    layers = {
        "app": {"depends_on": ["domain"], "effects": []},
        "domain": {"depends_on": [], "effects": []},
    }
    (project / "policy.json").write_text(json.dumps({"layers": layers}), encoding="utf-8")
    for index in range(24):
        source = [f"module domain_{index:02} layer domain;"]
        for name in range(32):
            offset = 10000 + index * 100 + name
            source.append(
                f"fn add_{name:02}(value: Int) -> Int effects {{}}"
                f" ensures result == value + {offset};"
                f" {{ return value + {offset}; }}"
            )
        (project / f"domain-{index:02}.amber").write_text("\n".join(source), encoding="utf-8")

    (project / "start.amber").write_text(
        "module start layer app;\n"
        "fn main() -> Bool effects {} ensures result; {\n"
        "    return domain_00.add_31(1) == 10032 && domain_23.add_31(1) == 12332;\n"
        "}\n",
        encoding="utf-8",
    )
    (project / "start_test.amber").write_text(
        "test crosses_modules { assert main(); }\n", encoding="utf-8"
    )
    (project / "domain-03_test.amber").write_text(
        "test local_lookup { assert add_00(2) == 10302; }\n", encoding="utf-8"
    )
    size = sum(file.stat().st_size for file in project.glob("*.amber"))
    assert size > 65536, size

    invoke(native, "check", project)
    invoke(wasi, "check", project)
    approval = workspace / "approved"
    invoke(native, "snapshot", project, approval)
    invoke(wasi, "gate", project, approval)

    native_product = workspace / "native-built.wasm"
    wasi_product = workspace / "wasi-built.wasm"
    for command, product in [(native, native_product), (wasi, wasi_product)]:
        invoke(command, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", product)
    assert native_product.read_bytes() == wasi_product.read_bytes()
    invoke([sys.argv[2], "run"], native_product)

    last = project / "domain-23.amber"
    previous = last.read_text(encoding="utf-8")
    invalid = "\nfn bad() -> Int effects {} ensures result == 1; { return 0; }\n"
    last.write_text(previous + invalid, encoding="utf-8")
    native_error = invoke(native, "check", project, "--json", success=False).stdout
    wasi_error = invoke(wasi, "check", project, "--json", success=False).stdout
    assert native_error == wasi_error, (native_error, wasi_error)
    [failure] = json.loads(native_error)["diagnostics"]
    assert failure["byte"] > 65536, failure
    assert "domain_23.bad" in failure["message"], failure

    early = project / "domain-03.amber"
    initial = early.read_text(encoding="utf-8")
    early.write_text(initial + invalid, encoding="utf-8")
    native_error = invoke(native, "check", project, "--json", success=False).stdout
    wasi_error = invoke(wasi, "check", project, "--json", success=False).stdout
    assert native_error == wasi_error, (native_error, wasi_error)
    assert "domain_03.bad" in native_error, native_error
    early.write_text(initial, encoding="utf-8")

    last.write_text(previous + "\n//" + "x" * (1024 * 1024) + "\n", encoding="utf-8")
    invoke(native, "check", project)
    invoke(wasi, "check", project)

    last.write_text(previous + "\n//" + "x" * (4 * 1024 * 1024), encoding="utf-8")
    for host in (native, wasi):
        oversized = invoke(host, "check", project, "--json", success=False)
        assert "project source exceeds 4194304 bytes" in oversized.stdout, oversized.stdout

print(f"Amber built a {size:,}-byte project and checked both sides of the 4 MiB source limit on native and WASI Preview 3")
