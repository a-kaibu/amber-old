param(
    [Parameter(Mandatory)][string] $Zig,
    [Parameter(Mandatory)][string] $Linker,
    [Parameter(Mandatory)][string] $WorkDirectory,
    [ValidateSet('x86_64-linux', 'aarch64-linux')][string] $Target = 'aarch64-linux'
)

$ErrorActionPreference = 'Stop'
$Zig = (Resolve-Path -LiteralPath $Zig).Path
$Linker = (Resolve-Path -LiteralPath $Linker).Path
$build = New-Item -ItemType Directory -Force -Path $WorkDirectory
$object = Join-Path $build.FullName "$Target.o"
$elf = Join-Path $build.FullName "$Target.elf"
$machine, $emulation, $imageName = if ($Target -eq 'aarch64-linux') {
    183, 'aarch64linux', 'entry-aarch64.bin'
} else {
    62, 'elf_x86_64', 'entry.bin'
}
$codeModel = @()
if ($Target -eq 'aarch64-linux') { $codeModel = @('-mcmodel=tiny') }

& $Zig cc -target "$Target-gnu" @codeModel -std=c11 -Os -Wall -Wextra -Werror `
    -nostdinc -ffreestanding -fpie -fno-builtin -fno-stack-protector -fno-ident `
    -fno-asynchronous-unwind-tables -fno-unwind-tables -ffunction-sections -fdata-sections `
    -c (Join-Path $PSScriptRoot 'entry.c') -o $object
if ($LASTEXITCODE) { exit $LASTEXITCODE }
& $Linker -flavor gnu -m $emulation --build-id=none -T (Join-Path $PSScriptRoot 'layout.ld') $object -o $elf
if ($LASTEXITCODE) { exit $LASTEXITCODE }
$header = [IO.File]::ReadAllBytes($elf)
if ([BitConverter]::ToUInt32($header, 0) -ne 0x464c457f -or $header[4] -ne 2 -or $header[5] -ne 1 -or
    [BitConverter]::ToUInt16($header, 18) -ne $machine -or [BitConverter]::ToUInt64($header, 24) -ne 0) {
    throw "Expected a $Target ELF runner with its entry at offset zero."
}

$table = [int][BitConverter]::ToUInt64($header, 40)
$width = [BitConverter]::ToUInt16($header, 58)
$count = [BitConverter]::ToUInt16($header, 60)
$strings = $table + $width * [BitConverter]::ToUInt16($header, 62)
$names = [int][BitConverter]::ToUInt64($header, $strings + 24)
for ($index = 0; $index -lt $count; $index++) {
    $section = $table + $width * $index
    $name = $names + [int][BitConverter]::ToUInt32($header, $section)
    $length = [Array]::IndexOf($header, [byte]0, $name) - $name
    if ([Text.Encoding]::ASCII.GetString($header, $name, $length) -eq '.amber') {
        $start = [int][BitConverter]::ToUInt64($header, $section + 24)
        $size = [int][BitConverter]::ToUInt64($header, $section + 32)
        if ($size -lt 4 -or [BitConverter]::ToUInt64($header, $section + 16) -ne 0) {
            throw 'Expected a nonempty runner section starting at offset zero.'
        }
        $image = [byte[]]::new($size)
        [Array]::Copy($header, $start, $image, 0, $size)
        [IO.File]::WriteAllBytes((Join-Path $PSScriptRoot $imageName), $image)
        return
    }
}
throw 'Missing .amber section in the runner.'
