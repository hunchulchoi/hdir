if($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage'){exit 77}
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$o=[IO.StreamWriter]::new([Console]::OpenStandardOutput(),[Text.UTF8Encoding]::new($false))
$o.NewLine="`n"
$t="`t"
$c=[Diagnostics.PerformanceCounterCategory]
function S($name,$body){
$o.WriteLine("@@hdir:$name")
try{& $body|%{$o.WriteLine(($_ -replace '[\x00-\x08\x0a-\x1f\x7f]',' '))}}catch{$o.WriteLine("@@hdir:failed-$name")}
}
function K($n){$c::new($n).ReadCategory()}
$g=@{}
$w=[PowerShell]::Create().AddScript({
$i=[Console]::OpenStandardInput()
try{$i=[IO.FileStream]::new($i.GetType().GetField('_handle',36).GetValue($i).DangerousGetHandle(),'Read',$false,1,$true)}catch{}
try{[void]$i.ReadAsync([byte[]]::new(1),0,1).Wait(900000)}catch{}
[Diagnostics.Process]::GetCurrentProcess().Kill()})
[void]$w.BeginInvoke()
try{[void](K 'Processor Information');[void](K 'Process')}catch{}
while(1){
S 'cpu' {foreach($v in (K 'Processor Information')['% processor time'].Values){if($v.InstanceName -notlike '*_Total'){"$($v.InstanceName)$t$($v.RawValue)$t$($v.Sample.TimeStamp100nSec)"}}}
S 'mem' {
[void][Reflection.Assembly]::LoadWithPartialName('Microsoft.VisualBasic')
$m=[Microsoft.VisualBasic.Devices.ComputerInfo]::new()
"$($m.TotalPhysicalMemory)$t$($m.AvailablePhysicalMemory)"}
S 'swap' {foreach($v in (K 'Paging File')['% usage'].Values){if($v.InstanceName -eq '_Total'){"$($v.RawValue)$t$($v.Sample.BaseValue)$t$([Environment]::SystemPageSize)"}}}
S 'disk' {foreach($d in [IO.DriveInfo]::GetDrives()){if(('Fixed','Removable') -contains $d.DriveType -and $d.IsReady){"$($d.Name)$t$($d.TotalSize)$t$($d.TotalFreeSpace)$t$($d.VolumeLabel)"}}}
S 'clock' {[Diagnostics.Stopwatch]::GetTimestamp()/[double][Diagnostics.Stopwatch]::Frequency}
S 'net' {foreach($n in [Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()){if($n.OperationalStatus -eq 'Up' -and $n.NetworkInterfaceType -notmatch 'Tunnel|Loopback' -and "$($n.GetPhysicalAddress())"){$s=$n.GetIPStatistics();"$($s.BytesReceived)$t$($s.BytesSent)$t$($n.Name)"}}}
S 'ps' {
$u=@{}
$l=@{}
$h=@{}
$w=@{}
try{$k=K 'Process';$i=$k['id process'];$j=$k['creating process id'];foreach($v in $k['% processor time'].Values){$n=$v.InstanceName;$d=[int]$i[$n].RawValue;$u[$d]=$v.RawValue;$w[$d]=[int]$j[$n].RawValue}}catch{}
foreach($p in [Diagnostics.Process]::GetProcesses()){if($p.Id){
$x=$u[$p.Id]
if($null -eq $x){$x=$p.TotalProcessorTime.Ticks}
$k="$($p.Id) $($p.ProcessName)"
$z=''
if($g[$k]){$l[$k]=1}else{try{$z=$p.get_StartTime().ToFileTimeUtc()}catch{$l[$k]=1}}
$h[$p.Id]=$z
"$($p.Id)$t$x$t$($p.WorkingSet64)$t$($p.ProcessName)$t$z"}}
$global:g=$l
$global:own=if($w[$PID]){for($d=$PID;$d;$d=$x){$d;$x=$w[$d];$w.Remove($d)
if(!$x -or !$h[$d] -or !$h.ContainsKey($x) -or $h[$x] -gt $h[$d]){$x=0}}}}
S 'own' {$own}
$o.WriteLine('@@hdir:end')
$o.Flush()
[Threading.Thread]::Sleep(2000)
}
