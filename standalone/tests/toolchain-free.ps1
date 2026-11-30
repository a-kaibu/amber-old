param(
    [Parameter(Mandatory)][string] $WindowsCompiler,
    [Parameter(Mandatory)][string] $Preview3Compiler,
    [Parameter(Mandatory)][string] $Wasmtime,
    [Parameter(Mandatory)][ValidateSet('x86_64-windows', 'aarch64-windows')][string] $WindowsTarget,
    [Parameter(Mandatory)][string] $WorkDirectory
)

$ErrorActionPreference = 'Stop'
$hostArchitecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture
$expectedArchitecture, $expectedMachine = if ($WindowsTarget -eq 'x86_64-windows') {
    'X64', 0x8664
} else {
    'Arm64', 0xaa64
}
if ($hostArchitecture -ne $expectedArchitecture) {
    throw "Expected $expectedArchitecture Windows, found $hostArchitecture."
}
foreach ($program in $WindowsCompiler, $Wasmtime) {
    $bytes = [IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $program).Path)
    $pe = [BitConverter]::ToInt32($bytes, 0x3c)
    if ([BitConverter]::ToUInt16($bytes, 0) -ne 0x5a4d -or
        [BitConverter]::ToUInt32($bytes, $pe) -ne 0x4550 -or
        [BitConverter]::ToUInt16($bytes, $pe + 4) -ne $expectedMachine) {
        throw "Expected an $expectedArchitecture PE executable: $program"
    }
}
$repository = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$workspace = New-Item -ItemType Directory -Path $WorkDirectory
Copy-Item -LiteralPath $WindowsCompiler -Destination (Join-Path $workspace.FullName 'amber.exe')
Copy-Item -LiteralPath $Preview3Compiler -Destination (Join-Path $workspace.FullName 'amber.wasm')
Copy-Item -LiteralPath $Wasmtime -Destination (Join-Path $workspace.FullName 'wasmtime.exe')
foreach ($fixture in 'compiler', 'examples/billing', 'examples/indexed', 'examples/linear',
    'standalone/seed/compiler.ir', 'standalone/tests/storage-equivalence.amber') {
    Copy-Item -LiteralPath (Join-Path $repository $fixture) -Destination $workspace.FullName -Recurse
}

function Invoke-Amber {
    param(
        [string[]] $Command,
        [string[]] $Arguments,
        [string] $Request,
        [int] $ExpectedExit = 0,
        [string] $ExpectedError
    )
    $PSNativeCommandUseErrorActionPreference = $false
    $program, $prefix = $Command
    $errorLog = 'last-command.stderr'
    $output = if ($Request) {
        $Request | & $program @prefix @Arguments 2> $errorLog
    } else {
        & $program @prefix @Arguments 2> $errorLog
    }
    $status = $LASTEXITCODE
    $response = $output -join [char]10
    if ($status -ne $ExpectedExit -or $ExpectedError) {
        $diagnostic = Get-Content -Raw -LiteralPath $errorLog
        if ($status -ne $ExpectedExit -or !("$diagnostic".Contains($ExpectedError))) {
            throw "$program $prefix $Arguments exited with $status (expected $ExpectedExit). $response $diagnostic"
        }
    }
    return $response
}

function Assert-SameFile([string] $Left, [string] $Right) {
    if ((Get-FileHash -LiteralPath $Left).Hash -ne (Get-FileHash -LiteralPath $Right).Hash) {
        throw "Different file contents: $Left and $Right"
    }
}

$previousPath = $env:Path
Push-Location -LiteralPath $workspace.FullName
try {
    $env:Path = ''
    foreach ($tool in 'go', 'rustc', 'cargo', 'cc', 'gcc', 'clang', 'cl', 'ld', 'link', 'wasm-ld', 'z3') {
        if (Get-Command "$tool.exe" -CommandType Application -ErrorAction SilentlyContinue) {
            throw "Unexpected tool available: $tool"
        }
    }

    $native = './amber.exe'
    $wasi = @('./wasmtime.exe', 'run', '--dir', '.', 'amber.wasm')
    $null = Invoke-Amber $native @('assemble', 'compiler', 'compiler.amber')
    $null = Invoke-Amber $wasi @('assemble', 'compiler', 'compiler-from-wasi.amber')
    Assert-SameFile 'compiler.amber' 'compiler-from-wasi.amber'

    foreach ($suffix in '.exe', '.wasm') {
        $template = "amber$suffix"
        $null = Invoke-Amber $native @('link-compiler', 'compiler.amber', $template, "amber-from-native$suffix", '--aot')
        $null = Invoke-Amber $wasi @('link-compiler', 'compiler.amber', $template, "amber-from-wasi$suffix", '--aot')
        Assert-SameFile $template "amber-from-native$suffix"
        Assert-SameFile $template "amber-from-wasi$suffix"
    }

    $native = './amber-from-wasi.exe'
    $wasi = @('./wasmtime.exe', 'run', '--dir', '.', 'amber-from-native.wasm')
    $null = Invoke-Amber $native @('self-compile', 'compiler.amber', 'native.ir', '--require-aot')
    $null = Invoke-Amber $wasi @('self-compile', 'compiler.amber', 'wasi.ir', '--require-aot')
    Assert-SameFile 'compiler.ir' 'native.ir'
    Assert-SameFile 'native.ir' 'wasi.ir'
    Write-Output 'The Windows and Preview 3 compilers rebuilt each other byte-for-byte.'

    $null = Invoke-Amber $native @('link-compiler', 'compiler.amber', $native, 'legacy.exe') -ExpectedExit 1 -ExpectedError 'E_RUNTIME_TEMPLATE'
    $null = Invoke-Amber $wasi @('link-compiler', 'compiler.amber', 'amber-from-native.wasm', 'legacy.wasm') -ExpectedExit 1 -ExpectedError 'E_RUNTIME_TEMPLATE'
    if ((Test-Path -LiteralPath 'legacy.exe') -or (Test-Path -LiteralPath 'legacy.wasm')) {
        throw 'A compact compiler accepted an interpreted compiler image.'
    }

    Copy-Item -LiteralPath 'compiler.amber' -Destination 'changed-compiler.amber'
    Add-Content -LiteralPath 'changed-compiler.amber' -Value @'

fn self_compile_probe() -> String effects {} { return ""; }
'@
    $strict = @('self-compile', 'changed-compiler.amber', 'strict.ir', '--require-aot')
    $null = Invoke-Amber $native $strict -ExpectedExit 1 -ExpectedError 'E_SELF_COMPILE_AOT'
    $null = Invoke-Amber $wasi $strict -ExpectedExit 1 -ExpectedError 'E_SELF_COMPILE_AOT'
    if (Test-Path -LiteralPath 'strict.ir') { throw 'The mismatched compiler wrote a strict output.' }
    $null = Invoke-Amber $native @('self-compile', 'changed-compiler.amber', 'changed.ir')
    if ((Get-FileHash -LiteralPath 'changed.ir').Hash -eq (Get-FileHash -LiteralPath 'native.ir').Hash) {
        throw 'The changed compiler must produce different IR.'
    }
    $null = Invoke-Amber $wasi @('link-compiler', 'changed-compiler.amber', $native, 'changed.exe', '--aot')
    $null = Invoke-Amber $native @('link-compiler', 'changed-compiler.amber', 'amber-from-native.wasm', 'changed.wasm', '--aot')
    $null = Invoke-Amber './changed.exe' @('self-compile', 'changed-compiler.amber', 'changed-native.ir', '--require-aot')
    $changedWasi = @('./wasmtime.exe', 'run', '--dir', '.', 'changed.wasm')
    $null = Invoke-Amber $changedWasi @('self-compile', 'changed-compiler.amber', 'changed-wasi.ir', '--require-aot')
    Assert-SameFile 'changed.ir' 'changed-native.ir'
    Assert-SameFile 'changed-native.ir' 'changed-wasi.ir'
    Write-Output 'The edited compiler reached the same fixed point through both AOT backends.'

    $cachedBuild = @('build', 'billing', '--aot', '--target', $WindowsTarget, '--artifact-cache', 'artifact-cache', '-o')
    $null = Invoke-Amber $native ($cachedBuild + 'cached-original.exe')
    $null = Invoke-Amber './changed.exe' ($cachedBuild + 'cached-edited.exe')
    if (@(Get-ChildItem -LiteralPath 'artifact-cache' -Filter '*.artifact').Count -ne 2) {
        throw 'The two compiler images must have distinct artifact cache entries.'
    }
    Assert-SameFile 'cached-original.exe' 'cached-edited.exe'

    foreach ($target in $WindowsTarget, 'wasm32-wasip3') {
        $suffix = if ($target -eq $WindowsTarget) { '.exe' } else { '.wasm' }
        $build = @('build', 'billing', '--aot', '--target', $target, '-o')
        $fromNative = "billing-$target-from-native$suffix"
        $fromWasi = "billing-$target-from-wasi$suffix"
        $null = Invoke-Amber $native ($build + $fromNative)
        $null = Invoke-Amber $wasi ($build + $fromWasi)
        Assert-SameFile $fromNative $fromWasi
    }

    $nativeApp = "./billing-$WindowsTarget-from-wasi.exe"
    $wasiApp = @('./wasmtime.exe', 'run', '--dir', '.', 'billing-wasm32-wasip3-from-native.wasm')
    $request = '{"function":"ledger.debit","args":[100,25]}'
    if ((Invoke-Amber $nativeApp -Request $request) -ne '75' -or
        (Invoke-Amber $wasiApp -Request $request) -ne '75') {
        throw 'The compiled billing applications must both return 75.'
    }
    $request = '{"function":"adapter.count_flags","args":[18446744073709551615],"trace":true}'
    $trace = Invoke-Amber $nativeApp -Request $request
    if (($trace | ConvertFrom-Json).result -ne 64 -or (Invoke-Amber $wasiApp -Request $request) -cne $trace) {
        throw 'The checked Go adapter must return 64 with the same trace on both hosts.'
    }
    Set-Content -LiteralPath 'billing-trace.json' -Value $trace
    if ((Invoke-Amber $wasiApp @('--replay', 'billing-trace.json') -Request $request) -cne $trace) {
        throw 'The Preview 3 application did not replay the Windows adapter trace.'
    }

    $null = Invoke-Amber $native @('certify', 'billing', 'native.proof', '--cache', 'proof-cache')
    $cached = Invoke-Amber $wasi @('certify', 'billing', 'wasi.proof', '--cache', 'proof-cache') | ConvertFrom-Json
    if ($cached.proved -ne 0 -or $cached.reused -lt 1) {
        throw 'The Preview 3 compiler did not reuse the checked Windows proofs.'
    }
    Assert-SameFile 'native.proof' 'wasi.proof'
    $null = Invoke-Amber $native @('audit', 'billing', 'wasi.proof')
    $null = Invoke-Amber $wasi @('audit', 'billing', 'native.proof')

    foreach ($fixture in @(
        @{ Arguments = @('run', 'indexed', 'series.final_sample'); Expected = 30 },
        @{ Arguments = @('run', 'linear', 'checkout.pay', '--args', '[42]'); Expected = 42 }
    )) {
        $left = Invoke-Amber $native $fixture.Arguments
        $right = Invoke-Amber $wasi $fixture.Arguments
        if ($left -cne $right -or ($left | ConvertFrom-Json).result -ne $fixture.Expected) {
            throw "Unexpected result for $($fixture.Arguments): $left / $right"
        }
    }
    foreach ($project in 'billing', 'storage-equivalence.amber') {
        $null = Invoke-Amber $native @('emit-go', $project, 'candidate.go')
        $validate = @('validate-go', $project, 'candidate.go', '--strict')
        if ((Invoke-Amber $native $validate) -cne (Invoke-Amber $wasi $validate)) {
            throw "Different Go equivalence reports for $project"
        }
    }

    Set-Content -LiteralPath 'counter.amber' -Value @'
module counter layer domain;
fn value() -> Int effects {} { return 4; }
'@
    Set-Content -LiteralPath 'counter_test.amber' -Value 'test returns_four effects {} { assert value() == 4; }'
    $null = Invoke-Amber $native @('snapshot', 'counter.amber', 'baseline')
    $gate = @('gate', 'counter.amber', 'baseline')
    $null = Invoke-Amber $wasi $gate
    $hash = (Invoke-Amber $native @('patch', 'counter.amber', '--body-hash', 'value') | ConvertFrom-Json).body_hash
    $patch = @{ function = 'value'; expected_body_hash = $hash; body = '{ return 5; }' }
    Set-Content -LiteralPath 'candidate.json' -Value ($patch | ConvertTo-Json -Compress)
    Copy-Item -LiteralPath 'counter.amber' -Destination 'original.amber'
    $apply = @('patch', 'counter.amber', 'candidate.json', '--baseline', 'baseline', '--write')
    $null = Invoke-Amber $native $apply -ExpectedExit 1 -ExpectedError 'E_GATE_TEST'
    Assert-SameFile 'counter.amber' 'original.amber'
    $patch.body = '{ return 3 + 1; }'
    Set-Content -LiteralPath 'candidate.json' -Value ($patch | ConvertTo-Json -Compress)
    $null = Invoke-Amber $wasi $apply
    if (!(Get-Content -Raw -LiteralPath 'counter.amber').Contains('return 3 + 1;')) {
        throw 'The approved patch was not applied.'
    }
    $null = Invoke-Amber $native $gate
    $null = Invoke-Amber $native $apply -ExpectedExit 1 -ExpectedError 'E_STALE_PATCH'

    Add-Content -LiteralPath 'counter_test.amber' -Value @'
property fails_for_negative(x: Int) effects {} requires x >= -1 && x <= 1; {
    assert x >= 0;
}
'@
    $test = @('test', 'counter.amber')
    $failed = Invoke-Amber $native ($test + @('--kind', 'property', '--record', 'failure.json')) -ExpectedExit 1
    $replay = $test + @('--replay', 'failure.json')
    $replayed = Invoke-Amber $wasi $replay -ExpectedExit 1 | ConvertFrom-Json
    if (($failed | ConvertFrom-Json).ok -or $replayed.ok -or !$replayed.results[0].first_failure) {
        throw 'The Preview 3 compiler did not reproduce the Windows test failure.'
    }
    $tests = (Get-Content -Raw -LiteralPath 'counter_test.amber').Replace('assert x >= 0;', 'assert x >= -1;')
    Set-Content -LiteralPath 'counter_test.amber' -Value $tests
    $fixed = Invoke-Amber $wasi $replay | ConvertFrom-Json
    $record = Get-Content -Raw -LiteralPath 'failure.json' | ConvertFrom-Json
    if (!$fixed.ok -or $fixed.results[0].tested -ne 1 -or
        $fixed.results[0].seed -ne $record.seed -or
        ($fixed.results[0].arguments -join ',') -cne ($record.arguments -join ',')) {
        throw 'The fixed test must pass the same recorded input.'
    }
    Write-Output 'The distributed compilers passed application, proof, gate, patch and replay checks.'
} finally {
    $env:Path = $previousPath
    Pop-Location
}
