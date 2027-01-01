# s3.ps1 <list|view|tail|info|get|put|delete> -- <at> [<id> | <file>...] [<dir>]
#
# The same as s3.sh of the plugin `s3`, for Windows PowerShell 5.1 and later.
# <at> is the place the window shows: nothing (the profiles), `profile/` (its
# buckets), `profile/bucket/` or `profile/bucket/folder/`. <id> is a row in it;
# a folder ends with a slash. Both are texts from a bucket, which others may
# write into: here they are only ever values, never code or options.
#
# Kept in ASCII: Windows PowerShell 5.1 reads a script without a byte order mark
# in the system's code page.
$ErrorActionPreference = 'Stop'
$Given = @($args)
$EnvRow = '(env)'
$MaxPages = 5 # of 1000 names: hdir shows 5000 rows
$env:AWS_PAGER = ''
$env:AWS_CLI_OUTPUT_ENCODING = 'UTF-8'

# The words of both languages; `\u` is read by Regex.Unescape.
$Korean = $env:HDIR_LANG -eq 'ko'
function Word([string]$ko, [string]$en) {
    if ($Korean) { [regex]::Unescape($ko) } else { $en }
}
function Fail([string]$ko, [string]$en, [string]$what) {
    $text = (Word $ko $en) + $what + "`n"
    $bytes = (New-Object Text.UTF8Encoding $false).GetBytes($text)
    $stderr = [Console]::OpenStandardError()
    $stderr.Write($bytes, 0, $bytes.Length)
    $stderr.Flush()
    exit 2
}

# --- aws --------------------------------------------------------------------

# As CommandLineToArgvW takes a line apart again.
function Quoted([string]$word) {
    if ($word -ne '' -and $word -notmatch '[\s"]') { return $word }
    $word = [regex]::Replace($word, '(\\*)"', '$1$1\"')
    '"' + [regex]::Replace($word, '(\\+)\z', '$1$1') + '"'
}

# Starts aws with the profile of the place. `$capture`: its output comes back;
# else it goes where the output of this script goes, byte for byte.
function Start-Aws([string[]]$words, [bool]$capture) {
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $Aws
    $all = @('--cli-connect-timeout', '10')
    if ($Profile_ -ne $EnvRow) { $all += @('--profile', $Profile_) }
    $start.Arguments = (@($all + $words) | ForEach-Object { Quoted $_ }) -join ' '
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $capture
    if ($capture) { $start.StandardOutputEncoding = New-Object Text.UTF8Encoding $false }
    [Diagnostics.Process]::Start($start)
}
# Ends this script when aws fails: it has said why.
function Read-Json([string[]]$words) {
    $run = Start-Aws ($words + @('--output', 'json')) $true
    $text = $run.StandardOutput.ReadToEnd()
    $run.WaitForExit()
    if ($run.ExitCode -ne 0) { exit $run.ExitCode }
    if ($text.Trim() -eq '') { return $null }
    $text | ConvertFrom-Json
}
function Invoke-Aws([string[]]$words) {
    $run = Start-Aws $words $false
    $run.WaitForExit()
    if ($run.ExitCode -ne 0) { exit $run.ExitCode }
}

# For the journal of hdir, which names a file for it from 0.1.74 on. What was
# made here can be undone there, by way of the trash. (A name from a bucket may
# hold a line break, and would be a line of its own.)
function Add-Told([string]$kind, [string]$text) {
    if (-not $env:HDIR_JOURNAL) { return }
    $line = $text.Split([char[]]"`r`n")[0]
    if ($line.Length -ne $text.Length) {
        if ($kind -cne 'did') { return }
        $line += [char]0x2026
    }
    try { [IO.File]::AppendAllText($env:HDIR_JOURNAL, "$kind`t$line`n") } catch { }
}

# (`EndsWith` alone and `-ceq` go by the rules of a language, which pass over
# some characters.)
function Test-Ending([string]$text, [string]$end) {
    $text.EndsWith($end, [StringComparison]::Ordinal)
}
function Test-Same([string]$one, [string]$other) {
    [string]::Equals($one, $other, [StringComparison]::Ordinal)
}

# --- the list ---------------------------------------------------------------

function Row([string]$id, [string]$copy, [string]$size, [string]$time, [string]$bytes, [string]$shown) {
    if ($shown -eq '') { $shown = $id }
    $row = @{ id = $id; cells = @($shown, $size, $time, $bytes) }
    if ($copy -ne '') { $row.copy = $copy }
    $row
}
function Size([double]$n) {
    if ($n -lt 1024) { return "$n B" }
    foreach ($unit in 'KiB', 'MiB', 'GiB', 'TiB', 'PiB') {
        $n /= 1024
        if ($n -lt 1024) { break }
    }
    [string]::Format([Globalization.CultureInfo]::InvariantCulture, '{0:0.0} {1}', $n, $unit)
}
# (PowerShell 7 makes a date of such a text by itself)
function Time($at) {
    $culture = [Globalization.CultureInfo]::InvariantCulture
    if ($at -isnot [datetime]) {
        $at = [datetimeoffset]::Parse([string]$at, $culture).UtcDateTime
    }
    $at.ToUniversalTime().ToString('yyyy-MM-dd HH:mm', $culture)
}
function Show-Rows($rows, [string]$note) {
    # (no rows at all come in as one that is null)
    $document = @{ rows = @($rows | Where-Object { $null -ne $_ }) }
    if ($note -ne '') { $document.note = $note }
    $text = ConvertTo-Json -Depth 4 -Compress -InputObject $document
    $bytes = (New-Object Text.UTF8Encoding $false).GetBytes($text)
    $stdout = [Console]::OpenStandardOutput()
    $stdout.Write($bytes, 0, $bytes.Length)
    $stdout.Flush()
}

# Only the lines with a name are looked at, no key is. In the first file a
# profile is `[profile x]`, `[profile "x y"]` or `[default]`, in the second `[x]`.
function Get-Profiles {
    $config = $env:AWS_CONFIG_FILE
    if (-not $config) { $config = Join-Path $env:USERPROFILE '.aws\config' }
    $keys = $env:AWS_SHARED_CREDENTIALS_FILE
    if (-not $keys) { $keys = Join-Path $env:USERPROFILE '.aws\credentials' }
    $names = @()
    foreach ($file in $config, $keys) {
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { continue }
        foreach ($line in [IO.File]::ReadAllLines($file)) {
            if ($line -notmatch '^\s*\[\s*([^\]]*?)\s*\]') { continue }
            $name = $Matches[1]
            if ($file -eq $config -and $name -cne 'default') {
                if ($name -cnotmatch '^profile\s+(?:"([^"]+)"|(\S+))\z') { continue }
                $name = "$($Matches[1])$($Matches[2])"
            }
            if ($name -ne '' -and $name -notmatch '[/"\\]' -and $names -cnotcontains $name) {
                $names += $name
            }
        }
    }
    $names
}

function Show-Places {
    $rows = @()
    $own = Join-Path $PSScriptRoot 'places'
    if (Test-Path -LiteralPath $own -PathType Leaf) {
        foreach ($line in [IO.File]::ReadAllLines($own)) {
            $line = $line.Trim().TrimEnd('/')
            if ($line -ne '' -and $line -notmatch '^#') { $rows += Row "$line/" }
        }
    }
    $names = @(Get-Profiles)
    if ($env:AWS_ACCESS_KEY_ID -or $names.Count -eq 0) {
        $rows += Row "$EnvRow/" '' '' '' '' (Word '\ud658\uacbd \ubcc0\uc218' 'environment')
    }
    foreach ($name in $names) { $rows += Row "$name/" }
    $note = ''
    if ($names.Count -eq 0) {
        $note = Word '~/.aws\uc5d0 \ud504\ub85c\ud544\uc774 \uc5c6\uc74c: aws configure' 'no profile in ~/.aws: aws configure'
    }
    Show-Rows $rows $note
}

function Show-Buckets {
    $found = Read-Json @('s3api', 'list-buckets')
    $rows = foreach ($b in $found.Buckets) {
        Row "$($b.Name)/" "s3://$($b.Name)/" '' (Time $b.CreationDate)
    }
    Show-Rows $rows ''
}

# Is it the name of something in the place? (The folder itself may be an object
# too.)
function Test-Below([string]$key) {
    $key.Length -gt $Prefix.Length -and $key.StartsWith($Prefix, [StringComparison]::Ordinal)
}

# The names are asked for in the form of an address, which is ASCII. Not every
# server does so.
function Show-Folder {
    $rows = New-Object Collections.Generic.List[object]
    $note = ''
    $token = ''
    for ($page = 1; ; $page++) {
        $words = @('s3api', 'list-objects-v2', "--bucket=$Bucket", "--prefix=$Prefix",
            '--delimiter=/', '--encoding-type=url', '--max-keys=1000', '--no-paginate')
        if ($token -ne '') { $words += "--continuation-token=$token" }
        $found = Read-Json $words
        if ($null -eq $found) { break }
        $url = $found.EncodingType -eq 'url'
        $name = {
            param([string]$text)
            if ($url) { [uri]::UnescapeDataString($text.Replace('+', ' ')) } else { $text }
        }
        foreach ($folder in $found.CommonPrefixes) {
            $key = & $name $folder.Prefix
            if (-not (Test-Below $key) -or -not (Test-Ending $key '/')) { continue }
            $rows.Add((Row $key.Substring($Prefix.Length) "s3://$Bucket/$key"))
        }
        foreach ($object in $found.Contents) {
            $key = & $name $object.Key
            if (-not (Test-Below $key)) { continue }
            $rows.Add((Row $key.Substring($Prefix.Length) "s3://$Bucket/$key" `
                    (Size $object.Size) (Time $object.LastModified) ([string]$object.Size)))
        }
        $token = [string]$found.NextContinuationToken
        if ($token -eq '') {
            if ($found.IsTruncated) {
                $note = Word '\uc774\ub984\uc774 \ub354 \uc788\ub294\ub370 \uc11c\ubc84\uac00 \uc774\uc5b4\uc11c \uc8fc\uc9c0 \uc54a\uc74c' 'there are more, but the server does not go on'
            }
            break
        }
        if ($page -ge $MaxPages) {
            $note = Word '\uc774\ub984\uc774 \ub354 \uc788\uc74c: \uc55e\uc758 5,000\uac1c\ub9cc \ubcf4\uc784' 'there are more: the first 5,000 names are shown'
            break
        }
    }
    Show-Rows $rows.ToArray() $note
}

# --- the actions ------------------------------------------------------------

function Assert-Bucket {
    if ($Bucket -eq '') { Fail '\ubc84\ud0b7 \uc548\uc5d0\uc11c\ub9cc \ub428' 'only inside a bucket' }
}
# aws reads a value that begins like this from that file or address.
function Assert-NoAddress([string]$text) {
    if ($text -match '^(file|fileb|http|https)://') {
        Fail 'aws\uac00 \ub2e4\ub974\uac8c \uc77d\ub294 \uc774\ub984\uc774\ub77c \uc4f8 \uc218 \uc5c6\uc74c' 'aws would read that name as an address'
    }
}
# The key of an object.
function Get-Key([string]$id) {
    Assert-Bucket
    if ($id -eq '' -or (Test-Ending $id '/')) {
        Fail '\ud3f4\ub354\uc5d0\ub294 \uc4f8 \uc218 \uc5c6\uc74c' 'not for a folder'
    }
    Assert-NoAddress "$Prefix$id"
    "$Prefix$id"
}

function Write-Out([byte[]]$bytes, [int]$from, [int]$count) {
    $stdout = [Console]::OpenStandardOutput()
    $stdout.Write($bytes, $from, $count)
    $stdout.Flush()
}

$Most = 262144 # of the end

function Show-Object([string]$key, [bool]$end) {
    $words = @('s3', 'cp', '--only-show-errors', "s3://$Bucket/$key", '-')
    if (Test-Ending $key '.gz') { Show-Packed $words $end } else { Invoke-Aws $words }
}

# Unpacks what aws gives: for the start its first 4 MiB, for the end all of it.
function Show-Packed([string[]]$words, [bool]$end) {
    $limit = if ($end) { 64MB } else { 4MB }
    $run = Start-Aws $words $true
    $from = $run.StandardOutput.BaseStream
    $packed = New-Object IO.MemoryStream
    $part = New-Object byte[] 65536
    while ($packed.Length -le $limit -and ($n = $from.Read($part, 0, $part.Length)) -gt 0) {
        $packed.Write($part, 0, $n)
    }
    $cut = $packed.Length -gt $limit
    if ($cut) { try { $run.Kill() } catch { } }
    $run.WaitForExit()
    if (-not $cut -and $run.ExitCode -ne 0) { exit $run.ExitCode }
    if ($cut -and $end) {
        Fail '64 MiB\ubcf4\ub2e4 \ud070 .gz\ub294 \ub05d\uc744 \ubcfc \uc218 \uc5c6\uc74c' 'the end of a .gz over 64 MiB cannot be shown'
    }
    $bytes = $packed.ToArray()
    $mode = [IO.Compression.CompressionMode]::Decompress
    $buffer = New-Object byte[] (4 * $Most)
    $have = 0
    $why = ''
    $at = 0
    while ($at -lt $bytes.Length) {
        $in = New-Object IO.MemoryStream $bytes, $at, ($bytes.Length - $at)
        $text = New-Object IO.Compression.GzipStream $in, $mode
        $length = [long]0
        try {
            while (($n = $text.Read($buffer, $have, $buffer.Length - $have)) -gt 0) {
                $length += $n
                if (-not $end) {
                    Write-Out $buffer 0 $n
                    continue
                }
                $have += $n
                if ($have -ge 3 * $Most) {
                    [Buffer]::BlockCopy($buffer, $have - $Most, $buffer, 0, $Most)
                    $have = $Most
                }
            }
        } catch {
            $why = $_.Exception.GetBaseException().Message
            break
        }
        $next = Find-Part $bytes $at ($at + $in.Position) $length
        if ($next -lt 0) { break }
        $at = $next
    }
    if ($end) {
        $last = [Math]::Min($have, $Most)
        Write-Out $buffer ($have - $last) $last
    }
    # .NET does not say that a file is cut short. (Newer ones than that of Windows
    # PowerShell read all parts as one: there the length tells nothing.)
    if ($why -eq '' -and $PSVersionTable.PSEdition -ne 'Core' -and $bytes.Length -gt 0 -and
        ($bytes.Length -lt 18 -or [BitConverter]::ToUInt32($bytes, $bytes.Length - 4) -ne $length % 4294967296)) {
        $why = Word '\uc911\uac04\uc5d0 \ub04a\uae40' 'it is cut short'
    }
    if ($why -ne '' -and -not $cut) {
        Fail '.gz\ub97c \ud480 \uc218 \uc5c6\uc74c: ' 'cannot unpack the .gz: ' $why
    }
}

# A .gz may be several, one after the other, as many programs write logs.
# Windows PowerShell stops after the first and does not say where the next
# begins: up to 8 KiB before the place it has read to. A part ends with its
# length.
function Find-Part([byte[]]$bytes, [long]$from, [long]$read, [long]$length) {
    $p = [Math]::Max($from + 18, $read - 16384)
    if ($p -ge $bytes.Length) { return -1 }
    while (($p = [Array]::IndexOf($bytes, [byte]0x1f, [int]$p)) -ge 0 -and $p -le $read -and $p + 18 -le $bytes.Length) {
        if ($bytes[$p + 1] -eq 0x8b -and $bytes[$p + 2] -eq 8 -and
            [BitConverter]::ToUInt32($bytes, $p - 4) -eq $length % 4294967296) { return $p }
        $p++
    }
    -1
}

# The last 256 KiB. (No range fits an empty object, and of a .gz only the whole
# can be read.)
function Show-End([string]$key) {
    if (Test-Ending $key '.gz') { return Show-Object $key $true }
    $size = [long](Read-Json @('s3api', 'head-object', "--bucket=$Bucket", "--key=$key")).ContentLength
    if ($size -eq 0) { return }
    $file = [IO.Path]::GetTempFileName()
    try {
        $null = Read-Json @('s3api', 'get-object', "--bucket=$Bucket", "--key=$key", "--range=bytes=-$Most", $file)
        $bytes = [IO.File]::ReadAllBytes($file)
        Write-Out $bytes 0 $bytes.Length
    } finally {
        [IO.File]::Delete($file)
    }
}

# Is something there, a link that leads nowhere too?
function Test-There([string]$path) {
    try {
        $null = [IO.File]::GetAttributes($path)
        $true
    } catch [IO.FileNotFoundException], [IO.DirectoryNotFoundException] {
        $false
    }
}

# What Windows takes for something else than a name, in one or in several with
# slashes between: a folder above, another stream or drive, a device, a dot or a
# space it drops.
$Odd = '[\\:*?"<>|\x00-\x1f]|[. ](/|\z)|(^|/)(con|prn|aux|nul|com[0-9\u00b9\u00b2\u00b3]|lpt[0-9\u00b9\u00b2\u00b3])(\.|/|\z)'

function Save-Row([string]$id, [string]$dir) {
    Assert-Bucket
    $name = $id
    if (Test-Ending $name '/') { $name = $name.Substring(0, $name.Length - 1) }
    if ($name -eq '' -or $name -match '/' -or $name -match $Odd) {
        Fail '\uc774 \uc774\ub984\uc73c\ub85c\ub294 \uc800\uc7a5\ud560 \uc218 \uc5c6\uc74c' 'cannot be saved under that name'
    }
    $to = [IO.Path]::Combine($dir, $name)
    if (Test-There $to) {
        Fail '\ud328\ub110\uc758 \ud3f4\ub354\uc5d0 \uc774\ubbf8 \uc788\uc74c: ' "already in the panel's folder: " $name
    }
    $words = @('s3', 'cp', '--only-show-errors', "s3://$Bucket/$Prefix$id", $to)
    if (Test-Ending $id '/') {
        # aws takes the names in it as they are, older ones even one that leads
        # out of the folder. (One name a line.)
        $run = Start-Aws @('s3api', 'list-objects-v2', "--bucket=$Bucket", "--prefix=$Prefix$id",
            '--output', 'text', '--query', 'Contents[].[Key]') $true
        $bad = ''
        while ($null -ne ($line = $run.StandardOutput.ReadLine())) {
            if ($bad -eq '' -and (Test-Below $line)) {
                $line = $line.Substring($Prefix.Length)
                if ($line -match $Odd) { $bad = $line }
            }
        }
        $run.WaitForExit()
        if ($run.ExitCode -ne 0) { exit $run.ExitCode }
        if ($bad -ne '') {
            Fail '\uc774 \uc774\ub984\uc744 \uc800\uc7a5\ud560 \uc218 \uc5c6\uc5b4 \ub0b4\ub824\ubc1b\uc9c0 \uc54a\uc74c: ' 'not downloaded, this name cannot be saved: ' $bad
        }
        $words += '--recursive'
    }
    try {
        Invoke-Aws $words
    } finally {
        # (a folder that came only in part is there, too; a look that fails
        # must not change how this ends)
        try { if (Test-There $to) { Add-Told 'made' $to } } catch { }
    }
}

# Is there a name that begins with <prefix>, and is it <key>? (Of all that begin
# with a name, the name itself comes first.)
function Test-Taken([string]$prefix, [string]$key) {
    $found = Read-Json @('s3api', 'list-objects-v2', "--bucket=$Bucket", "--prefix=$prefix",
        '--encoding-type=url', '--max-keys=1', '--no-paginate')
    $first = @($found.Contents | Where-Object { $_ })
    if ($first.Count -eq 0) { return $false }
    if (Test-Ending $prefix '/') { return $true }
    $name = [string]$first[0].Key
    if ($found.EncodingType -eq 'url') { $name = [uri]::UnescapeDataString($name.Replace('+', ' ')) }
    Test-Same $name $key
}

function Send-Files([string[]]$files) {
    Assert-Bucket
    foreach ($file in $files) {
        $name = [IO.Path]::GetFileName($file)
        $key = "$Prefix$name"
        Assert-NoAddress $key
        if ([IO.Directory]::Exists($file)) {
            # (aws would upload nothing, and say nothing)
            if (@('SymbolicLink', 'Junction') -ccontains (Get-Item -Force -LiteralPath $file).LinkType) {
                Fail '\ud3f4\ub354\ub85c \uac00\ub294 \ub9c1\ud06c\ub294 \uc62c\ub9ac\uc9c0 \uc54a\uc74c: ' 'a link to a folder is not uploaded: ' $name
            }
            $taken = Test-Taken "$key/" $key
        } elseif ([IO.File]::Exists($file)) {
            $taken = Test-Taken $key $key
        } else {
            Fail '\ud30c\uc77c\uc774\ub098 \ud3f4\ub354\uac00 \uc544\ub2d8: ' 'neither a file nor a folder: ' $name
        }
        if ($taken) { Fail '\ubc84\ud0b7\uc5d0 \uc774\ubbf8 \uc788\uc74c: ' 'already in the bucket: ' $name }
    }
    foreach ($file in $files) {
        $to = "s3://$Bucket/$Prefix$([IO.Path]::GetFileName($file))"
        if ([IO.Directory]::Exists($file)) {
            $to += '/'
            Invoke-Aws @('s3', 'cp', '--recursive', '--no-follow-symlinks', '--only-show-errors', $file, $to)
        } else {
            Invoke-Aws @('s3', 'cp', '--only-show-errors', $file, $to)
        }
        Add-Told 'did' ((Word '\uc62c\ub9bc: ' 'uploaded: ') + $to)
    }
}

# ----------------------------------------------------------------------------

$Aws = @(Get-Command aws -CommandType Application -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -match '\.exe$' } | ForEach-Object { $_.Path })[0]
if (-not $Aws) {
    Fail 'aws.exe\uac00 \uc5c6\uc74c: https://aws.amazon.com/cli/' 'there is no aws.exe: https://aws.amazon.com/cli/'
}
$Verb = [string]$Given[0]
$At = [string]$Given[2]
$Rest = @($Given | Select-Object -Skip 3)
# PowerShell makes two arguments of one like `-a:b`: a name of that kind would
# move the ones after it, and so choose the folder that is written into.
$Counts = @{ list = 0; view = 1; tail = 1; info = 1; get = 2; delete = 1; put = [Math]::Max(1, $Rest.Count) }
if ($Given.Count -lt 3 -or $Given[1] -cne '--' -or $Counts[$Verb] -ne $Rest.Count) {
    Fail 'PowerShell\uc774 \ub098\ub204\ub294 \uc774\ub984\uc774\ub77c \uc4f8 \uc218 \uc5c6\uc74c' 'PowerShell takes that name apart'
}
# profile / bucket / prefix
$Parts = $At.Split([char[]]'/', 3)
$Profile_ = $Parts[0]
$Bucket = if ($Parts.Count -gt 1) { $Parts[1] } else { '' }
$Prefix = if ($Parts.Count -gt 2) { $Parts[2] } else { '' }
if ($Bucket -notmatch '^([A-Za-z0-9._][A-Za-z0-9._-]*)?\z') {
    Fail '\ubc84\ud0b7 \uc774\ub984\uc774 \uc544\ub2d8' 'not the name of a bucket'
}
Assert-NoAddress $Prefix
# Looking around says soon that a server is not there; a transfer keeps trying.
if (-not $env:AWS_MAX_ATTEMPTS -and @('list', 'view', 'tail', 'info') -ccontains $Verb) {
    $env:AWS_MAX_ATTEMPTS = '2'
}

switch ($Verb) {
    'list' {
        if ($At -eq '') { Show-Places } elseif ($Bucket -eq '') { Show-Buckets } else { Show-Folder }
    }
    'view' { Show-Object (Get-Key $Rest[0]) $false }
    'tail' { Show-End (Get-Key $Rest[0]) }
    'info' { Invoke-Aws @('s3api', 'head-object', "--bucket=$Bucket", "--key=$(Get-Key $Rest[0])", '--output', 'json') }
    'get' { Save-Row $Rest[0] $Rest[1] }
    'put' { Send-Files $Rest }
    'delete' {
        $key = Get-Key $Rest[0]
        $null = Read-Json @('s3api', 'delete-object', "--bucket=$Bucket", "--key=$key")
        Add-Told 'did' ((Word '\uc0ad\uc81c\ud568: ' 'deleted: ') + "s3://$Bucket/$key")
    }
    default { Fail 'unknown verb' 'unknown verb' }
}
