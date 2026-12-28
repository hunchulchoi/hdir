# Pack a finished Windows release build into the zip of a release:
#   $env:RUSTFLAGS = '-C target-feature=+crt-static'
#   cargo build --release --locked --features gui --target x86_64-pc-windows-msvc
#   scripts\build-zip.ps1 -Version 0.1.11 -Out out
# (with the C library linked in, no Visual C++ package is needed)
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Out
)
$ErrorActionPreference = 'Stop'
$target = 'x86_64-pc-windows-msvc'
$repo = Split-Path -Parent $PSScriptRoot
$bin = Join-Path $repo "target\$target\release"
$built = & (Join-Path $bin 'hdir.exe') --version
if ($built -ne "hdir $Version") { throw "the binary says '$built', not $Version" }

$work = Join-Path ([IO.Path]::GetTempPath()) "hdir-zip-$PID"
New-Item -ItemType Directory (Join-Path $work 'shell') | Out-Null
try {
    foreach ($exe in 'hdir.exe', 'hdir-gui.exe') {
        $from = Join-Path $bin $exe
        # the import table holds the names as plain text
        $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($from))
        if ($text -match '(?i)(vcruntime|msvcp)\d+\w*\.dll') { throw "$exe needs $($Matches[0])" }
        Copy-Item $from $work
    }
    Copy-Item (Join-Path $repo 'LICENSE'), (Join-Path $repo 'themes\THIRD_PARTY_LICENSES.md'), (Join-Path $repo 'README.md') $work
    # the license of the font in hdir-gui.exe
    Copy-Item (Join-Path $repo 'assets\fonts\OFL.txt') (Join-Path $work 'D2Coding-OFL.txt')
    Copy-Item (Join-Path $repo 'shell\hdir.ps1') (Join-Path $work 'shell')
    New-Item -ItemType Directory -Force $Out | Out-Null
    $zip = Join-Path $Out "hdir-$Version-$target.zip"
    Compress-Archive -Path (Join-Path $work '*') -DestinationPath $zip -Force
    $zip
} finally {
    Remove-Item -Recurse -Force $work
}
