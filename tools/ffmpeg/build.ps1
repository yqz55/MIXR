# Run from an x64 Visual Studio developer shell with MSYS2 UCRT64 on disk.
# An external, already prepared FFmpeg SDK may be supplied with -Prefix.
param(
    [string]$Msys = $(if ($env:MIXR_MSYS2) { $env:MIXR_MSYS2 } else { 'C:\msys64' }),
    [string]$Prefix
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath "$PSScriptRoot\..\..").Path
$work = Join-Path $root '.work\codecs'
$dest = Join-Path $root 'vendor\ffmpeg'
$bin = Join-Path $Msys 'ucrt64\bin'
$msvc = (Get-Command lib.exe -CommandType Application | Select-Object -First 1).Source
[void][IO.Directory]::CreateDirectory($work)
[void][IO.Directory]::CreateDirectory($dest)
$previous = $env:Path, $env:TMP, $env:TEMP
Push-Location -LiteralPath $work
try {
    $env:TEMP = $env:TMP = $work
    $env:Path = "$bin;$env:Path"
    if (!$Prefix) {
        & "$Msys\usr\bin\bash.exe" "$PSScriptRoot\prepare.sh"
        if ($LASTEXITCODE) { throw 'Failed to build FFmpeg SDK' }
        $Prefix = Join-Path $work 'sdk'
    }
    $include = Join-Path $Prefix 'include'
    $libs = Join-Path $Prefix 'lib'
    $definition = Join-Path $PSScriptRoot 'exports.def'
    & "$bin\gcc.exe" -std=c11 -O2 -Wall -Wextra -I $include -c "$PSScriptRoot\fields.c" -o fields.o
    if ($LASTEXITCODE) { throw 'FFmpeg ABI compilation failed' }
    $flags = @(
        '-shared', '-s', '-static', '-static-libgcc', '-static-libstdc++',
        '-Wl,--gc-sections,--no-insert-timestamp,--nxcompat,--dynamicbase,--high-entropy-va,--exclude-all-symbols',
        'fields.o', $definition, '-L', $libs,
        '-Wl,--start-group','-lavcodec','-lswscale','-lavutil','-lvpl','-lx264','-lx265','-Wl,--end-group',
        '-ld3d11','-ldxgi','-ldxguid','-lmfplat','-lmfuuid','-lstrmiids','-lole32','-luuid','-lksuser',
        '-lgdi32','-luser32','-ladvapi32','-lcomctl32','-lws2_32','-lsetupapi','-lbcrypt','-lwinmm','-latomic'
    )
    & "$bin\g++.exe" @flags -o MIXR.Codecs.dll
    if ($LASTEXITCODE) { throw 'FFmpeg linking failed' }
    & $msvc /nologo /machine:x64 "/def:$definition" /out:MIXRCodecs.lib
    if ($LASTEXITCODE) { throw 'Generating import library failed' }
    Copy-Item -LiteralPath 'MIXR.Codecs.dll','MIXRCodecs.lib' -Destination $dest -Force
    Get-FileHash -Algorithm SHA256 -LiteralPath "$dest\MIXR.Codecs.dll","$dest\MIXRCodecs.lib"
} finally {
    Pop-Location
    $env:Path, $env:TMP, $env:TEMP = $previous
}
