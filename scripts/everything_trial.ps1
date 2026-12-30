# Try the search of the whole computer (\ F) against a real Everything.
#
#   powershell -File scripts\everything_trial.ps1 -Everything <everything.exe>
#
# Starts that program with settings of its own, over a throwaway folder and
# nothing else, runs the test that compares its answers with the folder, and
# ends it. An Everything that is open on the desktop is neither asked nor
# changed when this runs in another session (ssh): on the desktop itself, close
# it first. (ASCII only: Windows PowerShell 5.1 reads this file.)
param([Parameter(Mandatory = $true)][string]$Everything)
$ErrorActionPreference = 'Stop'
if (Get-Process Everything -ErrorAction SilentlyContinue |
        Where-Object SessionId -eq (Get-Process -Id $PID).SessionId) {
    throw 'An Everything runs in this session: close it first.'
}
$base = Join-Path $env:TEMP ('hdir-everything-' + [Guid]::NewGuid().ToString('N'))
$dir = Join-Path $base 'files'
[void][IO.Directory]::CreateDirectory((Join-Path $dir 'folder f'))
$u = { param($codes) -join ($codes | ForEach-Object { [char]$_ }) }
$names = @(
    'a b.txt', "it's.txt", '50% off.txt', 'a(1).txt', 'a[1].txt', '-dash.txt', 'a;b,c.txt',
    '!bang.txt', '.dotfile', '#1.txt', '&amp;x.txt', 'a=b.txt', 'regexx.txt', 'quot;x.txt',
    'a{1}.txt', 'x+y^z.txt', '$home.txt', '@at`tick.txt', 'AbC.TXT', '%TEMP%.txt', 'ext.md',
    ((& $u 0xE4) + 'x.txt'), ('e' + (& $u 0x301) + 'x.txt'), ((& $u 0xE9) + 'y.txt'),
    ('STRA' + (& $u 0x1E9E) + 'E.txt'), ((& $u 0xAC00, 0xB098) + '.txt'),
    ((& $u 0x1100, 0x1161, 0x1102, 0x1161) + 'z.txt'),
    ((& $u 0x39F, 0x394, 0x39F, 0x3A3) + '.txt'),
    ((& $u 0x41F, 0x420, 0x418, 0x412, 0x415, 0x422) + '.txt'),
    ((& $u 0x130) + 'st.txt'), ((& $u 0x2192, 0xD83D, 0xDCC1) + 'b.txt'),
    ((& $u 0x201C) + 'q' + (& $u 0x201D) + '.txt'))
foreach ($n in $names) { [IO.File]::WriteAllText((Join-Path $dir $n), 'x') }
$ini = Join-Path $base 'Everything.ini'
[IO.File]::WriteAllLines($ini, @(
    '[Everything]', 'app_data=0', 'run_as_admin=0', 'check_for_updates_on_startup=0',
    'show_tray_icon=0', 'auto_include_fixed_volumes=0', 'auto_include_removable_volumes=0',
    'auto_include_fixed_refs_volumes=0', 'auto_include_removable_refs_volumes=0',
    ('folders="' + $dir.Replace('\', '\\') + '"')))
$db = Join-Path $base 'files.db'
$ev = [Diagnostics.Process]::Start($Everything, "-startup -config `"$ini`" -db `"$db`"")
try {
    $env:HDIR_EVERYTHING_DIR = $dir
    cargo test --features gui --lib -- --ignored --nocapture a_real_everything
    $code = $LASTEXITCODE
} finally {
    if (-not $ev.HasExited) { $ev.Kill(); $ev.WaitForExit() }
    Remove-Item -LiteralPath $ini, $db -ErrorAction SilentlyContinue
    foreach ($n in $names) { [IO.File]::Delete((Join-Path $dir $n)) }
    [IO.Directory]::Delete((Join-Path $dir 'folder f'))
    [IO.Directory]::Delete($dir)
    "left: $base ($(@(Get-ChildItem -LiteralPath $base -Force).Count) of Everything's own)"
}
exit $code
