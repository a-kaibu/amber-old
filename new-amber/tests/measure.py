import argparse
import csv
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from p0 import ROOT, cases as p0_cases, oracle as p0_oracle, sidecar
from p1_stream import CORPUS, compare, digest, frozen, operations, partition_pairs
from workspace_runner import FIXTURE


def observe(argv, *, request=None, expected=0, limit=90, path=False):
    with tempfile.TemporaryFile() as stdin, tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        if request is not None:
            stdin.write(request)
            stdin.seek(0)
        started = time.perf_counter()
        process = subprocess.Popen(
            [str(arg) for arg in argv], stdin=stdin, stdout=out, stderr=err,
            env=os.environ if path else {**os.environ, "PATH": ""},
        )
        watchdog = threading.Timer(limit, process.kill)
        watchdog.start()
        try:
            _, status, limits = os.wait4(process.pid, 0)
            process.returncode = os.waitstatus_to_exitcode(status)
        finally:
            watchdog.cancel()
            watchdog.join()
        elapsed = (time.perf_counter() - started) * 1000
        out.seek(0)
        data = out.read()
        if process.returncode != expected:
            err.seek(0)
            raise AssertionError((argv, process.returncode, data[:1000], err.read()))
        return data, {"wall_ms": elapsed, "peak_rss_kib": limits.ru_maxrss}


def cli(tool, *args):
    data, sample = observe([tool, *args])
    report = json.loads(data)
    return report, sample


def annotated(reply, sample):
    return {"result": reply["detail"], **sample}


def pipelines(tool, prover, node, work):
    runs = {}
    p0_lock = ROOT / "examples/contract-set.json"
    p0_source = ROOT / "examples/p0.amber"
    for label, source, lock in [
        ("p0", p0_source, p0_lock),
        ("p1", FIXTURE / "p1.json", FIXTURE / "p1.contract-set.json"),
        ("p2", FIXTURE / "p2.json", FIXTURE / "p2.contract-set.json"),
    ]:
        directory = work / label
        directory.mkdir(exist_ok=True)
        p0 = label == "p0"
        model_input = directory / "operations.json"
        native_input = directory / "native.json"
        wasm_input = directory / "wasm.json"
        if p0:
            rows = list(p0_cases())
            frozen(native_input, {"cases": rows})
            frozen(wasm_input, {"cases": rows})
            reference = [p0_oracle(row) for row in rows]
        else:
            rows = list(operations(json.loads(CORPUS.read_bytes())))
            partition_pairs(rows)
            frozen(model_input, rows)
            reference = cli(tool, "oracle-up", model_input)[0]["detail"]
            frozen(native_input, {"operations": rows})
            frozen(wasm_input, [dict(row, max_rows=str(row["max_rows"])) if row["op"] == "init" else row for row in rows])
        measurements = {
            "cases": len(rows), "source": str(source.relative_to(ROOT)),
            "contract_digest": digest(lock), "check": [], "targets": {},
        }
        for _ in range(2):
            measurements["check"].append(annotated(*cli(tool, "check", source)))
        for target, extension in [("x86-64-linux", "elf"), ("wasm32-core", "wasm")]:
            artifact = directory / f"{'p0' if p0 else 'up-stream'}.{extension}"
            counter = {"build": [], "verify": [], "audit": [], "engine": [], "model": []}
            layout, proof = sidecar(artifact, ".layout.json"), sidecar(artifact, ".proof.json")
            for _ in range(2):
                counter["build"].append(annotated(*cli(tool, "build", source, target, artifact)))
                verified = cli(tool, "verify", artifact, layout, lock, prover, proof)
                assert verified[0]["proof"] == "verified"
                counter["verify"].append(annotated(*verified))
                counter["audit"].append(annotated(*cli(tool, "audit", artifact, layout, lock, proof)))
                if p0:
                    samples = []
                    started = time.perf_counter()
                    for row, want in zip(rows, reference, strict=True):
                        case = {key: value for key, value in row.items() if key not in ("src", "dst")}
                        if case["input"] == "add":
                            case.update(a=int(case["a"]), b=int(case["b"]))
                        frozen(model_input, case)
                        model, sample = cli(tool, "model", artifact, layout, lock, model_input)
                        assert model["detail"] == want
                        samples.append(sample)
                    counter["model"].append({"cases": len(samples),
                        "process_wall_total_ms": sum(sample["wall_ms"] for sample in samples),
                        "suite_wall_ms": (time.perf_counter() - started) * 1000,
                        "peak_rss_kib": max(sample["peak_rss_kib"] for sample in samples)})
                else:
                    model = cli(tool, "model-up", artifact, layout, lock, model_input)
                    assert len(model[0]["detail"]["observations"]) == len(rows)
                    counter["model"].append(dict(model[1], cases=len(rows)))
                if extension == "elf":
                    runner = [sys.executable, ROOT / "tests/linux-runner.py", artifact, layout, native_input]
                else:
                    runner_script = "wasm-runner.mjs" if p0 else "up-stream-wasm.mjs"
                    runner = [node, ROOT / "tests" / runner_script, artifact, wasm_input]
                trace, measured = observe(runner)
                trace = json.loads(trace)
                if p0:
                    assert trace == reference
                else:
                    compare(reference, trace, rows)
                if extension == "elf":
                    _, startup = observe([artifact], expected=1)
                    measured["startup"] = startup
                counter["engine"].append(measured)
            counter.update({"artifact": digest(artifact), "artifact_bytes": artifact.stat().st_size,
                            "proof_bytes": proof.stat().st_size})
            measurements["targets"][target] = counter
        runs[label] = measurements
    return runs


def cache(tool, prover, work, evidence):
    file = work / "p2/up-stream.elf"
    layout, proof = sidecar(file, ".layout.json"), sidecar(file, ".proof.json")
    lock = FIXTURE / "p2.contract-set.json"
    results = {}

    def attempt(name, artifact=file, layout_path=layout, approved=lock, path=proof, *, hit=False):
        response, sample = cli(tool, "verify", artifact, layout_path, approved, prover, path, "--reuse", "true")
        assert response["proof"] == "verified" and response["detail"]["cache_hit"] == hit
        results[name] = annotated(response, sample)

    attempt("same_final_bytes_and_policy", hit=True)
    original = proof.read_bytes()
    layout.write_bytes(layout.read_bytes() + b"\n")
    attempt("rewritten_layout")

    stale = json.loads(proof.read_bytes())
    stale["binding"]["model_release"] = "0" * 64
    frozen(proof, stale)
    attempt("changed_model_release")

    altered = work / "changed-workspace"
    shutil.copytree(FIXTURE, altered, dirs_exist_ok=True)
    source = altered / "stdlib/contracts.amber"
    source.write_bytes(source.read_bytes() + b"\n# dependency text changes the approved source identity\n")
    candidate = altered / "p2.json"
    seal = cli(tool, "lock", candidate)[0]["detail"]["workspace"]
    approved = altered / "approved.json"
    frozen(approved, dict(json.loads(lock.read_bytes()), workspace=seal))
    changed = altered / "up-stream.elf"
    cli(tool, "build", candidate, "x86-64-linux", changed)
    assert digest(changed) == digest(file)
    proof_changed = sidecar(changed, ".proof.json")
    proof_changed.write_bytes(original)
    attempt("dependency_update_with_same_machine_code", changed, sidecar(changed, ".layout.json"), approved, proof_changed)

    # Compare the same component placed by the external static linker. An
    # archive proof is presented first and must be replaced by the host proof.
    host = evidence / "static-client"
    path = work / "host-cache.proof.json"
    path.write_bytes(sidecar(evidence / "libamber_up.a", ".proof.json").read_bytes())
    attempt("external_link_placement", host, sidecar(host, ".layout.json"), lock, path)
    attempt("same_external_link_placement", host, sidecar(host, ".layout.json"), lock, path, hit=True)
    return results


def ffi(evidence):
    request = (evidence / "ffi-operations.bin").read_bytes()
    expected = (evidence / "expected.trace").read_bytes()
    shared = evidence / "libamber_up.so"
    results = {}
    for runner, command in [
        ("cpp", [evidence / "cpp-client", shared]),
        ("go", [evidence / "go-client", shared]),
        ("python", [sys.executable, ROOT / "ffi/python_client.py", shared]),
        ("static-link", [evidence / "static-client"]),
    ]:
        samples = []
        for _ in range(2):
            output, sample = observe(command, request=request)
            assert output == expected
            samples.append(sample)
        results[runner] = samples
    native_samples = []
    expected_trace = json.loads(sidecar(shared, ".native.trace.json").read_bytes())
    for _ in range(2):
        output, sample = observe([sys.executable, ROOT / "tests/linux-runner.py", shared,
                                  sidecar(shared, ".layout.json"), evidence / "ffi-native-operations.json"])
        assert json.loads(output) == expected_trace
        native_samples.append(sample)
    results["native-shared-guard-pages"] = native_samples
    return results


def loops(work, evidence, compiler):
    driver = work / "bench-client"
    observe([compiler, "-std=c++17", "-O2", ROOT / "ffi/bench_client.cpp", "-ldl", "-o", driver], path=True)
    command = [driver]
    for stage in ("p1", "p2"):
        artifact = work / stage / "up-stream.elf"
        entries = json.loads(sidecar(artifact, ".layout.json").read_bytes())["entries"]
        command.extend([artifact, entries["up_init"][0], entries["up_step"][0]])
    command.extend([evidence / "libamber_up.so", 80000])
    results = []
    for _ in range(2):
        data, sample = observe(command)
        rates = []
        for name, width, iterations, nanoseconds, digest_value in csv.reader(data.decode().splitlines()):
            rates.append({"name": name, "width": int(width), "iterations": int(iterations),
                          "elapsed_ns": int(nanoseconds), "ns_per_call_or_row": int(nanoseconds) / int(iterations),
                          "checksum": int(digest_value)})
        results.append(dict(sample, rows=rates))
    return results


def main():
    parser = argparse.ArgumentParser()
    for name in ("tool", "prover", "node", "cxx", "go", "rustc", "evidence", "out"):
        parser.add_argument(f"--{name}", type=Path, required=True)
    args = parser.parse_args()
    assert sys.platform.startswith("linux") and platform.machine() in ("x86_64", "AMD64")
    tool, prover, node, cxx, go, rustc, evidence, work = (
        p.resolve() for p in (args.tool, args.prover, args.node, args.cxx, args.go, args.rustc, args.evidence, args.out))
    work.mkdir(parents=True, exist_ok=True)
    cpu = next(line.partition(":")[2].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
               if line.startswith("model name"))
    versions = {"python": sys.version.splitlines()[0]}
    for name, command in {"rustc": [rustc, "--version"], "node": [node, "--version"],
                          "cxx": [cxx, "--version"], "go": [go, "version"]}.items():
        versions[name] = observe(command, path=True)[0].decode().splitlines()[0]
    pipeline = pipelines(tool, prover, node, work)
    for stage in pipeline.values():
        for target in stage["targets"].values():
            assert target["verify"][0]["result"]["phases"]["proof_generator"]["peak_heap_bytes"] > 0
    report = {
        "schema": "amber-machine-measurements-v1",
        "cpu": cpu,
        "os": platform.platform(),
        "versions": versions,
        "sample_order": ["first process", "repeat on same inputs"],
        "cold_cache_control": "no OS cache flush; process startup included",
        "memory": "phase peak is live Rust allocations; process peak is wait4 ru_maxrss in KiB",
        "pipelines": pipeline,
        "cache": cache(tool, prover, work, evidence),
        "ffi_clients": ffi(evidence),
        "component_loops": loops(work, evidence, cxx),
    }
    frozen(work / "report.json", report)
    print(work / "report.json")


if __name__ == "__main__":
    main()
