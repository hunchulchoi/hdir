# Install hdir on Windows (x64) from its releases on GitHub, in PowerShell:
#
#   irm https://raw.githubusercontent.com/hunchulchoi/hdir/main/scripts/get.ps1 | iex
#
# Again: the newest release, if there is a newer one. To remove it:
#
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/hunchulchoi/hdir/main/scripts/get.ps1))) -Uninstall
#
# It takes the zip of the latest release, compares its sha256 with the one
# beside it (that tells of a damaged download, not of who made it), unpacks it
# to %LOCALAPPDATA%\Programs\hdir and adds that folder to the PATH of the user.
# No administrator, no profile, no other setting. hdir-files.txt there lists
# what it put there: an update and -Uninstall touch only that.
#
# All in one block: nothing stays in the session of `iex` but the PATH, and an
# error is thrown, not `exit`, which would close the window. ASCII only: 5.1
# reads a file without a byte order mark in the code page of the system.
#
# For tests (tests/get_ps1.rs): HDIR_GET_TEST_URL, a server on 127.0.0.1 in the
# place of GitHub, and with it HDIR_GET_TEST_PATH, a file in the place of PATH.
& {
    param([switch]$Uninstall)
    $ErrorActionPreference = 'Stop'

    # The words of both languages; the \u of the Korean ones are put in here.
    # (in a console of UTF-8, 5.1 says that the language of the screen is English)
    $korean = "$($env:HDIR_LANG)" -like 'ko*' -or (-not $env:HDIR_LANG -and "$(Get-UICulture) $(Get-Culture)" -match '\bko-')
    # (long names: an alias of the user comes before a function)
    function Get-HdirText([string]$ko, [string]$en) {
        if (-not $korean) { return $en }
        [regex]::Replace($ko, '\\u([0-9a-f]{4})', { param($m) [string][char][Convert]::ToInt32($m.Groups[1].Value, 16) })
    }

    # (the message is made first: 5.1 shows the line that threw it)
    function Stop-HdirGet([string]$ko, [string]$en, [string]$what) {
        $text = 'hdir: ' + (Get-HdirText $ko $en) + $what
        throw $text
    }

    if ($env:OS -ne 'Windows_NT' -or -not [Environment]::Is64BitOperatingSystem) {
        throw 'hdir: this script is for Windows x64. Others: https://github.com/hunchulchoi/hdir#readme'
    }

    $repo = 'https://github.com/hunchulchoi/hdir'
    $pathFile = $null
    if ($env:HDIR_GET_TEST_URL) {
        if ($env:HDIR_GET_TEST_URL -notmatch '^http://127\.0\.0\.1:\d+\z') { throw 'HDIR_GET_TEST_URL: only http://127.0.0.1:<port>' }
        $repo = $env:HDIR_GET_TEST_URL
        $pathFile = $env:HDIR_GET_TEST_PATH
    }
    $programs = [string]$env:LOCALAPPDATA + '\Programs'
    if ($programs -notmatch '^([A-Za-z]:|\\\\)') { throw 'hdir: LOCALAPPDATA is not set' }
    $programs = [IO.Path]::GetFullPath($programs)
    $dir = Join-Path $programs 'hdir'
    $list = Join-Path $dir 'hdir-files.txt'

    # --- the files that are there ---------------------------------------------

    # What the list says this script put there. A name that leads out of the
    # folder is not one of ours. In a damaged list, what every release has.
    function Read-List {
        $names = @([IO.File]::ReadAllLines($list) | Where-Object {
                $_ -match '^(?!\.\.?(\\|\z))[^\\/:*?"<>|#][^\\/:*?"<>|]*(\\(?!\.\.?(\\|\z))[^\\/:*?"<>|]+)*\z'
            })
        if ($names.Count -eq 0) {
            $names = 'hdir.exe', 'hdir-gui.exe', 'shell\hdir.ps1', 'LICENSE', 'README.md', 'THIRD_PARTY_LICENSES.md', 'D2Coding-OFL.txt'
        }
        $names
    }
    # (written beside it and put in its place: never half of it)
    function Write-List([string]$version, [string[]]$names) {
        $part = "$list.new"
        [IO.File]::WriteAllLines($part, [string[]](@("# hdir $version") + @($names | Sort-Object -Unique)))
        if ([IO.File]::Exists($list)) { [IO.File]::Replace($part, $list, [NullString]::Value) } else { [IO.File]::Move($part, $list) }
    }
    # A program that runs cannot be replaced or deleted. (32: somebody has it
    # open, maybe a virus scanner, and for a moment only.)
    function Assert-HdirClosed {
        foreach ($name in 'hdir.exe', 'hdir-gui.exe') {
            $path = Join-Path $dir $name
            for ($i = 0; [IO.File]::Exists($path); $i++) {
                try { [IO.File]::Open($path, 'Open', 'ReadWrite', 'None').Close(); break } catch {
                    $why = $_.Exception.GetBaseException()
                    if (($why.HResult -band 0xffff) -ne 32) { Stop-HdirGet '\ubc14\uafc0 \uc218 \uc5c6\ub294 \ud30c\uc77c: ' 'this file cannot be changed: ' "$path ($($why.Message))" }
                }
                if ($i -ge 6) { Stop-HdirGet '\uc2e4\ud589 \uc911\uc774\ub77c \uc544\ubb34\uac83\ub3c4 \ubc14\uafb8\uc9c0 \uc54a\uc74c. \ubaa8\ub450 \ub2eb\uace0 \ub2e4\uc2dc \uc2e4\ud589\ud558\uc138\uc694: ' 'it is running, nothing was changed; close it and run this again: ' $path }
                Start-Sleep -Milliseconds 250
            }
        }
    }
    # (a virus scanner may hold a new program for a moment)
    function Move-File([string]$from, [string]$to) {
        $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($to))
        for ($i = 0; ; $i++) {
            try { [IO.File]::Move($from, $to); return } catch {
                if ($i -ge 12 -or -not [IO.File]::Exists($from)) {
                    Stop-HdirGet '\uc62e\uae30\uc9c0 \ubabb\ud55c \ud30c\uc77c: ' 'this file cannot be moved: ' "$from ($($_.Exception.GetBaseException().Message))"
                }
                Start-Sleep -Milliseconds 250
            }
        }
    }
    # The folders of those names and $dir itself, where nothing is left in them.
    function Remove-Empty([string[]]$names) {
        $folders = @($names | Where-Object { $_ } | ForEach-Object { [IO.Path]::GetDirectoryName((Join-Path $dir $_)) }) + @($dir)
        foreach ($folder in @($folders | Sort-Object -Unique -Descending)) {
            if ([IO.Directory]::Exists($folder) -and @([IO.Directory]::GetFileSystemEntries($folder)).Count -eq 0) {
                try { [IO.Directory]::Delete($folder) } catch { }
            }
        }
    }

    # What a run left that was ended hard. (Only with the lock: no other one
    # runs then.)
    function Remove-Left {
        foreach ($folder in [IO.Directory]::GetDirectories($programs, '.hdir-get-*')) {
            try { [IO.Directory]::Delete($folder, $true) } catch { }
        }
    }

    # --- PATH -----------------------------------------------------------------

    # (it may be in quotes, with / or \\, or in a %NAME%)
    function Test-Entry([string]$entry) {
        $path = [Environment]::ExpandEnvironmentVariables($entry).Trim().Trim('"')
        if ($path -notmatch '^([A-Za-z]:|\\\\)') { return $false }
        try { [IO.Path]::GetFullPath($path).TrimEnd('\') -eq $dir } catch { $false }
    }
    # $text with our folder at its end, or without it; the rest as it is.
    function Get-Changed([string]$text, [bool]$add) {
        $entries = $text.Split(';')
        $others = @($entries | Where-Object { -not (Test-Entry $_) })
        if (-not $add) { return $others -join ';' }
        if ($others.Count -lt $entries.Count) { return $text }
        if ($text -eq '') { return $dir }
        if ($text.EndsWith(';')) { "$text$dir;" } else { "$text;$dir" }
    }
    # The user's PATH as it is written, with its %NAMES%: setx and
    # SetEnvironmentVariable would write them out, and setx cuts it.
    # Tells if it has changed.
    function Edit-Path([bool]$add) {
        $env:Path = Get-Changed $env:Path $add
        if ($pathFile) {
            $old = [IO.File]::ReadAllText($pathFile)
            $new = Get-Changed $old $add
            [IO.File]::WriteAllText($pathFile, $new)
            return $new -cne $old
        }
        $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
        try {
            $kind = [Microsoft.Win32.RegistryValueKind]::ExpandString
            if ($key.GetValueNames() -contains 'Path') { $kind = $key.GetValueKind('Path') }
            $old = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
            $new = [string](Get-Changed $old $add)
            if ($new -ceq $old) { return $false }
            if ($new -eq '') { $key.DeleteValue('Path') } else { $key.SetValue('Path', $new, $kind) }
        } finally {
            $key.Close()
        }
        # (taking away a variable that is not there tells the open programs
        # that the environment has changed)
        [Environment]::SetEnvironmentVariable('HDIR_GET_CHANGED', [NullString]::Value, 'User')
        $true
    }

    # --------------------------------------------------------------------------

    # One at a time. (Windows takes the file away when it is closed, also when
    # this is ended hard.)
    $null = [IO.Directory]::CreateDirectory($programs)
    try {
        $lock = [IO.FileStream]::new((Join-Path $programs '.hdir-get.lock'), [IO.FileMode]::OpenOrCreate,
            [IO.FileAccess]::ReadWrite, [IO.FileShare]::None, 4096, [IO.FileOptions]::DeleteOnClose)
    } catch {
        $why = $_.Exception.GetBaseException()
        if (($why.HResult -band 0xffff) -ne 32) { Stop-HdirGet '\ud3f4\ub354\uc5d0 \uc4f8 \uc218 \uc5c6\uc74c: ' 'cannot write to the folder: ' "$programs ($($why.Message))" }
        Stop-HdirGet '\uc774 \uc2a4\ud06c\ub9bd\ud2b8\uac00 \ub2e4\ub978 \ucc3d\uc5d0\uc11c \uc2e4\ud589 \uc911\uc785\ub2c8\ub2e4. \ub05d\ub09c \ub4a4 \ub2e4\uc2dc \uc2e4\ud589\ud558\uc138\uc694' 'this script is running in another window: run this again after it'
    }
    try {
        # --- removing -------------------------------------------------------------

        if ($Uninstall) {
            if (-not [IO.File]::Exists($list)) {
                # (somebody deleted the folder: its entry in PATH is still there)
                if ([IO.Directory]::Exists($dir) -or -not (Edit-Path $false)) {
                    Stop-HdirGet '\uc774 \uc2a4\ud06c\ub9bd\ud2b8\ub85c \uc124\uce58\ud55c \uac83\uc774 \uc5c6\uc74c: ' 'nothing was installed there by this script: ' $dir
                }
            } else {
                Assert-HdirClosed
                $null = Edit-Path $false
                $names = @(Read-List)
                $stay = @(foreach ($name in $names) {
                        $path = Join-Path $dir $name
                        try { if ([IO.File]::Exists($path)) { [IO.File]::Delete($path) } } catch { $name }
                    })
                if ($stay.Count -gt 0) {
                    Write-List '?' $stay
                    Remove-Empty $names
                    Stop-HdirGet '\uc9c0\uc6b0\uc9c0 \ubabb\ud55c \ud30c\uc77c\uc774 \uc788\uc74c. \uc4f0\ub294 \ud504\ub85c\uadf8\ub7a8\uc744 \ub2eb\uace0 \ub2e4\uc2dc \uc2e4\ud589\ud558\uc138\uc694: ' 'files that cannot be deleted; close what uses them and run this again: ' ((@($stay | ForEach-Object { Join-Path $dir $_ })) -join ', ')
                }
                [IO.File]::Delete($list)
                Remove-Empty $names
            }
            Remove-Left
            Write-Host ((Get-HdirText '\uc0ad\uc81c\ud568: ' 'Removed: ') + $dir)
            if ([IO.Directory]::Exists($dir)) { Write-Host (Get-HdirText '  \uc774 \uc2a4\ud06c\ub9bd\ud2b8\uac00 \ub123\uc9c0 \uc54a\uc740 \ud30c\uc77c\uc740 \ub0a8\uaca8 \ub460' '  Files that this script did not put there are still in it.') }
            Write-Host (Get-HdirText '  \uc124\uc815(%APPDATA%\hdir)\uc740 \uadf8\ub300\ub85c \ub460. PowerShell \ud504\ub85c\ud544\uc5d0 hdir.ps1 \uc904\uc744 \ub123\uc5c8\uc73c\uba74 \uc9c0\uc6b0\uc138\uc694.' '  The settings (%APPDATA%\hdir) stay. Take the line with hdir.ps1 out of your PowerShell profile, if you added one.')
            return
        }

        # --- installing -----------------------------------------------------------

        if ([IO.Directory]::Exists($dir) -and -not [IO.File]::Exists($list) -and @([IO.Directory]::GetFileSystemEntries($dir)).Count -gt 0) {
            Stop-HdirGet '\uc774 \uc2a4\ud06c\ub9bd\ud2b8\uac00 \ub9cc\ub4e4\uc9c0 \uc54a\uc740 \ud3f4\ub354\uac00 \uc774\ubbf8 \uc788\uc74c: ' 'a folder that this script did not make is there already: ' $dir
        }

        # (0: the system chooses, TLS 1.2 or later since Windows 10 1809)
        if ([int][Net.ServicePointManager]::SecurityProtocol -ne 0) {
            [Net.ServicePointManager]::SecurityProtocol = [int][Net.ServicePointManager]::SecurityProtocol -bor 3072
        }
        # The latest release is where that address leads to (no API: that has a
        # limit for each network).
        $request = [Net.WebRequest]::Create("$repo/releases/latest")
        $request.AllowAutoRedirect = $false
        $request.UserAgent = 'hdir'
        try { $answer = $request.GetResponse() } catch {
            Stop-HdirGet 'GitHub\uc5d0 \uc5f0\uacb0\ud558\uc9c0 \ubabb\ud568: ' 'cannot reach GitHub: ' ($_.Exception.GetBaseException().Message)
        }
        $to = [string]$answer.Headers['Location']
        $answer.Close()
        if ($to -notmatch '/releases/tag/v(\d+\.\d+\.\d+)\z') { Stop-HdirGet '\ucd5c\uc2e0 \ub9b4\ub9ac\uc2a4\ub97c \uc54c \uc218 \uc5c6\uc74c: ' 'cannot tell the latest release: ' "$repo/releases" }
        $version = $Matches[1]

        $old = @()
        if ([IO.File]::Exists($list)) {
            $old = @(Read-List)
            $missing = @($old | Where-Object { -not [IO.File]::Exists((Join-Path $dir $_)) })
            if ($old.Count -gt 0 -and $missing.Count -eq 0 -and [IO.File]::ReadAllLines($list)[0] -ceq "# hdir $version") {
                $null = Edit-Path $true
                Write-Host ("hdir $version " + (Get-HdirText '\uc774\ubbf8 \ucd5c\uc2e0 \ubc84\uc804\uc785\ub2c8\ub2e4: ' 'is already there and the latest: ') + $dir)
                return
            }
        }
        Assert-HdirClosed

        Remove-Left
        # (beside the folder, on the same disk: the files only move at the end)
        $work = Join-Path $programs ('.hdir-get-' + [guid]::NewGuid().ToString('N'))
        $null = [IO.Directory]::CreateDirectory($work)
        # (the old files are only there, if they could not be put back)
        $keep = $false
        try {
            $url = "$repo/releases/download/v$version/hdir-$version-x86_64-pc-windows-msvc.zip"
            $zip = Join-Path $work 'hdir.zip'
            Write-Host ((Get-HdirText '\ub0b4\ub824\ubc1b\ub294 \uc911: ' 'Downloading: ') + $url)
            $client = New-Object Net.WebClient
            try {
                $client.Headers['User-Agent'] = 'hdir'
                $sum = $client.DownloadString("$url.sha256")
                $client.Headers['User-Agent'] = 'hdir'
                $client.DownloadFile($url, $zip)
            } catch {
                $why = $_.Exception
                while ($why.InnerException -and $why -isnot [Net.WebException]) { $why = $why.InnerException }
                if ($why -is [Net.WebException] -and $why.Response -and [int]$why.Response.StatusCode -eq 404) {
                    Stop-HdirGet 'Windows\uc6a9 \ud30c\uc77c\uc774 \uc544\uc9c1 \uc5c6\uc74c. \ub9b4\ub9ac\uc2a4 \ub4a4 \uba87 \ubd84 \uac78\ub9bd\ub2c8\ub2e4. \uc7a0\uc2dc \ub4a4 \ub2e4\uc2dc \uc2e4\ud589\ud558\uc138\uc694: ' 'the file for Windows is not there yet (it comes some minutes after a release); run this again later: ' $version
                }
                Stop-HdirGet '\ub0b4\ub824\ubc1b\uc9c0 \ubabb\ud568: ' 'the download failed: ' $why.Message
            } finally {
                $client.Dispose()
            }
            $sha = [Security.Cryptography.SHA256]::Create()
            $stream = [IO.File]::OpenRead($zip)
            try { $have = [BitConverter]::ToString($sha.ComputeHash($stream)) -replace '-', '' } finally { $stream.Close(); $sha.Dispose() }
            if ($sum -notmatch '^\s*([0-9A-Fa-f]{64})\b' -or $Matches[1] -ne $have) {
                Stop-HdirGet 'sha256\uc774 \ub9de\uc9c0 \uc54a\uc544 \uc124\uce58\ud558\uc9c0 \uc54a\uc74c. \ub2e4\uc2dc \uc2e4\ud589\ud574 \ubcf4\uc138\uc694' 'the sha256 does not fit, nothing was installed: run this again'
            }

            # (not Expand-Archive: a script module, which 5.1 may not run as it comes)
            $new = Join-Path $work 'new'
            $null = [Reflection.Assembly]::Load('System.IO.Compression.FileSystem, Version=4.0.0.0, Culture=neutral, PublicKeyToken=b77a5c561934e089')
            [IO.Compression.ZipFile]::ExtractToDirectory($zip, $new)
            $said = try { [string](& (Join-Path $new 'hdir.exe') --version) } catch { $_.Exception.Message }
            if ($said -cne "hdir $version" -or -not [IO.File]::Exists((Join-Path $new 'hdir-gui.exe'))) {
                Stop-HdirGet '\ubc1b\uc740 \ud504\ub85c\uadf8\ub7a8\uc774 \uadf8 \ubc84\uc804\uc774 \uc544\ub2c8\uac70\ub098 \uc2e4\ud589\ub418\uc9c0 \uc54a\uc74c: ' 'the program is not that version or does not run: ' $said
            }
            $names = @([IO.Directory]::GetFiles($new, '*', 'AllDirectories') | ForEach-Object { $_.Substring($new.Length + 1) })

            # Someone else's file of one of these names is not written over.
            foreach ($name in $names) {
                if ($old -notcontains $name -and (Test-Path -LiteralPath (Join-Path $dir $name))) {
                    Stop-HdirGet '\uc774 \uc2a4\ud06c\ub9bd\ud2b8\uac00 \ub123\uc9c0 \uc54a\uc740 \ud30c\uc77c\uc774 \uc788\uc74c: ' 'a file that this script did not put there: ' (Join-Path $dir $name)
                }
            }
            Assert-HdirClosed
            $null = [IO.Directory]::CreateDirectory($dir)
            $before = if ([IO.File]::Exists($list)) { [IO.File]::ReadAllBytes($list) } else { $null }
            $away = New-Object Collections.Generic.List[string]
            $in = New-Object Collections.Generic.List[string]
            $done = $false
            try {
                # (the names of both, should the computer stop in the middle:
                # running this again then sets it right)
                Write-List '?' ($old + $names)
                foreach ($name in $old) {
                    if (-not [IO.File]::Exists((Join-Path $dir $name))) { continue }
                    $away.Add($name)
                    Move-File (Join-Path $dir $name) (Join-Path "$work\old" $name)
                }
                foreach ($name in $names) {
                    $in.Add($name)
                    Move-File (Join-Path $new $name) (Join-Path $dir $name)
                }
                Write-List $version $names
                $done = $true
            } finally {
                # (not in a `catch`: Ctrl+C runs none. A name is noted before its
                # file moves: what has not moved is still in its first place.)
                if (-not $done) {
                    $keep = $true
                    foreach ($name in $in) {
                        if (-not [IO.File]::Exists((Join-Path $new $name))) { try { [IO.File]::Delete((Join-Path $dir $name)) } catch { } }
                    }
                    foreach ($name in $away) {
                        if ([IO.File]::Exists((Join-Path "$work\old" $name))) { Move-File (Join-Path "$work\old" $name) (Join-Path $dir $name) }
                    }
                    if ($null -ne $before) { [IO.File]::WriteAllBytes($list, $before) } else { [IO.File]::Delete($list) }
                    Remove-Empty $names
                    $keep = $false
                }
            }
            Remove-Empty $old
        } finally {
            if (-not $keep) { try { [IO.Directory]::Delete($work, $true) } catch { } }
        }

        $null = Edit-Path $true
        Write-Host ((Get-HdirText '\uc124\uce58\ud568: ' 'Installed: ') + "hdir $version, $dir")
        $first = @(Get-Command hdir -CommandType Application -ErrorAction SilentlyContinue)[0].Path
        if ($first -and $first -ne (Join-Path $dir 'hdir.exe')) {
            Write-Host ((Get-HdirText '  \uc8fc\uc758: PATH\uc5d0\uc11c \ub2e4\ub978 hdir\uac00 \uba3c\uc800 \ub098\uc634: ' '  Note: another hdir comes first in PATH: ') + $first) -ForegroundColor Yellow
        }
        Write-Host (Get-HdirText '  \uc2e4\ud589: hdir (\ucc3d \ubc84\uc804: hdir-gui). \uc5f4\ub824 \uc788\ub358 \ub2e4\ub978 \ud130\ubbf8\ub110\uc740 \uc0c8\ub85c \uc5f4\uc5b4\uc57c \ud569\ub2c8\ub2e4.' '  Start: hdir (in a window of its own: hdir-gui). Other terminals that are open have to be opened again.')
        Write-Host (Get-HdirText '  \ub05d\ub0bc \ub54c \ubcf4\ub358 \ud3f4\ub354\ub85c \uc62e\uaca8 \uac00\ub294 h\ub97c \uc4f0\ub824\uba74 PowerShell \ud504\ub85c\ud544($PROFILE)\uc5d0 \uc774 \uc904\uc744 \ub123\uc73c\uc138\uc694:' '  For h, which leaves you in the folder you were in, add this line to your PowerShell profile ($PROFILE):')
        Write-Host '    . "$env:LOCALAPPDATA\Programs\hdir\shell\hdir.ps1"'
        # (5.1 cannot load that command among the modules of a PowerShell 7)
        $policy = try { [string](Get-ExecutionPolicy) } catch { '' }
        if ($policy -in 'Restricted', 'AllSigned') {
            Write-Host (Get-HdirText '  \uc9c0\uae08\uc740 PowerShell\uc774 \ud504\ub85c\ud544\uc744 \uc77d\uc9c0 \uc54a\uc2b5\ub2c8\ub2e4. \ud55c \ubc88 \uc2e4\ud589\ud558\uc138\uc694: ' '  PowerShell does not read a profile now. Run this once: ') -NoNewline
            Write-Host 'Set-ExecutionPolicy -Scope CurrentUser RemoteSigned'
        }
    } finally {
        $lock.Close()
    }
} @args
