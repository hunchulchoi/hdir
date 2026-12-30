if($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage'){exit 77}
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$o=[IO.StreamWriter]::new([Console]::OpenStandardOutput(),[Text.UTF8Encoding]::new($false))
$o.NewLine="`n"
function Say($t){$o.WriteLine("@@hdir:$t");$o.Flush();exit 0}
$name=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{name}'))
$flags=[Reflection.BindingFlags]'Static,Instance,NonPublic,Public'
$ask=[Diagnostics.Process].Assembly.GetType('Microsoft.Win32.NativeMethods').GetMethod('NtQueryInformationProcess',$flags)
$type=$ask.GetParameters()[2].ParameterType
function Critical($p){
$i=[Activator]::CreateInstance($type,$true)
if($ask.Invoke($null,@([Microsoft.Win32.SafeHandles.SafeProcessHandle]::new($p.get_Handle(),$false),29,$i,4,$null))){throw 'not answered'}
$type.GetField('ExitStatus',$flags).GetValue($i) -ne 0}
try{$p=[Diagnostics.Process]::GetProcessById({pid})}catch{Say 'gone'}
try{
[void]$p.get_Handle()
$now=$p.get_ProcessName()
if($now -cne $name -or $p.get_StartTime().ToFileTimeUtc() -ne {start}){Say 'changed'}
}catch{
if($_.Exception.GetBaseException() -is [InvalidOperationException]){Say 'gone'}
Say 'denied'}
try{$c=Critical $p}catch{Say 'unknown'}
if($c -ne $false){Say 'critical'}
try{$p.Kill()}catch{
if($_.Exception.GetBaseException() -is [InvalidOperationException]){Say 'gone'}
Say 'denied'}
if($p.WaitForExit(5000)){Say 'ended'}
Say 'asked'
