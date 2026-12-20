# hdir shell integration for PowerShell: `h` runs hdir and changes to the
# folder the active panel was showing when you quit. Quitting without cd
# (Shift+F10 / Ctrl+X) leaves you where you were.
#
# Install: add to your profile (`notepad $PROFILE`)
#   . C:\path\to\hdir\shell\hdir.ps1

# PowerShell ships `h` as an alias of Get-History, and aliases win over
# functions: drop it so `h` runs hdir.
if (Test-Path Alias:h) { Remove-Item Alias:h -Force }

function _hdir_load_aliases {
    $cfgDir = if ($env:APPDATA) {
        Join-Path $env:APPDATA 'hdir'
    } elseif ($env:XDG_CONFIG_HOME) {
        Join-Path $env:XDG_CONFIG_HOME 'hdir'
    } elseif ($HOME) {
        Join-Path (Join-Path $HOME '.config') 'hdir'
    } else {
        $null
    }
    if ($cfgDir) {
        $cfg = Join-Path $cfgDir 'aliases.ps1'
        if (Test-Path -LiteralPath $cfg -PathType Leaf) {
            # a broken file must neither end the profile nor stop `h`
            try {
                . $cfg
            } catch {
                Write-Warning "hdir: could not load ${cfg}: $($_.Exception.Message)"
            }
        }
    }
}
_hdir_load_aliases

function h {
    $rc = 0
    $tmp = [System.IO.Path]::GetTempFileName()
    $dir = ''
    try {
        & hdir --cwd-file $tmp @args
        $rc = $LASTEXITCODE
        # hdir writes the folder as UTF-8, no newline
        $dir = [System.IO.File]::ReadAllText($tmp, [System.Text.Encoding]::UTF8)
    } finally {
        Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
    }
    if ($dir -and (Test-Path -LiteralPath $dir -PathType Container) -and
        $dir -ne (Get-Location).ProviderPath) {
        Set-Location -LiteralPath $dir
    }
    _hdir_load_aliases
    $global:LASTEXITCODE = $rc
}
