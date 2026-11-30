pub(super) const COMPILER_PREFIX: &[u8] = b"\0amber-compiler-image:v1\x1e\r\n";
pub(super) const APPLICATION_PREFIX: &[u8] = b"\0amber-application-slot:v1\x1e\r\n";
pub(super) const SUFFIX: &[u8] = b"\r\n\x1fend-amber-compiler-image\0";
pub(super) const CAPACITY: usize = 4 * 1024 * 1024;
pub(super) const UNLINKED_APPLICATION: &[u8] = b"amber-unlinked-application\n";

pub(super) const fn slot_size(prefix: &[u8]) -> usize {
    slot_size_for(prefix, CAPACITY)
}

pub(super) const fn slot_size_for(prefix: &[u8], capacity: usize) -> usize {
    prefix.len() + 4 + capacity + SUFFIX.len()
}

pub(super) const RUNTIMES: &[(&str, &str)] = &[
    ("x86_64-linux", "x86_64-linux"),
    ("aarch64-linux", "aarch64-linux"),
    ("aarch64-macos", "aarch64-macos"),
    ("x86_64-windows", "x86_64-windows.exe"),
    ("aarch64-windows", "aarch64-windows.exe"),
    ("wasm32-wasip3", "wasm32-wasip3.wasm"),
    ("wasm32-browser", "wasm32-browser.wasm"),
];
