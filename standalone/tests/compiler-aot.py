import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, linux_template, p3_template = sys.argv[1:5]
baseline = [amber]


def run(command, *arguments, data=None, error=None):
    response = subprocess.run(
        [*command, *map(str, arguments)], input=data, capture_output=True,
        timeout=180, env={**os.environ, "PATH": ""},
    )
    if error:
        assert response.returncode != 0 and error.encode() in response.stderr, response
    else:
        assert response.returncode == 0, response
    return response.stdout


with tempfile.TemporaryDirectory(prefix="compiler-aot-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    source = work / "compiler.amber"
    run(baseline, "assemble", "compiler", source)
    native = [work / "amber"]
    wasi = [wasmtime, "run", "--dir", ".", work / "amber.wasm"]
    templates = ((linux_template, native[-1]), (p3_template, wasi[-1]))
    ir = Path("standalone/seed/compiler.ir").read_bytes()
    for template, output in templates:
        run(baseline, "link-compiler", source, template, output, "--aot")
        assert ir not in output.read_bytes()

    billing = Path("examples/billing")
    expected = run(baseline, "check", billing, "--json")
    assert json.loads(expected)["ok"]
    core, actual = work / "baseline-core.json", work / "aot-core.json"
    run(baseline, "emit-core", billing, core)
    proof, candidate = work / "baseline-proof.json", work / "aot-proof.json"
    run(baseline, "certify", billing, proof)
    for command in (native, wasi):
        assert run(command, "check", billing, "--json") == expected
        run(command, "emit-core", billing, actual)
        assert core.read_bytes() == actual.read_bytes()
        run(command, "certify", billing, candidate, "--cache", work / "proof-cache")
        assert candidate.read_bytes() == proof.read_bytes()
        result = json.loads(run(command, "audit", billing, candidate))
        assert result["certified"] > 0
        invalid = json.loads(candidate.read_bytes())
        invalid["obligations"][0]["query_hash"] = "0" * 64
        candidate.write_text(json.dumps(invalid))
        run(command, "audit", billing, candidate, error="E_CERTIFICATE_BINDING")

    for command in (native, wasi):
        for _, original in templates:
            next_compiler = work / "next"
            run(command, "link-compiler", source, original, next_compiler, "--aot")
            assert original.read_bytes() == next_compiler.read_bytes()

    native_bytes = native[-1].read_bytes()
    wasm_bytes = wasi[-1].read_bytes()
    trailer = b"\0amber-elf-template-v1\n"
    assert native_bytes.endswith(trailer)
    footer_length = len(trailer) + 4
    broken_elf = native_bytes[:-footer_length] + b"\0" * 4 + trailer
    name = b"amber-compiler-template-v1"
    journal = wasm_bytes.rindex(name) + len(name)
    assert wasm_bytes[journal:journal + 1] == b"{"
    broken_wasi = wasm_bytes[:journal] + b"?" + wasm_bytes[journal + 1:]
    for image, error in (
        (broken_elf, "invalid native template journal"),
        (broken_wasi, "invalid WASI compiler template journal"),
    ):
        bad_template, link_output = work / "broken", work / "unexpected"
        bad_template.write_bytes(image)
        run(baseline, "link-compiler", source, bad_template, link_output, "--aot", error=error)
        assert not link_output.exists()

    changed_source, receipt = work / "changed.amber", work / "receipt.ir"
    before = rb'return pair(ir_node("amber-ir-v1", join_comma(identity, declarations)), "\n");'
    after = before.replace(rb'"\n"', rb'"\n\n"')
    original = source.read_bytes()
    assert original.count(before) == 1
    changed_source.write_bytes(original.replace(before, after))
    for command, (_, target) in zip((native, wasi), templates):
        changed = work / ("changed-" + target.name)
        run(command, "link-compiler", changed_source, target, changed, "--aot")
        assert target.read_bytes() != changed.read_bytes()
        changed_command = [*command[:-1], changed]
        run(changed_command, "emit-ir", "examples/bootstrap/receipt.amber", receipt)
        assert receipt.read_bytes().endswith(b"\n\n")

    request = b'{"function":"adapter.count_flags","args":[18446744073709551615]}'
    for target in ("x86_64-linux", "wasm32-wasip3"):
        app, reference = work / ("billing-" + target), work / "baseline-app"
        options = ("--aot", "--entry", "adapter.count_flags", "--target", target)
        run(baseline, "build", billing, *options, "-o", reference)
        for command in (native, wasi):
            run(command, "build", billing, *options, "-o", app)
            assert reference.read_bytes() == app.read_bytes()
            if target == "x86_64-linux":
                app.chmod(0o755)
                assert run([app], data=request) == b"64\n"
            else:
                assert run([wasmtime, "run", app], data=request) == b"64\n"

print("Native and WASI Preview 3 AOT compiler CLIs matched checks, proofs, codegen and self-linking")
