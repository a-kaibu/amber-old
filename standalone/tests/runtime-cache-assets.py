import argparse
import json
import os
import pathlib
import shutil
import subprocess
import tempfile


parser = argparse.ArgumentParser()
parser.add_argument("executable", type=pathlib.Path)
parser.add_argument("--target")
arguments = parser.parse_args()

with tempfile.TemporaryDirectory(prefix="runtime-cache-", dir="build") as directory:
    work = pathlib.Path(directory).resolve()
    source = work / "bits.amber"
    source.write_text("""module cache_bits layer domain;
type Mask = Int where self >= 0 && self <= 18446744073709551615;
type Count = Int where self >= 0 && self <= 64;
extern go checked "math/bits" OnesCount64 fn bits(value: Mask as uint64) -> Count as int
    effects {Foreign} { ensures true; }
""")
    (work / "bits_test.amber").write_text(
        "test counts_zero effects {Foreign} { assert bits(0) == 0; }\n"
    )
    cache = work / "cache"
    env = {**os.environ, "PATH": ""}

    def check(executable, cached, passes):
        options = ["--cache", cache] if cached else []
        result = subprocess.run(
            [executable, "test", source, *options], env=env,
            capture_output=True, timeout=30,
        )
        assert (result.returncode == 0) == passes, (result.stdout, result.stderr)
        return json.loads(result.stdout)

    check(arguments.executable.resolve(), cached=True, passes=True)
    assert len(list(cache.glob("*.test"))) == 1

    compiler = work / "standalone"
    compiler.mkdir()
    for name in ("Cargo.toml", "Cargo.lock", "build.rs"):
        shutil.copyfile(pathlib.Path("standalone") / name, compiler / name)
    for name in ("src", "seed"):
        shutil.copytree(pathlib.Path("standalone") / name, compiler / name)
    shutil.copytree("stdlib", work / "stdlib")
    bits = compiler / "seed" / "portable_bits.ir"
    blob = json.loads(bits.read_bytes())
    [count] = [row for row in blob[3] if row[:2] == ["fn", "a_ones_count_64"]]
    count[4] = [["return", ["int", "1"]]]
    bits.write_text(json.dumps(blob, separators=(",", ":")) + "\n")
    target = work / "target"
    command = ["cargo", "build", "--manifest-path", compiler / "Cargo.toml",
               "--release", "--locked", "--offline"]
    if arguments.target:
        command.extend(["--target", arguments.target])
    subprocess.run(
        command,
        env={**os.environ, "CARGO_TARGET_DIR": str(target)}, check=True, timeout=240,
    )
    output = target / arguments.target if arguments.target else target
    name = "amber-standalone.exe" if os.name == "nt" else "amber-standalone"
    executable = output / "release" / name
    failed = check(executable, cached=False, passes=False)
    assert check(executable, cached=True, passes=False) == failed
    assert len(list(cache.glob("*.test"))) == 2

print("Changed embedded runtime invalidates a cached successful test")
