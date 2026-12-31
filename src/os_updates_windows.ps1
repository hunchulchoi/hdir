if($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage'){exit 77}
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$o=[IO.StreamWriter]::new([Console]::OpenStandardOutput(),[Text.UTF8Encoding]::new($false))
$t="`t"
try{
$r=(New-Object -ComObject Microsoft.Update.Session).CreateUpdateSearcher().Search("IsInstalled=0 and IsHidden=0 and Type='Software'")
if($r.ResultCode -ne 2 -and $r.ResultCode -ne 3){throw "search result $($r.ResultCode)"}
$n=0
$s=0
foreach($u in $r.Updates){
$n++
$sec=[bool]$u.MsrcSeverity
foreach($c in $u.Categories){if($c.Name -eq 'Security Updates' -or $c.CategoryID -eq '0fa1201d-4330-4fa8-8ae9-b877473b6441'){$sec=$true}}
if($sec){$s++}
}
$o.WriteLine("@@hdir:updates$t$n$t$s")
}catch{
$e=$_.Exception
while($e.InnerException){$e=$e.InnerException}
$o.WriteLine("@@hdir:error$t$('{0:X8}' -f $e.HResult)$t$($e.Message -replace '[\x00-\x1f\x7f]',' ')")
}
$o.Flush()
