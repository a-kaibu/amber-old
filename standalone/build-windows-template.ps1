param(
    [Parameter(Mandatory)]
    [ValidateSet('x86_64-windows', 'aarch64-windows')]
    [string] $Target,
    [Parameter(Mandatory)]
    [string] $Output,
    [switch] $CommandRuntime
)

$ErrorActionPreference = 'Stop'
$architecture = $Target.Split('-')[0]
$rustTarget = "$architecture-pc-windows-msvc"
$cargoTargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else {
    Join-Path $PSScriptRoot 'target'
}
$features = 'compiler-runtime'
$rustFlags = @('-C', 'target-feature=+crt-static', '-C', 'link-arg=/INCLUDE:amber_dispatch')
# Keep space for the additional executable section in the PE headers.
$rustFlags += @('-C', 'link-arg=/FILEALIGN:4096')
if ($CommandRuntime) {
    $features = 'command-runtime'
    $rustFlags += @('-A', 'dead_code', '-A', 'unused_imports')
}
cargo rustc --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml') --locked --release `
    --target $rustTarget --target-dir $cargoTargetDir --features $features -- @rustFlags
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
Copy-Item -LiteralPath (Join-Path $cargoTargetDir "$rustTarget/release/amber-standalone.exe") -Destination $Output
