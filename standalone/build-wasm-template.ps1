param(
    [Parameter(Mandatory)]
    [ValidateSet('wasm32-wasip3', 'wasm32-browser')]
    [string] $Target,
    [Parameter(Mandatory)]
    [string] $Output
)

$ErrorActionPreference = 'Stop'
$cargoTargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else {
    Join-Path $PSScriptRoot 'target'
}
$rustTarget = $Target
$features = 'compiler-runtime'
$stub = $null
try {
    $flags = @()
    if ($Target -eq 'wasm32-wasip3') {
        $stub = (New-TemporaryFile).FullName
        $source = Join-Path $PSScriptRoot 'src/ir/aot/wasi_command/stub.rs'
        rustc --target $rustTarget --edition 2024 --crate-type lib --emit=obj -O $source -o $stub
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        $flags = @('--', '-C', "link-arg=$stub", '-C', 'link-arg=--export=amber_metadata',
            '-C', 'link-arg=--export=amber_invoke', '-C', 'link-arg=--export=amber_command_effect')
    } else {
        $rustTarget = 'wasm32-unknown-unknown'
        $features = 'compiler-runtime,browser'
    }
    cargo rustc --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml') --locked --release `
        --target $rustTarget --target-dir $cargoTargetDir --features $features @flags
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    Copy-Item -LiteralPath (Join-Path $cargoTargetDir "$rustTarget/release/amber-standalone.wasm") -Destination $Output
} finally {
    if ($stub) { Remove-Item -LiteralPath $stub -ErrorAction SilentlyContinue }
}
