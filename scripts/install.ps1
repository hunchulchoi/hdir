# hdir 설치 스크립트 (Windows). 저장소를 clone한 폴더에서 실행합니다.
#
#   pwsh -File scripts\install.ps1            # 단계마다 물어봅니다
#   pwsh -File scripts\install.ps1 -Yes       # 모든 질문에 기본값으로 답합니다
#
# 단계: 1) cargo install  2) 아이콘 글꼴(D2Coding Nerd Font)  3) Windows Terminal 글꼴
#       4) icons 설정(config.toml)  5) $PROFILE에 셸 통합(h 명령) 추가
# PowerShell 7과 Windows PowerShell 5.1 모두에서 동작합니다.
# (hdir installer for Windows; run it from a clone of the repository.)
#
# 이 파일은 한글이 있으므로 UTF-8 BOM으로 저장되어 있어야 합니다(5.1이 읽도록).

[CmdletBinding()]
param(
    [switch]$Yes,            # 모든 질문에 기본값으로 답함 (accept every default)
    [switch]$SkipBuild,      # cargo install 건너뜀 (skip step 1)
    [switch]$NoFont,         # 글꼴 설치 건너뜀
    [switch]$NoTerminalFont, # Windows Terminal 글꼴 설정 건너뜀
    [switch]$NoShell,        # $PROFILE 수정 건너뜀
    [switch]$IconsNerd,      # 글꼴이 준비되면 묻지 않고 config.toml에 icons = "nerd" 기록
    [string]$FontArchive,    # 내려받는 대신 쓸 로컬 D2Coding.zip
    [string]$ProfilePath     # 셸 통합을 넣을 프로필 파일 (기본: $PROFILE)
)

# 테스트 전용 환경 변수 (for tests only; the real pinned hash is never weakened by default):
#   HDIR_INSTALL_TEST_SHA256    기대 해시를 이 값으로 바꿈 (가짜 아카이브 검증용)
#   HDIR_INSTALL_TEST_NO_SYSTEM 1이면 레지스트리·AddFontResource·WM_FONTCHANGE를 건드리지 않음 (실제 LOCALAPPDATA/APPDATA/$PROFILE과 cargo install은 거부)
#   HDIR_INSTALL_TEST_CARGO     NO_SYSTEM과 함께일 때 cargo 대신 실행할 가짜 cargo 경로

$ErrorActionPreference = 'Stop'

$script:FontVersion = 'v3.5.1'
$script:FontUrl = "https://github.com/ryanoasis/nerd-fonts/releases/download/$($script:FontVersion)/D2Coding.zip"
$script:FontSha256 = '8d1597b1537afdc8f2f7c75036a8224bc837e6c248062b80013a13258258541d'
$script:FontFiles = @('D2KodingLigatureNerdFontMono-Regular.ttf', 'D2KodingLigatureNerdFontMono-Bold.ttf')
$script:FontFamily = 'D2KodingLigature Nerd Font Mono'
$script:Failed = $false
$script:Stamp = Get-Date -Format 'yyyyMMddHHmmss'

function Say([string]$Message) { Write-Host $Message }

# 질문. -Yes면 기본값, 입력이 대화형이 아니면 안전한 기본값(아니오).
function Confirm-Step([string]$Question, [bool]$Default = $true) {
    if ($script:Yes) {
        Say ("{0} -> {1} (-Yes)" -f $Question, $(if ($Default) { '예' } else { '아니오' }))
        return $Default
    }
    if ([Console]::IsInputRedirected) {
        Say "$Question -> 건너뜀 (대화형 입력이 아님; 기본값을 쓰려면 -Yes)"
        return $false
    }
    $hint = if ($Default) { '[Y/n]' } else { '[y/N]' }
    $answer = Read-Host "$Question $hint"
    if ([string]::IsNullOrWhiteSpace($answer)) { return $Default }
    return [bool]($answer.Trim() -match '^(y|yes|예|네)$')
}

function Backup-File([string]$Path) {
    $backup = "$Path.hdir-backup-$($script:Stamp)"
    Copy-Item -LiteralPath $Path -Destination $backup -Force
    $script:LastBackup = $backup
    Say "  백업: $backup"
}

function Write-Utf8([string]$Path, [string]$Text, [bool]$Bom = $false) {
    [System.IO.File]::WriteAllText($Path, $Text, (New-Object System.Text.UTF8Encoding $Bom))
}

# ---- 1. hdir 설치 ----------------------------------------------------------

function Get-RepoRoot { Split-Path -Parent $PSScriptRoot }

function Get-CargoInstallArgs([string]$Root) { @('install', '--path', $Root, '--locked') }

# 테스트 전용: HDIR_INSTALL_TEST_NO_SYSTEM=1일 때만 HDIR_INSTALL_TEST_CARGO(가짜 cargo 경로)를 쓴다
function Get-CargoCommand {
    if ($env:HDIR_INSTALL_TEST_NO_SYSTEM -eq '1' -and $env:HDIR_INSTALL_TEST_CARGO) { return $env:HDIR_INSTALL_TEST_CARGO }
    return 'cargo'
}

function Install-Hdir {
    $cargo = Get-CargoCommand
    if (-not (Get-Command $cargo -ErrorAction SilentlyContinue)) {
        Say 'cargo를 찾을 수 없습니다. Rust를 먼저 설치하세요: https://rustup.rs'
        exit 1
    }
    $cargoArgs = Get-CargoInstallArgs (Get-RepoRoot)
    Say "hdir 설치: cargo $($cargoArgs -join ' ')"
    # 5.1은 stderr를 그대로 두면 오류로 바꾸지 않지만, 어느 쪽이든 진행 표시가 중단되지 않게 한다
    $old = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    try { & $cargo @cargoArgs } finally { $ErrorActionPreference = $old }
    if ($LASTEXITCODE -ne 0) {
        Say "cargo install이 실패했습니다 (코드 $LASTEXITCODE)."
        exit 1
    }
}

# ---- 2. 아이콘 글꼴 --------------------------------------------------------

# 테스트 전용 환경 변수는 로컬 아카이브(-FontArchive)와 함께일 때만 따른다.
function Get-ExpectedFontSha256 {
    if ($env:HDIR_INSTALL_TEST_SHA256) {
        if ($script:FontArchive) {
            Say '경고: HDIR_INSTALL_TEST_SHA256 때문에 기대 해시를 바꿨습니다 (테스트 전용).'
            return $env:HDIR_INSTALL_TEST_SHA256.ToLowerInvariant()
        }
        Say '경고: HDIR_INSTALL_TEST_SHA256은 -FontArchive와 함께일 때만 쓰므로 무시합니다.'
    }
    return $script:FontSha256
}

function Get-UserFontDir { Join-Path $env:LOCALAPPDATA 'Microsoft\Windows\Fonts' }

function Test-FileHash([string]$Path, [string]$Expected) {
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    return $actual -eq $Expected.ToLowerInvariant()
}

# 레지스트리·AddFontResourceW·WM_FONTCHANGE (테스트에서는 건너뜀)
function Register-UserFont([string]$Path) {
    if ($env:HDIR_INSTALL_TEST_NO_SYSTEM -eq '1') { return }
    $key = 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\Fonts'
    $stem = [System.IO.Path]::GetFileNameWithoutExtension($Path)
    New-ItemProperty -Path $key -Name "$stem (TrueType)" -Value $Path -PropertyType String -Force | Out-Null
    if (-not ('HdirInstall.Native' -as [type])) {
        Add-Type -Namespace HdirInstall -Name Native -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("gdi32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern int AddFontResourceW(string file);
[System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Auto)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr hWnd, uint msg, System.UIntPtr wParam, System.IntPtr lParam, uint flags, uint timeout, out System.UIntPtr result);
'@
    }
    [void][HdirInstall.Native]::AddFontResourceW($Path)
}

function Send-FontChange {
    if ($env:HDIR_INSTALL_TEST_NO_SYSTEM -eq '1') { return }
    $result = [UIntPtr]::Zero
    [void][HdirInstall.Native]::SendMessageTimeout([IntPtr]0xFFFF, 0x1D, [UIntPtr]::Zero, [IntPtr]::Zero, 2, 1000, [ref]$result)
}

# 글꼴 설치. 사용할 수 있는 상태(설치됨 또는 이미 있음)면 $true.
function Install-HdirFont {
    $dir = Get-UserFontDir
    $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("hdir-font-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $archive = $script:FontArchive
        if (-not $archive) {
            $archive = Join-Path $tmp 'D2Coding.zip'
            Say "글꼴 내려받는 중: $($script:FontUrl)"
            [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
            $old = $ProgressPreference; $ProgressPreference = 'SilentlyContinue'
            try { Invoke-WebRequest -UseBasicParsing -Uri $script:FontUrl -OutFile $archive }
            finally { $ProgressPreference = $old }
        } elseif (-not (Test-Path -LiteralPath $archive -PathType Leaf)) {
            Say "글꼴 아카이브가 없습니다: $archive"
            $script:Failed = $true
            return $false
        }
        if (-not (Test-FileHash $archive (Get-ExpectedFontSha256))) {
            Say '글꼴 아카이브의 SHA-256이 고정된 값과 다릅니다. 아무것도 설치하지 않습니다.'
            $script:Failed = $true
            return $false
        }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $extract = Join-Path $tmp 'x'
        [System.IO.Compression.ZipFile]::ExtractToDirectory($archive, $extract)
        $sources = @()
        foreach ($name in $script:FontFiles) {
            $found = Get-ChildItem -LiteralPath $extract -Recurse -File -Filter $name | Select-Object -First 1
            if (-not $found) {
                Say "아카이브에 $name 이(가) 없습니다. 아무것도 설치하지 않습니다."
                $script:Failed = $true
                return $false
            }
            $sources += $found
        }
        $todo = @($sources | Where-Object {
                $dest = Join-Path $dir $_.Name
                -not ((Test-Path -LiteralPath $dest -PathType Leaf) -and (Get-Item -LiteralPath $dest).Length -eq $_.Length)
            })
        if ($todo.Count -eq 0) {
            Say "글꼴이 이미 설치되어 있습니다 (already installed): $dir"
            return $true
        }
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
        foreach ($src in $todo) {
            $dest = Join-Path $dir $src.Name
            Copy-Item -LiteralPath $src.FullName -Destination $dest -Force
            Register-UserFont $dest
            Say "  설치: $dest"
        }
        Send-FontChange
        Say "글꼴 설치 완료. 글꼴 이름: $($script:FontFamily)"
        return $true
    } catch {
        Say "글꼴 설치 실패: $($_.Exception.Message)"
        $script:Failed = $true
        return $false
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

# ---- 3. Windows Terminal 글꼴 (settings.json을 글자 그대로 고침) -------------

function Get-WtSettingsPaths {
    $local = $env:LOCALAPPDATA
    @(
        (Join-Path $local 'Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json'),
        (Join-Path $local 'Packages\Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe\LocalState\settings.json'),
        (Join-Path $local 'Microsoft\Windows Terminal\settings.json')
    )
}

# JSONC 스캐너: 공백과 주석을 건너뜀
function Skip-JsonTrivia([string]$T, [int]$I) {
    while ($I -lt $T.Length) {
        $c = $T[$I]
        if ([char]::IsWhiteSpace($c)) { $I++; continue }
        if ($c -eq '/' -and $I + 1 -lt $T.Length) {
            if ($T[$I + 1] -eq '/') {
                $n = $T.IndexOf("`n", $I, [StringComparison]::Ordinal)
                if ($n -lt 0) { return $T.Length }
                $I = $n + 1; continue
            }
            if ($T[$I + 1] -eq '*') {
                $n = $T.IndexOf('*/', $I + 2, [StringComparison]::Ordinal)
                if ($n -lt 0) { return $T.Length }
                $I = $n + 2; continue
            }
        }
        break
    }
    return $I
}

# $I가 여는 따옴표일 때 닫는 따옴표 다음 위치
function Skip-JsonString([string]$T, [int]$I) {
    $I++
    while ($I -lt $T.Length) {
        $c = $T[$I]
        if ($c -eq '\') { $I += 2 }
        elseif ($c -eq '"') { return $I + 1 }
        else { $I++ }
    }
    throw 'unterminated string'
}

# 값 하나를 건너뛰고 그 다음 위치를 돌려줌
function Skip-JsonValue([string]$T, [int]$I) {
    $depth = 0
    while ($I -lt $T.Length) {
        $c = $T[$I]
        if ($c -eq '"') {
            $I = Skip-JsonString $T $I
            if ($depth -eq 0) { return $I }
        } elseif ($c -eq '/') {
            $next = Skip-JsonTrivia $T $I
            if ($next -eq $I) { throw 'unexpected slash' }
            $I = $next
        } elseif ($c -eq '{' -or $c -eq '[') {
            $depth++; $I++
        } elseif ($c -eq '}' -or $c -eq ']') {
            if ($depth -eq 0) { throw 'unexpected closer' }
            $depth--; $I++
            if ($depth -eq 0) { return $I }
        } elseif ($depth -eq 0) {
            while ($I -lt $T.Length -and -not ([char]::IsWhiteSpace($T[$I]) -or $T[$I] -eq ',' -or $T[$I] -eq '}' -or $T[$I] -eq ']' -or $T[$I] -eq '/')) { $I++ }
            return $I
        } else {
            $I++
        }
    }
    throw 'unterminated value'
}

# 위치 $Open의 { 객체의 멤버 목록(Key, Start, End)과 닫는 } 위치
function Get-JsonObject([string]$T, [int]$Open) {
    if ($Open -ge $T.Length -or $T[$Open] -ne '{') { throw 'not an object' }
    $members = New-Object 'System.Collections.Generic.List[object]'
    $i = $Open + 1
    while ($true) {
        $i = Skip-JsonTrivia $T $i
        if ($i -ge $T.Length) { throw 'unterminated object' }
        if ($T[$i] -eq '}') { return @{ Members = $members; Close = $i } }
        if ($T[$i] -ne '"') { throw 'key expected' }
        $ks = $i
        $i = Skip-JsonString $T $i
        $key = $T.Substring($ks + 1, $i - $ks - 2)
        $i = Skip-JsonTrivia $T $i
        if ($i -ge $T.Length -or $T[$i] -ne ':') { throw 'colon expected' }
        $i = Skip-JsonTrivia $T ($i + 1)
        $vs = $i
        $i = Skip-JsonValue $T $i
        $members.Add(@{ Key = $key; Start = $vs; End = $i })
        $i = Skip-JsonTrivia $T $i
        if ($i -ge $T.Length) { throw 'unterminated object' }
        if ($T[$i] -eq ',') { $i++ } elseif ($T[$i] -ne '}') { throw 'comma expected' }
    }
}

function Find-JsonMember($Obj, [string]$Key) {
    foreach ($m in $Obj.Members) { if ($m.Key -ceq $Key) { return $m } }
    return $null
}

# 주석과 끝의 쉼표를 없애 일반 JSON으로 (검증용)
function Convert-JsoncToJson([string]$T) {
    $sb = New-Object System.Text.StringBuilder
    $i = 0
    while ($i -lt $T.Length) {
        $c = $T[$i]
        if ($c -eq '"') {
            $e = Skip-JsonString $T $i
            [void]$sb.Append($T.Substring($i, $e - $i)); $i = $e
        } elseif ($c -eq '/' -and $i + 1 -lt $T.Length -and ($T[$i + 1] -eq '/' -or $T[$i + 1] -eq '*')) {
            $i = Skip-JsonTrivia $T $i; [void]$sb.Append(' ')
        } elseif ($c -eq ',') {
            $j = Skip-JsonTrivia $T ($i + 1)
            if (-not ($j -lt $T.Length -and ($T[$j] -eq '}' -or $T[$j] -eq ']'))) { [void]$sb.Append(',') }
            $i++
        } else {
            [void]$sb.Append($c); $i++
        }
    }
    return $sb.ToString()
}

# settings.json 텍스트에 profiles.defaults.font.face를 넣은 결과.
# 안전하게 고칠 수 있으면 @{ Text = ... }, 이미 같은 글꼴이면 @{ Already = $true },
# 아니면 @{ Manual = '이유' }.
function Get-WtFontEdit([string]$Text, [string]$Face) {
    try {
        $root = Skip-JsonTrivia $Text 0
        $top = Get-JsonObject $Text $root
        $profiles = Find-JsonMember $top 'profiles'
        if (-not $profiles -or $Text[$profiles.Start] -ne '{') { return @{ Manual = 'profiles 구조가 예상과 다릅니다' } }
        $po = Get-JsonObject $Text $profiles.Start
        $defaults = Find-JsonMember $po 'defaults'
        if (-not $defaults -or $Text[$defaults.Start] -ne '{') { return @{ Manual = 'profiles.defaults 객체가 없습니다' } }
        $dobj = Get-JsonObject $Text $defaults.Start
        $font = Find-JsonMember $dobj 'font'
        if (-not $font) { $font = Find-JsonMember $dobj 'fontFace' }
        if ($font) {
            $value = $Text.Substring($font.Start, $font.End - $font.Start)
            if ($value.Contains("`"$Face`"")) { return @{ Already = $true } }
            return @{ Manual = 'profiles.defaults에 이미 글꼴이 있습니다' }
        }
        $open = $defaults.Start
        $entry = "`"font`": { `"face`": `"$Face`" }"
        if ($dobj.Members.Count -eq 0) {
            if ($Text.Substring($open + 1, $dobj.Close - $open - 1).Trim().Length -ne 0) {
                return @{ Manual = 'profiles.defaults 안에 주석만 있습니다' }
            }
            return @{ Text = $Text.Substring(0, $open) + "{ $entry }" + $Text.Substring($dobj.Close + 1) }
        }
        $after = $open + 1
        $j = $after
        while ($j -lt $Text.Length -and [char]::IsWhiteSpace($Text[$j])) { $j++ }
        $ws = $Text.Substring($after, $j - $after)
        return @{ Text = $Text.Substring(0, $after) + $ws + "$entry," + $Text.Substring($after) }
    } catch {
        return @{ Manual = "settings.json을 해석하지 못했습니다 ($($_.Exception.Message))" }
    }
}

function Show-WtManualSteps([string]$Path, [string]$Reason) {
    Say "  자동으로 고치지 않았습니다: $Reason"
    Say "  직접 설정: Windows Terminal 설정(Ctrl+,) > 기본값 > 모양 > 글꼴에서 '$($script:FontFamily)'를 고르세요."
    Say "  (또는 $Path 의 profiles.defaults에 `"font`": { `"face`": `"$($script:FontFamily)`" } 추가)"
}

function Test-NerdFace([string]$Face) {
    foreach ($f in $Face.Split(',')) {
        $f = $f.Trim().ToLowerInvariant()
        if ($f.Contains('nerd font') -or $f.EndsWith(' nf') -or $f.EndsWith(' nfm') -or $f.EndsWith(' nfp') -or $f.Contains(' nf ')) { return $true }
    }
    return $false
}

# profiles.list에서 자체 글꼴(font.face 또는 fontFace)을 가진 프로필들 (Name, Face)
function Get-WtProfileFonts([string]$Text) {
    $result = @()
    try {
        $json = (Convert-JsoncToJson $Text) | ConvertFrom-Json
        foreach ($p in @($json.profiles.list)) {
            if ($null -eq $p) { continue }
            $face = $null
            if ($p.PSObject.Properties['font'] -and $p.font -and $p.font.PSObject.Properties['face']) { $face = $p.font.face }
            elseif ($p.PSObject.Properties['fontFace']) { $face = $p.fontFace }
            if ($face) { $result += [pscustomobject]@{ Name = [string]$p.name; Face = [string]$face } }
        }
    } catch { }
    return $result
}

# 자체 글꼴을 가진 프로필을 알리고, Nerd Font가 아닌 것은 $script:WtOverrides에 모은다
function Show-WtOverrides([string]$Text) {
    $script:WtOverrides = @()
    foreach ($p in @(Get-WtProfileFonts $Text)) {
        Say "  경고: 프로필 '$($p.Name)'은(는) 자체 글꼴 '$($p.Face)'을(를) 써서 기본 글꼴이 적용되지 않습니다."
        if (-not (Test-NerdFace $p.Face)) { $script:WtOverrides += $p }
    }
    return $true
}

# 터미널 글꼴이 아이콘에 쓸 수 있게 되었으면 $true
function Set-WtFont {
    $path = $null
    foreach ($p in Get-WtSettingsPaths) { if (Test-Path -LiteralPath $p -PathType Leaf) { $path = $p; break } }
    if (-not $path) { Say 'Windows Terminal settings.json을 찾지 못했습니다. 터미널 글꼴은 직접 고르세요.'; return $false }
    if (-not (Confirm-Step "Windows Terminal 기본 글꼴을 '$($script:FontFamily)'로 설정할까요? ($path)" $true)) { return $false }
    $bytes = [System.IO.File]::ReadAllBytes($path)
    $bom = $bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF
    $off = if ($bom) { 3 } else { 0 }
    $text = (New-Object System.Text.UTF8Encoding $false).GetString($bytes, $off, $bytes.Length - $off)
    $edit = Get-WtFontEdit $text $script:FontFamily
    if ($edit.Already) { Say '  이미 이 글꼴로 설정되어 있습니다.'; return (Show-WtOverrides $text) }
    if ($edit.Manual) { Show-WtManualSteps $path $edit.Manual; return $false }
    # 쓰기 전에 메모리에서 검증
    $ok = $false
    try {
        $json = (Convert-JsoncToJson $edit.Text) | ConvertFrom-Json
        $ok = $json.profiles.defaults.font.face -eq $script:FontFamily
    } catch { $ok = $false }
    if (-not $ok) {
        Show-WtManualSteps $path '수정 결과를 검증하지 못했습니다 (파일은 그대로)'
        return $false
    }
    Backup-File $path
    $backup = $script:LastBackup
    $tmp = "$path.hdir-tmp-$($script:Stamp)"
    try {
        Write-Utf8 $tmp $edit.Text $bom
        Move-Item -LiteralPath $tmp -Destination $path -Force
    } catch {
        Say "  쓰기에 실패했습니다: $($_.Exception.Message)"
        Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
        try { Copy-Item -LiteralPath $backup -Destination $path -Force; Say '  백업으로 되돌렸습니다.' }
        catch { Say "  되돌리지 못했습니다. 백업에서 직접 복구하세요: $backup" }
        $script:Failed = $true
        Show-WtManualSteps $path '쓰기 실패'
        return $false
    }
    Say '  글꼴을 설정했습니다. 설정은 Windows Terminal이 바로 다시 읽습니다.'
    return (Show-WtOverrides $edit.Text)
}

# ---- 4. icons 설정 ---------------------------------------------------------

function Get-ConfigPath { Join-Path $env:APPDATA 'hdir\config.toml' }

# config.toml 최상위에 icons = "nerd"를 넣음. 기존 내용은 그대로, 중복 없음.
function Set-IconsNerd([string]$ConfigPath) {
    $line = 'icons = "nerd"'
    if (-not (Test-Path -LiteralPath $ConfigPath -PathType Leaf)) {
        New-Item -ItemType Directory -Path (Split-Path -Parent $ConfigPath) -Force | Out-Null
        Write-Utf8 $ConfigPath "$line`n"
        Say "  $ConfigPath 를 만들고 $line 을 넣었습니다."
        return
    }
    $text = [System.IO.File]::ReadAllText($ConfigPath)
    $nl = if ($text.Contains("`r`n")) { "`r`n" } else { "`n" }
    $lines = New-Object 'System.Collections.Generic.List[string]'
    foreach ($l in ($text -split "`r?`n")) { $lines.Add($l) }
    $table = -1
    for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -match '^\s*\[') { $table = $i; break } }
    $end = if ($table -ge 0) { $table } else { $lines.Count }
    $idx = -1
    for ($i = 0; $i -lt $end; $i++) { if ($lines[$i] -match '^\s*icons\s*=') { $idx = $i; break } }
    if ($idx -ge 0) {
        if ($lines[$idx] -match '^\s*icons\s*=\s*"nerd"\s*(#.*)?$') { Say '  config.toml에 이미 icons = "nerd"가 있습니다.'; return }
        if (-not (Confirm-Step "config.toml에 이미 '$($lines[$idx].Trim())'가 있습니다. $line 으로 바꿀까요?" $false)) {
            Say "  바꾸지 않았습니다. 직접 $line 으로 고치세요."
            return
        }
        Backup-File $ConfigPath
        $lines[$idx] = $line
    } else {
        Backup-File $ConfigPath
        if ($table -ge 0) { $lines.Insert($table, ''); $lines.Insert($table, $line) }
        elseif ($lines[$lines.Count - 1] -eq '') { $lines.Insert($lines.Count - 1, $line) }
        else { $lines.Add($line) }
    }
    Write-Utf8 $ConfigPath ($lines -join $nl)
    Say "  $ConfigPath 에 $line 을 넣었습니다."
}

# ---- 5. 셸 통합 ------------------------------------------------------------

# PowerShell 작은따옴표 문자열로 인용: ' 와 곧은/굽은 작은따옴표(U+2018 2019 201A 201B)는 두 번 쓴다
function ConvertTo-PsQuoted([string]$Text) {
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append("'")
    $quotes = @([char]0x27, [char]0x2018, [char]0x2019, [char]0x201A, [char]0x201B)
    foreach ($c in $Text.ToCharArray()) {
        [void]$sb.Append($c)
        if ($quotes -contains $c) { [void]$sb.Append($c) }
    }
    [void]$sb.Append("'")
    return $sb.ToString()
}

function Get-ProfileLine([string]$ScriptPath) { ". " + (ConvertTo-PsQuoted $ScriptPath) }

# 5.1이 BOM 없는 파일을 읽는 방식(시스템 ANSI 코드 페이지). 알 수 없으면 $null
function Get-AnsiEncoding {
    try {
        try { [System.Text.Encoding]::RegisterProvider([System.Text.CodePagesEncodingProvider]::Instance) } catch { }
        $cp = (Get-Culture).TextInfo.ANSICodePage
        if ($cp -le 0) { return $null }
        return [System.Text.Encoding]::GetEncoding($cp)
    } catch { return $null }
}

function Add-ProfileLine([string]$Profile, [string]$ScriptPath) {
    $line = Get-ProfileLine $ScriptPath
    if (Test-Path -LiteralPath $Profile -PathType Leaf) {
        $bytes = [System.IO.File]::ReadAllBytes($Profile)
        if ($bytes.Length -ge 2 -and (($bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) -or ($bytes[0] -eq 0xFE -and $bytes[1] -eq 0xFF))) {
            Say "  프로필이 UTF-16이라 고치지 않습니다 (UTF-16 profile): $Profile"
            Say "  직접 추가하세요: $line"
            $script:Failed = $true
            return
        }
        $bom = $bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF
        $off = if ($bom) { 3 } else { 0 }
        try {
            $content = (New-Object System.Text.UTF8Encoding $false, $true).GetString($bytes, $off, $bytes.Length - $off)
        } catch {
            Say "  프로필이 UTF-8이 아니라 고치지 않습니다: $Profile"
            Say "  직접 추가하세요: $line"
            $script:Failed = $true
            return
        }
        # BOM 없는 파일에 비ASCII가 있으면, 5.1이 읽는 방식(ANSI 코드 페이지)과 UTF-8 해석이 같아야만 고친다.
        # 다르면 원래 ANSI 파일일 수 있어(CP949가 우연히 유효한 UTF-8일 때) 다시 쓰면 글자가 바뀐다.
        if (-not $bom -and $content -match '[^\x00-\x7F]') {
            $ansi = Get-AnsiEncoding
            if ($ansi -and $ansi.GetString($bytes) -cne $content) {
                Say "  프로필이 BOM 없는 비ASCII 파일이라 인코딩을 확신할 수 없어 고치지 않습니다: $Profile"
                Say "  직접 추가하세요: $line"
                $script:Failed = $true
                return
            }
        }
        $quoted = ConvertTo-PsQuoted $ScriptPath
        if ($content.IndexOf($ScriptPath, [StringComparison]::OrdinalIgnoreCase) -ge 0 -or
            $content.IndexOf($quoted.Substring(1, $quoted.Length - 2), [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            Say "  프로필에 이미 hdir.ps1 항목이 있습니다: $Profile"
            return
        }
        Backup-File $Profile
        # 파일의 줄바꿈 방식을 따른다 (LF만 있으면 LF)
        $nl = if ($content.Contains("`r`n")) { "`r`n" } elseif ($content.Contains("`n")) { "`n" } else { "`r`n" }
        $add = "# hdir shell integration$nl$line$nl"
        $head = if ($content.Length -gt 0 -and -not $content.EndsWith("`n")) { $nl } else { '' }
        $new = $content + $head + $add
        # 5.1은 BOM 없는 파일을 ANSI 코드 페이지로 읽으므로, 비ASCII가 생기면 BOM을 붙여 다시 쓴다
        $needBom = $bom -or ($new -match '[^\x00-\x7F]')
        Write-Utf8 $Profile $new $needBom
    } else {
        New-Item -ItemType Directory -Path (Split-Path -Parent $Profile) -Force | Out-Null
        $add = "# hdir shell integration`r`n$line`r`n"
        Write-Utf8 $Profile $add ($add -match '[^\x00-\x7F]')
    }
    Say "  프로필에 추가했습니다: $Profile"
    Say '  새 PowerShell 창에서 h 로 실행하세요. (프로필은 실행 정책이 허용할 때만 읽힙니다)'
}

# 테스트 전환 중에는 실제 사용자 경로를 쓰지 않는다
function Assert-InjectedPaths {
    if ($env:HDIR_INSTALL_TEST_NO_SYSTEM -ne '1') { return }
    $pairs = @(
        @('LOCALAPPDATA', $env:LOCALAPPDATA, [Environment]::GetFolderPath('LocalApplicationData')),
        @('APPDATA', $env:APPDATA, [Environment]::GetFolderPath('ApplicationData'))
    )
    foreach ($p in $pairs) {
        if (-not $p[1] -or $p[1].TrimEnd('\') -ieq $p[2].TrimEnd('\')) {
            Say "HDIR_INSTALL_TEST_NO_SYSTEM에서는 실제 $($p[0])을(를) 쓰지 않습니다. 임시 폴더로 바꿔 지정하세요."
            exit 2
        }
    }
    if (-not $SkipBuild -and -not $env:HDIR_INSTALL_TEST_CARGO) {
        Say 'HDIR_INSTALL_TEST_NO_SYSTEM에서는 실제 cargo install을 하지 않습니다. -SkipBuild를 주세요.'
        exit 2
    }
    if (-not $ProfilePath -and -not $NoShell) {
        Say 'HDIR_INSTALL_TEST_NO_SYSTEM에서는 실제 $PROFILE을 쓰지 않습니다. -ProfilePath를 주세요.'
        exit 2
    }
}

# ---- 실행 ------------------------------------------------------------------

# 선택 단계는 예외가 나도 나머지를 계속 실행하고 마지막에 종료 코드 1로 알린다
function Invoke-Step([string]$Name, [scriptblock]$Body) {
    try { & $Body } catch {
        Say "$Name 실패: $($_.Exception.Message)"
        $script:Failed = $true
    }
}

function Main {
    Assert-InjectedPaths
    if ($FontArchive) {
        $script:FontArchive = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($FontArchive)
    }
    $root = Get-RepoRoot
    if (-not $SkipBuild) { Install-Hdir } else { Say '[1] hdir 설치: 건너뜀 (-SkipBuild)' }

    $script:FontReady = $false
    if ($NoFont) {
        Say '[2] 글꼴: 건너뜀 (-NoFont)'
    } elseif (Confirm-Step "[2] 아이콘 글꼴 '$($script:FontFamily)' (Nerd Fonts $($script:FontVersion), OFL)를 설치할까요?" $true) {
        Invoke-Step '글꼴' { $script:FontReady = [bool](Install-HdirFont) }
    }

    $script:TerminalChanged = $false
    $script:WtOverrides = @()
    if ($script:FontReady -and -not $NoTerminalFont) {
        Invoke-Step '터미널 글꼴' { $script:TerminalChanged = [bool](Set-WtFont) }
    } elseif ($NoTerminalFont) { Say '[3] 터미널 글꼴: 건너뜀 (-NoTerminalFont)' }

    if ($script:FontReady) {
        if ($IconsNerd) {
            foreach ($p in @($script:WtOverrides)) {
                Say "  경고: -IconsNerd를 지정해 icons = `"nerd`"를 쓰지만, 프로필 '$($p.Name)'은(는) 자체 글꼴 '$($p.Face)'을(를) 써서 아이콘이 깨질 수 있습니다."
            }
            Invoke-Step 'icons 설정' { Set-IconsNerd (Get-ConfigPath) }
        }
        elseif (-not $script:TerminalChanged) {
            Say '[4] 터미널 글꼴이 아이콘에 쓸 수 있는 상태가 아닙니다. 아이콘이 필요하면 config.toml에 icons = "nerd"를 직접 넣으세요 (기본 auto는 Windows Terminal의 글꼴이 Nerd Font일 때만 켭니다).'
        } elseif (@($script:WtOverrides).Count -gt 0) {
            $names = (@($script:WtOverrides) | ForEach-Object { "'$($_.Name)'" }) -join ', '
            Say "[4] icons = auto는 프로필마다 글꼴을 보고 아이콘을 켭니다. 자체 글꼴을 쓰는 프로필($names)은 아이콘이 꺼진 채로 남습니다. 아이콘을 보려면 그 프로필의 글꼴을 '$($script:FontFamily)'로 바꾸세요."
        } else {
            Say '[4] icons는 기본값(auto)으로 둡니다: Windows Terminal 글꼴로 자동 감지합니다.'
        }
    }

    if ($NoShell) {
        Say '[5] 셸 통합: 건너뜀 (-NoShell)'
    } else {
        $profilePath = if ($ProfilePath) { $ProfilePath } else { $PROFILE }
        if (Confirm-Step "[5] PowerShell 프로필($profilePath)에 h 명령(hdir.ps1)을 추가할까요?" $true) {
            Invoke-Step '셸 통합' { Add-ProfileLine $profilePath (Join-Path $root 'shell\hdir.ps1') }
        }
    }
    if ($script:Failed) { Say '일부 단계가 실패했습니다.'; exit 1 }
    Say '끝났습니다.'
}

if ($MyInvocation.InvocationName -ne '.') { Main }
