import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component = sys.argv[1:4]
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]


def run(command, *options, data=None, error=None):
    result = subprocess.run(
        [*command, *map(str, options)],
        input=data, capture_output=True, timeout=90, env={**os.environ, "PATH": ""},
    )
    if error:
        assert result.returncode != 0 and error.encode() in result.stderr and not result.stdout, result
    else:
        assert result.returncode == 0, result
    return result.stdout


def build(work, arguments):
    paths = [work / "native", work / "preview3.wasm"]
    for path, target in zip(paths, ("x86_64-linux", "wasm32-wasip3")):
        alternate = work / "cross"
        flags = ("--aot", "--target", target)
        run(native, *arguments(path), *flags)
        run(wasi, *arguments(alternate), *flags)
        assert path.read_bytes() == alternate.read_bytes()
        assert b"amber-application-v1" not in path.read_bytes()
    return ([paths[0]], [wasmtime, "run", paths[1]])


with tempfile.TemporaryDirectory(prefix="byte-command-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    source, image = work / "bytes.amber", work / "bytes.ir"
    source.write_text("""module bytes layer bootstrap;
struct Parts { prefix: String, suffix: String }

fn split(input: String, at: Int) -> Parts effects {} {
    return new Parts(text.slice(input, 0, at), text.slice(input, at, text.length(input)));
}

fn doubles(input: String) -> Parts effects {} {
    let value = text.concat(input, input);
    return new Parts(value, value);
}

fn repeat(value: String, count: Int) -> String effects {} {
    if count == 0 { return value; }
    return repeat(text.concat(value, value), count - 1);
}

fn main(input: String) -> String effects {} {
    if text.length(input) < 2 { return text.fail("two input bytes are required"); }
    let fields = split(input, 2);
    let candidate = text.concat(fields.prefix, fields.suffix);
    if text.byte(fields.prefix, 0) == 0 && text.byte(fields.suffix, -1) == -1 && input == candidate {
        let pair = doubles(fields.suffix);
        let wide = 18446744073709551615 * text.byte(fields.prefix, 1);
        return text.concat(text.quote(fields.prefix), text.concat(num.format(wide), repeat(pair.suffix, 2)));
    }
    return text.concat(fields.suffix, fields.prefix);
}
""")
    run(native, "emit-ir", source, image)
    commands = build(work, lambda path: ("build", source, "-o", path))
    for data in (b"abcdefgh", b"\0\xff\xc5\x01ABC", bytes(range(256))):
        expected = run(native, "run-ir", image, data=data)
        for command in commands:
            assert run(command, data=data) == expected
    for command in commands:
        run(command, data=b"x", error="two input bytes are required")

    source.write_text("""module compiler layer bootstrap;
fn main(query: String) -> String effects {} {
    return text.solve(query);
}
""")
    commands = build(work, lambda path: ("build", source, "-o", path))
    query = b"(declare-const x Int)\n(assert (and (> x 2) (< x 2)))\n(check-sat)\n"
    for command in commands:
        assert run(command, data=query) == b"unsat\n"

    run(native, "assemble", "compiler", source)
    expected = Path("standalone/seed/compiler.ir").read_bytes()
    compiler_source = source.read_bytes()
    commands = build(work, lambda path: ("self-compile", source, path))
    for command in commands:
        assert run(command, data=compiler_source) == expected
        assert run(command, data=b"\xef\xbb\xbf" + compiler_source) == expected
        run(command, data=b"\xff", error="Amber source is not UTF-8")
        run(command, data=b"bad source", error='expected "module"')

print("AOT bootstrap compilers reproduced the seed on Linux and WASI Preview 3")
