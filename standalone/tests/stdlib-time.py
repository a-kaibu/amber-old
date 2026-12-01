import datetime as dt
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(path).resolve()) for path in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}
epoch = dt.datetime(1970, 1, 1, tzinfo=dt.timezone.utc)


def invoke(host, *args, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(
        command, input=request, capture_output=True, env=environment, timeout=180
    )
    assert result.returncode == 0, (host, args, result.stdout[:400], result.stderr[:400])
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *args):
    request = json.dumps({"function": "time." + name, "args": args}).encode()
    return invoke(host, request=request)


def tag(name, *values):
    return {"tag": name, "values": list(values)} if values else name


def instant(seconds, nanos=0):
    return tag("Unix", seconds, nanos)


def zone(minutes):
    return dt.timezone(dt.timedelta(minutes=minutes))


def check_roundtrip(host, local, nanos):
    utc = local.astimezone(dt.timezone.utc)
    elapsed = utc - epoch
    seconds = elapsed.days * 86400 + elapsed.seconds
    suffix = local.strftime("%z")
    suffix = suffix[:3] + ":" + suffix[3:]
    fraction = f".{nanos:09d}" if nanos else ""
    value = (
        f"{local.year:04d}-{local.month:02d}-{local.day:02d}T"
        f"{local.hour:02d}:{local.minute:02d}:{local.second:02d}{fraction}{suffix}"
    )
    utc_value = (
        f"{utc.year:04d}-{utc.month:02d}-{utc.day:02d}T"
        f"{utc.hour:02d}:{utc.minute:02d}:{utc.second:02d}{fraction.rstrip('0')}Z"
    )
    expected = instant(seconds, nanos)
    fields = (utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second, nanos)
    assert call(host, "parse_rfc3339", value) == tag("Some", expected), value
    assert call(host, "format_rfc3339", expected) == utc_value
    assert call(host, "from_utc", *fields) == tag("Some", expected)
    assert call(host, "to_utc", expected) == tag("Parts", *fields)
    assert call(host, "weekday", expected) == utc.isoweekday()


with tempfile.TemporaryDirectory(prefix="stdlib-time-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["time"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8"
    )
    (project / "probe.amber").write_text(
        "module probe layer app;\nfn leap(year: Int) -> Bool effects {} { return time.is_leap_year(year); }\n",
        encoding="utf-8",
    )
    certificate = work / "time.proof"
    cache = work / "proof-cache"
    proved = invoke(native, "certify", project, certificate, "--cache", cache)["proved"]
    assert proved > 0 and invoke(wasi, "audit", project, certificate)["certified"] == proved

    exe = work / ("clock.exe" if windows else "clock")
    p3 = work / "clock.component.wasm"
    browser = work / "clock.wasm"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", "wasm32-browser", "-o", browser)
    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(p3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    sample = "1970-01-01T00:29:59.000000001+00:30"
    ir = invoke(native, "run", project, "time.parse_rfc3339", "--args", json.dumps([sample]))
    assert ir["result"] == tag("Some", instant(-1, 1))
    first, last = instant(-62167219200), instant(253402300799, 999999999)
    fixtures = [
        (dt.datetime(1, 1, 1, tzinfo=dt.timezone.utc), 0),
        (dt.datetime(1600, 2, 29, 1, 2, 3, tzinfo=zone(-765)), 100000000),
        (dt.datetime(1900, 3, 1, 0, 0, 0, tzinfo=zone(330)), 1),
        (dt.datetime(1970, 1, 1, 0, 0, 0, tzinfo=zone(1)), 0),
        (dt.datetime(2000, 2, 29, 23, 59, 59, tzinfo=zone(-1)), 987654321),
        (dt.datetime(9999, 12, 31, 23, 59, 59, tzinfo=dt.timezone.utc), 999999999),
    ]
    rng = random.Random(3339)
    for _ in range(12):
        local = dt.datetime(2, 1, 1, tzinfo=zone(rng.randrange(-1439, 1440))) + dt.timedelta(
            days=rng.randrange(3650000), seconds=rng.randrange(86400)
        )
        fixtures.append((local, rng.randrange(1000000000)))

    for host in hosts:
        assert call(host, "parse_rfc3339", sample) == ir["result"]
        for local, nanos in fixtures:
            check_roundtrip(host, local, nanos)
        assert call(host, "parse_rfc3339", "0000-01-01T00:00:00Z") == tag("Some", first)
        assert call(host, "format_rfc3339", first) == "0000-01-01T00:00:00Z"
        assert call(host, "parse_rfc3339", "0000-02-29T00:00:00Z") == tag("Some", instant(-62162121600))
        assert call(host, "parse_rfc3339", "1970-01-01t00:00:00.25z") == tag("Some", instant(0, 250000000))
        assert call(host, "parse_rfc3339", "1970-01-01T00:00:00.123456789" + "0" * 300 + "-00:00") == tag(
            "Some", instant(0, 123456789)
        )
        for invalid in (
            "", "1970-01-01", "1970-01-01 00:00:00Z", "1970-00-01T00:00:00Z",
            "1900-02-29T00:00:00Z", "2000-04-31T00:00:00Z", "2000-01-01T24:00:00Z",
            "2016-12-31T23:59:60Z", "2000-01-01T00:00:00.Z", "2000-01-01T00:00:00+24:00",
            "2000-01-01T00:00:00-12:60", "2000-01-01T00:00:00+00x00", "2000-01-01T00:00:00Z\0",
            "2000-01-01T00:00:00.0000000001Z", "0000-01-01T00:00:00+00:01",
            "9999-12-31T23:59:59-00:01", "20０0-01-01T00:00:00Z",
        ):
            assert call(host, "parse_rfc3339", invalid) == "None", invalid
        assert call(host, "from_unix", -62167219201, 0) == "None"
        assert call(host, "from_unix", 0, -1) == "None"
        assert call(host, "from_unix", 0, 1000000000) == "None"
        assert call(host, "from_utc", 2100, 2, 29, 0, 0, 0, 0) == "None"
        assert call(host, "add_nanoseconds", instant(0), -1) == tag("Some", instant(-1, 999999999))
        assert call(host, "add_nanoseconds", instant(-1, 999999999), 1) == tag("Some", instant(0))
        assert call(host, "add_nanoseconds", first, -1) == "None"
        assert call(host, "add_nanoseconds", last, 1) == "None"
        span = 315569519999999999999
        assert call(host, "elapsed_nanoseconds", first, last) == span
        assert call(host, "elapsed_nanoseconds", last, first) == -span
    print(f"Calendar and POSIX timestamps agree across three backends ({proved} audited obligations).")
