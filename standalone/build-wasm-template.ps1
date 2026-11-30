param(
    [Parameter(Mandatory)]
    [ValidateSet('wasm32-wasip3', 'wasm32-browser')]
    [string] $Target,
    [Parameter(Mandatory)]
    [string] $Output,
    [switch] $CommandRuntime,
    [switch] $Network,
    [switch] $Compact
)

$ErrorActionPreference = 'Stop'
if ($CommandRuntime -and $Compact) {
    throw '-Compact requires a compiler template.'
}
if ($Network -and (!$CommandRuntime -or $Target -ne 'wasm32-wasip3')) {
    throw '-Network requires the wasm32-wasip3 command runtime.'
}
$cargoTargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else {
    Join-Path $PSScriptRoot 'target'
}
$browser = $Target -eq 'wasm32-browser'
$rustTarget = if ($browser) { 'wasm32-unknown-unknown' } else { $Target }
$features = if ($Network) {
    'wasi-command-network'
} elseif ($CommandRuntime) {
    if ($browser) { 'command-runtime,browser' } else { 'wasi-command-runtime' }
} else {
    $compilerFeature = if ($Compact) { 'compact-compiler' } else { 'compiler-runtime' }
    if ($browser) { "$compilerFeature,browser" } else { $compilerFeature }
}
$stub = $null
try {
    $flags = @()
    if (!$browser -or $CommandRuntime) {
        $stub = (New-TemporaryFile).FullName
        $source = Join-Path $PSScriptRoot 'src/ir/aot/wasi_command/stub.rs'
        rustc --target $rustTarget --edition 2024 --crate-type lib --emit=obj -O $source -o $stub
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        $flags = @('--', '-C', "link-arg=$stub", '-C', 'link-arg=--export=amber_metadata',
            '-C', 'link-arg=--export=amber_invoke', '-C', 'link-arg=--export=amber_command_effect')
        if ($CommandRuntime) { $flags += @('-A', 'dead_code', '-A', 'unused_imports') }
    }
    cargo rustc --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml') --locked --release `
        --target $rustTarget --target-dir $cargoTargetDir --features $features @flags
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item -LiteralPath (Join-Path $cargoTargetDir "$rustTarget/release/amber-standalone.wasm") -Destination $Output
} finally {
    if ($stub) { Remove-Item -LiteralPath $stub -ErrorAction SilentlyContinue }
}
