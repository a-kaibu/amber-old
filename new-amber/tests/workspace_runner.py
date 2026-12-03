import argparse
import json
from pathlib import Path
import platform
import re
import shutil
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from p0 import ROOT, cli, execute, sidecar
from p1_stream import compare, digest, frozen


FIXTURE = ROOT / "examples/workspace"


def packages(tool, prover, work, suite):
    if suite not in ("p1", "p2"):
        raise ValueError("unsupported workspace fixture")
    manifest = FIXTURE / f"{suite}.json"
    lock = FIXTURE / f"{suite}.contract-set.json"
    discovered = cli(tool, "test-plan", manifest)["detail"]
    names = {p["source"] for p in discovered["tests"]}
    assert names == {"stdlib/cases.note", "tests/trace-catalog.data"}
    for target, extension in (("x86-64-linux", "elf"), ("wasm32-core", "wasm")):
        artifact = work / f"up-stream.{extension}"
        layout = sidecar(artifact, ".layout.json")
        proof = sidecar(artifact, ".proof.json")
        cli(tool, "build", manifest, target, artifact)
        assert cli(tool, "verify", artifact, layout, lock, prover, proof)["proof"] == "verified"
    return manifest, lock


def compare_declared_tests(tool, node, manifest, work, lock):
    discovered = cli(tool, "test-plan", manifest)["detail"]
    assert {p["source"] for p in discovered["tests"]} == {"stdlib/cases.note", "tests/trace-catalog.data"}
    model = cli(tool, "test", manifest, work, lock)
    assert model["proof"] == "verified" and model["test"] == "passed"
    model = model["detail"]
    engines = {}
    for target, extension, runner in (("x86-64-linux", "elf", "linux-x86-64"),
                                       ("wasm32-core", "wasm", "node-webassembly")):
        if extension == "elf" and (not sys.platform.startswith("linux") or platform.machine() not in ("x86_64", "AMD64")):
            print("workspace x86-64 Linux execution not_run")
            continue
        artifact = work / f"up-stream.{extension}"
        layout = sidecar(artifact, ".layout.json")
        cases = {}
        for test in discovered["tests"]:
            path = manifest.parent / test["corpus"]
            assert digest(path) == test["corpus_digest"]
            fixture = json.loads(path.read_bytes())
            data = work / f"fixture-{extension}.json"
            if test["id"] == "copy.bytes64.v1":
                test_cases = [{
                    "input": "copy", "len": row["len"], "src": 101 if i % 2 else 65536 - row["len"],
                    "dst": 65536 - row["len"] if i % 2 else 203, "source": row["source"], "prior_output": row["output"],
                } for i, row in enumerate(fixture["cases"])]
                frozen(data, {"cases": test_cases})
                args = ([node, ROOT / "tests/wasm-runner.mjs", artifact, data] if extension == "wasm"
                        else [sys.executable, ROOT / "tests/linux-runner.py", artifact, layout, data])
                expected = [{"output": row["source"][:row["len"]] + row["output"][row["len"]:]} for row in fixture["cases"]]
                assert json.loads(execute(args)) == expected, test["name"]
                cases[test["name"]] = len(test_cases)
            elif test["id"] == "up.step.v1":
                operations = fixture["operations"]
                frozen(data, operations)
                reference = cli(tool, "oracle-up", data)["detail"]
                if extension == "wasm":
                    frozen(data, [dict(row, max_rows=str(row["max_rows"])) if row["op"] == "init" else row for row in operations])
                    args = [node, ROOT / "tests/up-stream-wasm.mjs", artifact, data]
                else:
                    frozen(data, {"operations": operations})
                    args = [sys.executable, ROOT / "tests/linux-runner.py", artifact, layout, data]
                compare(reference, json.loads(execute(args)), operations)
                cases[test["name"]] = len(operations)
            else:
                raise AssertionError(test)
        assert model["targets"][target]["cases"] == cases
        engines[target] = {
            "artifact": digest(artifact),
            "proof": digest(sidecar(artifact, ".proof.json")),
            "runner": runner,
            "environment": platform.platform() if extension == "elf" else execute([node, "--version"]).decode().strip(),
            "cases": cases,
        }
        print(f"{target}: declared workspace tests ran {sum(cases.values())} cases")
    if len(engines) == 2:
        frozen(work / "workspace-tests.engine.json", dict(model, schema="amber-workspace-engine-tests-v1", targets=engines))
    else:
        (work / "workspace-tests.engine.json").unlink(missing_ok=True)


def copy_fixture(work, case):
    path = work / case
    shutil.copytree(FIXTURE, path, dirs_exist_ok=True)
    return path


def append_change(path, before, after):
    text = path.read_text(encoding="utf-8")
    assert text.count(before) == 1
    path.write_bytes(text.replace(before, after).encode())


def workspace_regressions(tool, prover, root):
    rejected = {}

    def fail(path, diagnostic):
        value = cli(tool, "lock", path / "p2.json", code=1)
        assert diagnostic in value["diagnostic"]["message"], value
        rejected[path.name] = value["diagnostic"]

    scope = copy_fixture(root, "unexported-across-module")
    append_change(scope / "stream/native.amber", "pub(package) implementation x86-64-linux x86_up_step_sse2",
                  "implementation x86-64-linux x86_up_step_sse2")
    fail(scope, "not visible")

    scope = copy_fixture(root, "private-across-package")
    append_change(scope / "stdlib/copy.amber", "pub implementation x86-64-linux x86_copy",
                  "pub(package) implementation x86-64-linux x86_copy")
    fail(scope, "not visible")

    def alternative(path):
        manifest = path / "p2.json"
        package = json.loads(manifest.read_bytes())
        copy = next(s for s in package["targets"][0]["entries"] if s["role"] == "copy")
        copy["provider"] = "alternate::memory::vendor_copy"
        return manifest, package

    scope = copy_fixture(root, "same-module-name-across-packages")
    m, package = alternative(scope)
    append_change(scope / "vendor/copy.amber", "pub implementation", "implementation")
    append_change(scope / "vendor/copy.amber", "module memory", "module recipe")
    copy = next(e for e in package["targets"][0]["entries"] if e["role"] == "copy")
    copy["provider"] = "alternate::recipe::vendor_copy"
    frozen(m, package)
    fail(scope, "alternate::recipe::vendor_copy is not visible")

    scope = copy_fixture(root, "test-only-product-dependency")
    m, package = alternative(scope)
    product = package["packages"][0]
    product["dependencies"].remove("alternate")
    product["test_dependencies"].append("alternate")
    frozen(m, package)
    fail(scope, "product reference to test-only dependency")

    scope = copy_fixture(root, "nominal-contract-substitution")
    m, package = alternative(scope)
    append_change(scope / "vendor/copy.amber", "implements std-memory::memory::copy_bytes", "implements counterfeit")
    append_change(scope / "vendor/copy.amber", "module memory",
                  "module memory\n\npub contract counterfeit : copy.bytes64.v1 = copy-disjoint-0-to-64")
    frozen(m, package)
    fail(scope, "selected nominal contract")

    scope = copy_fixture(root, "bad-representation")
    append_change(scope / "stream/contracts.amber", "field total u64le 8", "field total u8 8")
    fail(scope, "representation differs")

    scope = copy_fixture(root, "unsupported-target-model")
    manifest = scope / "p2.json"
    package = json.loads(manifest.read_bytes())
    package["targets"][0]["model"] = "unknown-model"
    frozen(manifest, package)
    fail(scope, "unsupported model, ABI")

    scope = copy_fixture(root, "wasm-only-target")
    manifest = scope / "p2.json"
    package = json.loads(manifest.read_bytes())
    package["targets"] = [recipe for recipe in package["targets"] if recipe["target"] == "wasm32-core"]
    frozen(manifest, package)
    cli(tool, "lock", manifest)
    cli(tool, "check", manifest)
    cli(tool, "build", manifest, "wasm32-core", scope / "only.wasm")
    result = cli(tool, "build", manifest, "x86-64-linux", scope / "undeclared.elf", code=1)
    assert "not declared" in result["diagnostic"]["message"]

    scope = copy_fixture(root, "unknown-declaration")
    append_change(scope / "stream/recipe.amber", "module recipe", "module recipe\n\npri record Hidden {}")
    fail(scope, "unsupported workspace declaration")

    scope = copy_fixture(root, "pub-without-ffi-export")
    file = scope / "stream/recipe.amber"
    file.write_bytes(b"module recipe\n")
    cli(tool, "lock", scope / "p2.json")
    cli(tool, "check", scope / "p2.json")
    value = cli(tool, "build-lib", scope / "p2.json", "shared", scope / "unsupported.so", code=1)
    assert "explicit C export" in value["diagnostic"]["message"]
    rejected[scope.name] = value["diagnostic"]

    same_module = copy_fixture(root, "private-within-split-module")
    manifest = same_module / "p2.json"
    package = json.loads(manifest.read_bytes())
    second = same_module / "stream/split.extra"
    text = (same_module / "stream/native.amber").read_text()
    provider = re.search(r"pub\(package\) implementation x86-64-linux x86_up_requirements [^}]+}", text)[0]
    second.write_bytes(("module recipe\n\n" + provider.replace("pub(package) implementation", "implementation") + "\n").encode())
    package["targets"][0]["entries"] = [dict(s, provider="x86_up_requirements") if s["role"] == "up_requirements"
                                       else s for s in package["targets"][0]["entries"]]
    package["packages"][0]["sources"].append("stream/split.extra")
    frozen(manifest, package)
    cli(tool, "lock", manifest)
    cli(tool, "check", manifest)

    scope = copy_fixture(root, "explicit-alternate-provider")
    manifest, package = alternative(scope)
    frozen(manifest, package)
    seal = cli(tool, "lock", manifest)["detail"]["workspace"]
    old_approval = scope / "p2.contract-set.json"
    frozen(scope / "approved.json", dict(json.loads(old_approval.read_bytes()), workspace=seal))
    new_approval = scope / "approved.json"
    artifact = scope / "alternate.elf"
    cli(tool, "build", manifest, "x86-64-linux", artifact)
    layout = sidecar(artifact, ".layout.json")
    proof = sidecar(artifact, ".proof.json")
    rejects = cli(tool, "verify", artifact, layout, old_approval, prover, proof, code=1)
    assert "workspace lock differs" in rejects["diagnostic"]["message"]
    assert cli(tool, "verify", artifact, layout, new_approval, prover, proof)["proof"] == "verified"
    assert cli(tool, "audit", artifact, layout, new_approval, proof)["proof"] == "verified"

    append_change(scope / "vendor/copy.amber", "module memory", "module memory\n\n# reviewed comment-only edit")
    rejects = cli(tool, "build", manifest, "x86-64-linux", scope / "edited.elf", code=1)
    assert "workspace lock mismatch" in rejects["diagnostic"]["message"]
    cli(tool, "lock", manifest)
    edited = scope / "edited.elf"
    cli(tool, "build", manifest, "x86-64-linux", edited)
    assert digest(edited) == digest(artifact)
    rejects = cli(tool, "audit", edited, sidecar(edited, ".layout.json"), new_approval, proof, code=1)
    assert "workspace lock differs" in rejects["diagnostic"]["message"]
    rejected["stale-workspace-proof"] = rejects["diagnostic"]
    frozen(root / "workspace-negative-results.json", rejected)


def main():
    parser = argparse.ArgumentParser()
    for flag in ("tool", "prover", "node", "out"):
        parser.add_argument(f"--{flag}", required=True, type=Path)
    parser.add_argument("--profile", choices=("p1", "p2"), default="p2")
    parser.add_argument("--regressions", action="store_true")
    args = parser.parse_args()
    tool, prover, node, work = (p.resolve() for p in (args.tool, args.prover, args.node, args.out))
    work.mkdir(parents=True, exist_ok=True)
    manifest, lock = packages(tool, prover, work, args.profile)
    compare_declared_tests(tool, node, manifest, work, lock)
    if args.regressions:
        workspace_regressions(tool, prover, work)


if __name__ == "__main__":
    main()
