if($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage'){exit 77}
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$env:c28fc6f98a2c44abbbd89d6a3037d0d9_POSIX_FD_STATE=$null
$o=[IO.StreamWriter]::new([Console]::OpenStandardOutput(),[Text.UTF8Encoding]::new($false))
$o.NewLine="`n"
$o.WriteLine('@@hdir:names')
foreach($p in [Diagnostics.Process]::GetProcesses()){
$z=try{$p.get_StartTime().ToFileTimeUtc()}catch{''}
$o.WriteLine("$($p.Id)`t$($p.ProcessName -replace '[\x00-\x1f\x7f]',' ')`t$z")}
$o.WriteLine('@@hdir:netstat')
foreach($l in (& "$env:SystemRoot\System32\netstat.exe" -ano)){$o.WriteLine($l)}
if($LASTEXITCODE){$o.WriteLine('@@hdir:failed-netstat')}
$o.WriteLine('@@hdir:end')
$o.Flush()
exit 0
