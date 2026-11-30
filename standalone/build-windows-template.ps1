param(
    [Parameter(Mandatory)]
    [ValidateSet('x86_64-windows', 'aarch64-windows')]
    [string] $Target,
    [Parameter(Mandatory)]
    [string] $Output,
    [ValidateSet('msvc', 'gnullvm')]
    [string] $RustAbi = 'msvc',
    [switch] $CommandRuntime,
    [switch] $Compact
)

$ErrorActionPreference = 'Stop'
if ($CommandRuntime -and $Compact) {
    throw '-Compact requires a compiler template.'
}
$architecture = $Target.Split('-')[0]
$rustTarget = "$architecture-pc-windows-$RustAbi"
$cargoTargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else {
    Join-Path $PSScriptRoot 'target'
}
$features = 'compiler-runtime'
if ($Compact) { $features = 'compact-compiler' }
# Keep space for the additional executable section in the PE headers.
$rustFlags = @('-C', 'target-feature=+crt-static')
if ($RustAbi -eq 'gnullvm') {
    $rustFlags += @('-C', 'linker=rust-lld', '-C', 'link-arg=--undefined=amber_dispatch',
        '-C', 'link-arg=--file-alignment=4096')
} else {
    $rustFlags += @('-C', 'link-arg=/INCLUDE:amber_dispatch', '-C', 'link-arg=/FILEALIGN:4096')
}
if ($CommandRuntime) {
    $features = 'command-runtime'
    $rustFlags += @('-A', 'dead_code', '-A', 'unused_imports')
}
cargo rustc --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml') --locked --release `
    --target $rustTarget --target-dir $cargoTargetDir --features $features -- @rustFlags
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Copy-Item -LiteralPath (Join-Path $cargoTargetDir "$rustTarget/release/amber-standalone.exe") -Destination $Output
