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
magic = bytes.fromhex("28b52ffd")


def invoke(host, *arguments, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=360)
    assert result.returncode == 0, (command, result.returncode, result.stdout[:300], result.stderr[:300])
    return json.loads(result.stdout) if result.stdout else None


def wire(raw):
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": raw.hex()}


def tag(name, *values):
    return {"tag": name, "values": list(values)} if values else name


def call(host, function, data, *arguments):
    name = function if "." in function else "zstd." + function
    values = [wire(value) if isinstance(value, bytes) else value for value in (data, *arguments)]
    request = json.dumps({"function": name, "args": values}).encode()
    return invoke(host, request=request)


def reference(operation, data, checksum=False, level=3, dictionary=b""):
    code = (
        'const zlib = require("node:zlib"); '
        'const data = require("node:fs").readFileSync(0); '
        'const options = {}; '
        'if (process.argv[2] === "checked") options.params = {[zlib.constants.ZSTD_c_checksumFlag]: 1, '
        '  [zlib.constants.ZSTD_c_compressionLevel]: Number(process.argv[3])}; '
        'if (process.argv[4]) options.dictionary = Buffer.from(process.argv[4], "hex"); '
        'process.stdout.write(zlib[process.argv[1]](data, options));'
    )
    return subprocess.run([node, "-e", code, operation, "checked" if checksum else "plain", str(level), dictionary.hex()],
                          input=data, capture_output=True,
                          env=environment, check=True, timeout=30).stdout


def block(kind, size, payload=b"", last=True):
    return ((size << 3) | (kind << 1) | int(last)).to_bytes(3, "little") + payload


def single(size, blocks, flags=0):
    return magic + bytes((0x20 | flags, size)) + blocks


def skippable(code, payload):
    return bytes((code, 0x2A, 0x4D, 0x18)) + len(payload).to_bytes(4, "little") + payload


def blocks_offset(frame):
    flags = frame[4]
    content_width = (1 if flags & 32 else 0, 2, 4, 8)[flags >> 6]
    return 5 + int(not flags & 32) + (0, 1, 2, 4)[flags & 3] + content_width


def block_kinds(frame):
    cursor = blocks_offset(frame)
    while cursor < len(frame):
        word = int.from_bytes(frame[cursor:cursor + 3], "little")
        kind = (word >> 1) & 3
        yield kind
        cursor += 3 + (1 if kind == 1 else word >> 3)
        if word & 1:
            return


def single_block_sequence_count(frame):
    start = blocks_offset(frame)
    assert frame[start] & 7 == 5
    first = start + 3
    assert frame[first] & 3 == 0
    form = (frame[first] >> 2) & 3
    width = 1 if form in (0, 2) else 2 if form == 1 else 3
    literal_size = int.from_bytes(frame[first:first + width], "little") >> (3 if width == 1 else 4)
    return frame[first + width + literal_size]


def compressed_frames():
    rng = random.Random(25878)
    tokens = [rng.randbytes(rng.randrange(4, 27)) for _ in range(37)]
    many_sequences = b"".join(rng.choice(tokens) for _ in range(1000))
    frames = [
        (reference("zstdCompressSync", value, checksum=checksum), value)
        for value, checksum in (
            (b"abc" * 100, False),
            (b"Zstandard frame sequences \0" * 256, True),
            (many_sequences, True),
            (b"abc" * 50000, True),
        )
    ]
    # A raw block provides the history for two sequences using RLE tables.
    frames.append((bytes.fromhex("28b52ffd00001800006162633d00000002540002001a"), b"abcabcabc"))
    # RLE literals and all three RLE sequence tables in a compressed block.
    frames.append((bytes.fromhex("28b52ffd00004500001141025401020010"), b"A" * 8))
    # Three FSE-coded tables, including a zero-probability symbol before the offset code.
    frames.append((bytes.fromhex("28b52ffd00001800006162636500000001a8e003e007e003820f02"), b"abcabc"))
    rle_commands = b"\x00\x02\x54\x00\x02\x00\x1a"
    repeat_commands = b"\x00\x02\xfc\x1a"
    repeated = magic + b"\0\0" + block(0, 3, b"abc", last=False) + block(
        2, len(rle_commands), rle_commands, last=False
    ) + block(2, len(repeat_commands), repeat_commands)
    frames.append((repeated, b"abc" * 5))
    # Direct Huffman weights with one stream, a reused tree, and four streams.
    frames.extend((
        (bytes.fromhex("28b52ffd000055000042800184432010010d00"), bytes.fromhex("00010405")),
        (bytes.fromhex("28b52ffd000054000042800184432010010d00350000438000010d00"), bytes.fromhex("0001040500010405")),
        (bytes.fromhex("28b52ffd0000950000868003844320100100010001000715212300"), bytes.fromhex("0000010104000500")),
    ))
    # The reference encoder uses FSE-compressed weights and reuses the Huffman tree.
    varied = b"".join(b"x" * (17 + i % 53) + b"v" * (7 + i % 199) + bytes([i % 251]) for i in range(1000))
    frames.append((reference("zstdCompressSync", varied, checksum=True, level=1), varied))
    for frame, value in frames:
        assert reference("zstdDecompressSync", frame) == value
    return frames


def dictionary_frames():
    raw = random.Random(20261201).randbytes(4096)
    # A dictionary trained by libzstd from compile-log samples.
    trained = bytes.fromhex(
        "37a430ecfe8bd25e1710103d75000000000000f8ffffff6bdd7befbdb7e49f90a30600000047c2ad"
        "03000004c0c90300c0c70040aa140200000000000000a0430000008004e0010000d81d0004000000"
        "0000c450d30b000000000000000000000000000000010000000400000008000000616d65223a3030"
        "30372c2272616d65223a303131302c22726573756c74223a22322d7665726966696564227d7b2272"
        "6567696f6e223a223135222c22746172616d65223a303130312c22726573756c74223a22322d7665"
        "726966696564227d7b22726567696f6e223a2236222c2274616d65223a303038342c22726573756c"
        "74223a22302d7665726966696564227d7b22726567696f6e223a2235222c227461736b65223a3030"
        "37332c22726573756c74223a22312d7665726966696564227d7b22726567696f6e223a223130222c"
        "227461736b6d65223a303036372c22726573756c74223a22312d7665726966696564227d7b227265"
        "67696f6e223a2234222c227461736b6d65223a303034392c22726573756c74223a22312d76657269"
        "66696564227d7b22726567696f6e223a2232222c227461736b616d65223a303033382c2272657375"
        "6c74223a22322d7665726966696564227d7b22726567696f6e223a2237222c227461736d65223a30"
        "3033342c22726573756c74223a22312d7665726966696564227d7b2272656769"
    )
    trained_frame = bytes.fromhex(
        "28b52ffd23fe8bd25e9f9501000402223a22636f6d70696c6520416d626572206d6f64756c65222c"
        "2266720a31333305f040bda69edd809b24ee3d9014990e"
    )
    trained_data = bytes.fromhex(
        "7b22726567696f6e223a2235222c227461736b223a22636f6d70696c6520416d626572206d6f6475"
        "6c65222c226672616d65223a303033372c22726573756c74223a22312d7665726966696564227d0a"
        "7b22726567696f6e223a2235222c227461736b223a22636f6d70696c6520416d626572206d6f6475"
        "6c65222c226672616d65223a303133332c22726573756c74223a22312d7665726966696564227d"
    )
    reused_tree_frame = bytes.fromhex(
        "28b52ffd23fe8bd25e8095030003881b7fe5e3be071783d4384ab4adcddfa8b701e5a8b6e97d7662"
        "9fd1067e859d3ee0c93e698be63a0cc05d2081e650a41db07e869866782edb8daafa91f424622911"
        "38f6b1762203c0bb26861c79d8b646460167db9f2359af88acc4b44571d37c5555224c345125e121"
        "10e190fd542500"
    )
    reused_tree_data = bytes.fromhex(
        "59a332473435fc330cae51201cae39c2d7e635dec839364933b6923331df74223091dfc730928a51"
        "f3f468a1393531323c1ca9351e3138368239ac3031ddeb3430d71b373139343f958b6c1e11e40679"
        "30d5dea3cd31fb3037320f31300738d33221d3323037de38e9fa3031393b3137da30303555306e87"
        "281831303142b331"
    )
    small = b"0123456789abc"
    frame_header = magic + b"\0\0"
    raw_prefix = block(0, 1024, b"R" * 1024, last=False)
    at_window = bytes.fromhex("000154000a000404")
    beyond_window = bytes.fromhex("000154000a000504")
    expired = frame_header + raw_prefix + block(0, 1, b"R", last=False) + block(2, len(beyond_window), beyond_window)
    vectors = (
        (bytes.fromhex("28b52ffd204f450000000100cc7e140201"), raw, raw[23:102]),
        (trained_frame, trained, trained_data),
        (reused_tree_frame, trained, reused_tree_data),
        (bytes.fromhex("28b52ffd000018000078797a3d000000015400030408"), small, b"xyzbcxyzbc"),
        (frame_header + raw_prefix + block(2, len(at_window), at_window), small, b"R" * 1024 + b"cRR"),
    )
    for frame, dictionary, data in vectors:
        assert reference("zstdDecompressSync", frame, dictionary=dictionary) == data
    return vectors, expired, small


with tempfile.TemporaryDirectory(prefix="stdlib-zstd-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["zstd"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8"
    )
    (project / "probe.amber").write_text("""module probe layer app;
fn pack(value: String) -> String effects {}
  requires text.length(value) < 18446744073709551616;
{
  return zstd.compress(value);
}
""", encoding="utf-8")
    certificate = work / "zstd.proof"
    cache = work / "proof-cache"
    obligations = invoke(native, "certify", project, certificate, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, certificate)["certified"] == obligations

    exe = work / ("codec.exe" if windows else "codec")
    p3 = work / "codec.component.wasm"
    browser = work / "codec.wasm"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", "wasm32-browser", "-o", browser)
    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(p3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    letters = b"zstd reference compressed sequences " * 256
    compressed = reference("zstdCompressSync", letters)
    rle = single(4, block(1, 4, b"\xff"))
    binary = b"\x00\xff\x80"
    checked_binary = reference("zstdCompressSync", binary, checksum=True)
    checked_repeat = single(4, block(1, 4, b"\xff"), 4) + reference(
        "zstdCompressSync", b"\xff" * 4, checksum=True
    )[-4:]
    no_content_size = magic + b"\0\0" + block(0, 3, b"abc")
    many_blocks = single(1, block(0, 0, last=False) * 4096 + block(1, 1, b"z"))
    mixed_blocks = single(5, block(0, 3, b"abc", last=False) + block(1, 2, b"z"))
    advanced_frames = compressed_frames()
    dict_frames, expired_dictionary_frame, small_dictionary = dictionary_frames()
    trained_frame, trained_dictionary, trained_data = dict_frames[1]
    default_offsets = bytes.fromhex("010000000400000008000000")
    updated_offsets = bytes.fromhex("03000000070000000d000000")
    assert trained_dictionary.count(default_offsets) == 1
    custom_dictionary = trained_dictionary.replace(default_offsets, updated_offsets)
    custom_offsets_frame = bytes.fromhex("28b52ffd0300fe8bd25e4500000858015401000101")
    assert reference("zstdDecompressSync", custom_offsets_frame, dictionary=custom_dictionary) == b"XgiXg"
    rng = random.Random(20261205)
    far_prefix = rng.randbytes(65530)
    writer_cases = (
        (b"abcdefg" * 4096 + b"...suffix", [2]),
        (rng.randbytes(1536) + (b"needle-amber-compile..." * 90)[:1536], [2]),
        (far_prefix + far_prefix + b"suffix", [2]),
        (b"amber-zstd" * 28000, [2, 2, 2]),
        (rng.randbytes(131072), [0]),
        (b"\xff" * 131072, [1]),
    )
    repeated_regions = (
        (b"ab" * 100 + b"XYZ" * 90 + b"tail", 2),
        (b"uvwx" * 80 + b"\xfb" * 80 + b"qwerty" * 40 + b"\0end", 3),
        (b"".join(bytes([code]) * 80 for code in range(40)), 33),
    )
    ir_input, ir_sequences = repeated_regions[0]
    ir_result = invoke(native, "run", project, "zstd.compress_checksummed",
                       "--args", json.dumps([wire(ir_input)]))["result"]
    ir_frame = bytes.fromhex(ir_result["bytes"])
    assert single_block_sequence_count(ir_frame) == ir_sequences
    assert reference("zstdDecompressSync", ir_frame) == ir_input
    first_frame, first_data = advanced_frames[1]
    second_frame, second_data = advanced_frames[2]
    first_skip = skippable(0x50, b"before")
    middle_skip = skippable(0x5F, magic)
    empty_skip = skippable(0x56, b"")
    stream = first_skip + first_frame + middle_skip + empty_skip + second_frame + empty_skip
    stream_data = first_data + second_data
    unit = reference("zstdCompressSync", b"g", checksum=True)
    invalid_compressed = [magic + b"\0\0" + block(2, len(contents), contents) for contents in (
        b"\0\x02\xfc\x1a",  # Repeat mode without previous tables.
        b"\x18abc\0\0",  # Zero sequences with trailing data.
        b"\0\x01\x54\0\x02\0\0",  # Missing end marker in the backward bitstream.
    )]
    invalid_compressed.append(bytes.fromhex("28b52ffd0000350000438000010d00"))  # A missing previous Huffman tree.
    bad_jump = bytearray.fromhex("28b52ffd0000950000868003844320100100010001000715212300")
    bad_jump[16] = 255
    invalid_compressed.append(bytes(bad_jump))
    assert reference("zstdDecompressSync", many_blocks) == b"z"
    assert reference("zstdDecompressSync", mixed_blocks) == b"abczz"
    for host in hosts:
        # The seeded vector comes from the reference xxHash project's test-seed target.
        assert call(host, "xxhash.xxh64_seed", b"test1234", 1234) == 0x9D23D128B345C34D
        for data, expected in ((b"", 0xEF46DB3751D8E999), (b"abc", 0x44BC2CF5AD770999)):
            assert call(host, "xxhash.xxh64", data) == expected
        for data in (b"", binary, bytes(range(256)), b"\xff" * 4097, bytes(range(256)) * 16 + b"\xff"):
            frame = bytes.fromhex(call(host, "compress_checksummed", data)["bytes"])
            assert frame[4] & 4 and frame[-4:] == reference("zstdCompressSync", data, checksum=True)[-4:]
            assert reference("zstdDecompressSync", frame) == data
            assert call(host, "decompress", frame, len(data)) == tag("Ok", wire(data))
            tampered = frame[:-1] + bytes([frame[-1] ^ 1])
            assert call(host, "decompress", tampered, len(data)) == tag("Err", "ChecksumMismatch")
        for frame, value in advanced_frames:
            assert call(host, "decompress", frame, len(value)) == tag("Ok", wire(value))
            assert call(host, "decompress", frame, len(value) - 1) == tag("Err", "OutputLimit")
            if frame[4] & 4:
                tampered = frame[:-1] + bytes([frame[-1] ^ 1])
                assert call(host, "decompress", tampered, len(value)) == tag("Err", "ChecksumMismatch")
        for frame in invalid_compressed:
            assert call(host, "decompress", frame, 4096) == tag("Err", "Malformed")
        assert call(host, "decompress", stream, len(stream_data)) == tag("Ok", wire(stream_data))
        assert call(host, "decompress", stream, len(stream_data) - 1) == tag("Err", "OutputLimit")
        assert call(host, "decompress", first_skip + middle_skip + empty_skip, 0) == tag("Ok", "")
        assert call(host, "decompress", (empty_skip + unit) * 128, 128) == tag("Ok", "g" * 128)
        assert call(host, "decompress", stream + b"\0", len(stream_data)) == tag("Err", "Malformed")
        assert call(host, "decompress", first_frame + second_frame[:-1], len(stream_data)) == tag("Err", "Malformed")
        assert call(host, "decompress", first_frame + first_skip[:-1], len(stream_data)) == tag("Err", "Malformed")
        bad_checksum = second_frame[:-1] + bytes([second_frame[-1] ^ 1])
        for damaged in (bad_checksum + first_frame, first_frame + bad_checksum + empty_skip):
            assert call(host, "decompress", damaged, len(stream_data)) == tag("Err", "ChecksumMismatch")
        for frame, dictionary, value in dict_frames:
            assert call(host, "decompress_with_dictionary", frame, dictionary, len(value)) == tag("Ok", wire(value))
            assert call(host, "decompress_with_dictionary", frame, dictionary, len(value) - 1) == tag("Err", "OutputLimit")
        for value, expected_kinds in writer_cases:
            frame = bytes.fromhex(call(host, "compress_checksummed", value)["bytes"])
            assert list(block_kinds(frame)) == expected_kinds
            if expected_kinds != [0]:
                assert len(frame) < len(value)
            assert reference("zstdDecompressSync", frame) == value
            assert call(host, "decompress", frame, len(value)) == tag("Ok", wire(value))
        for value, count in repeated_regions:
            frame = bytes.fromhex(call(host, "compress_checksummed", value)["bytes"])
            assert single_block_sequence_count(frame) == count
            if value == ir_input:
                assert frame == ir_frame
            assert len(frame) < len(value) // 4
            assert reference("zstdDecompressSync", frame) == value
            assert call(host, "decompress", frame, len(value)) == tag("Ok", wire(value))
        assert call(host, "decompress_with_dictionary", expired_dictionary_frame, small_dictionary, 4096) == tag("Err", "Malformed")
        assert call(host, "decompress", trained_frame, len(trained_data)) == tag("Err", "Unsupported")
        assert call(host, "decompress_with_dictionary", custom_offsets_frame, custom_dictionary, 5) == tag("Ok", "XgiXg")
        wrong_id = trained_dictionary[:4] + bytes([trained_dictionary[4] ^ 1]) + trained_dictionary[5:]
        for wrong in (wrong_id, small_dictionary):
            assert call(host, "decompress_with_dictionary", trained_frame, wrong, len(trained_data)) == tag("Err", "DictionaryMismatch")
        for invalid in (b"1234567", trained_dictionary[:8]):
            assert call(host, "decompress_with_dictionary", trained_frame, invalid, len(trained_data)) == tag("Err", "InvalidDictionary")
        without_id = trained_frame[:4] + bytes([trained_frame[4] & 252]) + trained_frame[9:]
        assert call(host, "decompress_with_dictionary", without_id, trained_dictionary, len(trained_data)) == tag("Ok", wire(trained_data))
        raw_frame, raw_dictionary, raw_data = dict_frames[0]
        colliding_prefix = bytes.fromhex("37a430ec") + raw_dictionary[4:]
        assert call(host, "decompress_with_raw_dictionary", raw_frame, colliding_prefix, len(raw_data)) == tag("Ok", wire(raw_data))
        assert call(host, "decompress_with_raw_dictionary", raw_frame, b"1234567", len(raw_data)) == tag("Err", "InvalidDictionary")
        assert call(host, "decompress_with_dictionary", trained_frame + empty_skip + trained_frame, trained_dictionary,
                    2 * len(trained_data)) == tag("Ok", wire(trained_data * 2))
        assert call(host, "decompress_basic", checked_binary, 3) == tag("Ok", wire(binary))
        assert call(host, "decompress_basic", checked_repeat, 4) == tag("Ok", wire(b"\xff" * 4))
        assert call(host, "decompress_basic", checked_repeat, 3) == tag("Err", "OutputLimit")
        assert call(host, "decompress_basic", checked_binary[:-1], 3) == tag("Err", "Malformed")
        for data in (
            b"", b"z", b"\0\xff\x80", bytes(range(255)), bytes(range(256)),
            (b"xy" * 32895) + b"x", b"\xff" * 65792, b"ab" * 65536 + b"\x80",
        ):
            wire_frame = call(host, "compress", data)
            frame = bytes.fromhex(wire_frame["bytes"])
            assert reference("zstdDecompressSync", frame) == data
            assert call(host, "decompress", frame, len(data)) == tag("Ok", wire(data))
        assert call(host, "compress", b"\xff" * 4) == wire(rle)
        assert call(host, "decompress_basic", many_blocks, 1) == tag("Ok", "z")
        assert call(host, "decompress_basic", mixed_blocks, 5) == tag("Ok", "abczz")
        assert call(host, "decompress_basic", mixed_blocks, 4) == tag("Err", "OutputLimit")
        assert call(host, "decompress_basic", no_content_size, 3) == tag("Ok", "abc")
        assert call(host, "decompress_basic", rle, 3) == tag("Err", "OutputLimit")
        assert call(host, "decompress_basic", compressed, len(letters)) == tag("Err", "Unsupported")
        assert call(host, "decompress_basic", single(0, block(0, 0) + bytes(4), 4), 0) == tag("Err", "ChecksumMismatch")
        assert call(host, "decompress_basic", magic + b"\x21\x01\x00" + block(0, 0), 0) == tag("Err", "Unsupported")
        for malformed in (
            b"", rle[:-1], rle + b"\0", single(5, block(1, 4, b"a")), single(3, block(1, 4, b"a")),
            single(4, block(3, 4, b"abcd")), single(1, block(0, 1, b"a", last=False)),
            single(0, block(0, 0), 8), single(0, block(0, 131073)), single(2, block(0, 3, b"abc")),
            single(0, block(2, 1, b"a")),
        ):
            assert call(host, "decompress_basic", malformed, 1024) == tag("Err", "Malformed"), malformed.hex()
        header = call(host, "frame_header", compressed, 0)
        assert header["tag"] == "Some" and header["values"][0]["tag"] == "Standard"
        start, _, size, dictionary, _ = header["values"][0]["values"]
        assert size == tag("Some", len(letters)) and dictionary == 0
        assert call(host, "block_header", compressed, start)["values"][0]["tag"] == "Compressed"
        assert call(host, "block_header", b"x" + block(2, 1, b"c"), 1) == tag("Some", tag("Compressed", True, 4, 5))
        assert call(host, "block_header", block(1, 131072, b"z"), 0) == tag("Some", tag("Repeat", True, 3, 4, 131072))
        assert call(host, "block_header", block(0, 0, last=False), 0) == tag("Some", tag("Raw", False, 3, 3))
        assert call(host, "block_header", block(0, 1), 0) == "None"
        assert call(host, "block_header", block(3, 0), 0) == "None"
        assert call(host, "block_header", block(1, 131073, b"x"), 0) == "None"
        assert call(host, "frame_header", single(0, b"", 8), 0) == "None"
        assert call(host, "frame_header", single(0, b"", 16), 0) == tag("Some", tag("Standard", 6, 0, tag("Some", 0), 0, False))
        assert call(host, "frame_header", magic + b"\x25\xff\x01", 0) == tag("Some", tag("Standard", 7, 1, tag("Some", 1), 255, True))
        assert call(host, "frame_header", no_content_size, -1) == "None"
        assert call(host, "frame_header", no_content_size, 0) == tag("Some", tag("Standard", 6, 1024, "None", 0, False))
        for code in (0x50, 0x5F):
            skippable = bytes((code, 0x2A, 0x4D, 0x18, 1, 0, 0, 0, 0xFF))
            assert call(host, "frame_header", skippable[:-1], 0) == "None"
            assert call(host, "frame_header", b"x" + skippable, 1) == tag("Some", tag("Skippable", 10))
        for descriptor, size, width, stored in (
            (0x20, 255, 1, 255), (0x60, 65791, 2, 65535),
            (0xA0, 1 << 31, 4, 1 << 31), (0xE0, (1 << 64) - 1, 8, (1 << 64) - 1),
        ):
            header = magic + bytes((descriptor,)) + stored.to_bytes(width, "little")
            assert call(host, "frame_header", header[:-1], 0) == "None"
            assert call(host, "frame_header", header, 0) == tag("Some", tag("Standard", 5 + width, size, tag("Some", size), 0, False))

print(f"Zstandard frames agree with libzstd on native, Preview 3 and browser AOT ({obligations} audited obligations)")
