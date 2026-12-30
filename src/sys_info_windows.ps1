if($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage'){exit 77}
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$w=[PowerShell]::Create().AddScript({
$i=[Console]::OpenStandardInput()
try{$i=[IO.FileStream]::new($i.GetType().GetField('_handle',36).GetValue($i).DangerousGetHandle(),'Read',$false,1,$true)}catch{}
try{[void]$i.ReadAsync([byte[]]::new(1),0,1).Wait(40000)}catch{}
[Diagnostics.Process]::GetCurrentProcess().Kill()})
[void]$w.BeginInvoke()
$x=[PowerShell]::Create().AddScript({
foreach($d in [IO.DriveInfo]::GetDrives()){try{if(('Fixed','Removable') -contains $d.DriveType -and $d.IsReady){"$($d.Name)`t$($d.TotalSize)`t$($d.TotalFreeSpace)`t$($d.DriveFormat)`t$($d.VolumeLabel)"}}catch{}}})
$y=$x.BeginInvoke()
$o=[IO.StreamWriter]::new([Console]::OpenStandardOutput(),[Text.UTF8Encoding]::new($false))
$o.NewLine="`n"
$t="`t"
function S($n,$b){try{$v=@(& $b);$o.WriteLine("@@hdir:$n");foreach($l in $v){$o.WriteLine(($l -replace '[\x00-\x08\x0a-\x1f\x7f]',' '))}}catch{}}
$r=[Microsoft.Win32.Registry]::LocalMachine
S 'host' {$n=try{$r.OpenSubKey('SYSTEM\CurrentControlSet\Services\Tcpip\Parameters').GetValue('Hostname')}catch{};if($n){$n}else{[Environment]::MachineName}}
S 'os' {$v=$r.OpenSubKey('SOFTWARE\Microsoft\Windows NT\CurrentVersion')
foreach($n in 'ProductName','DisplayVersion','CurrentBuild','UBR','InstallationType'){"$n=$($v.GetValue($n))"}}
S 'arch' {$r.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment').GetValue('PROCESSOR_ARCHITECTURE')}
S 'up' {[long]([Diagnostics.Stopwatch]::GetTimestamp()/[Diagnostics.Stopwatch]::Frequency)}
S 'zone' {$z=[TimeZoneInfo]::Local;$n=[DateTime]::Now
"$([int]$z.GetUtcOffset($n).TotalMinutes)$t$(if($z.IsDaylightSavingTime($n)){$z.DaylightName}else{$z.StandardName})"}
S 'cpu' {$c=$r.OpenSubKey('HARDWARE\DESCRIPTION\System\CentralProcessor');$k=$c.OpenSubKey('0')
"$($c.SubKeyCount)$t$($k.GetValue('~MHz'))$t$($k.GetValue('ProcessorNameString'))"}
S 'mem' {[void][Reflection.Assembly]::LoadWithPartialName('Microsoft.VisualBasic')
$m=[Microsoft.VisualBasic.Devices.ComputerInfo]::new()
"$($m.TotalPhysicalMemory)$t$($m.AvailablePhysicalMemory)"}
S 'user' {[Environment]::UserName}
S 'shell' {$s=$r.OpenSubKey('SOFTWARE\OpenSSH');if($s){$s.GetValue('DefaultShell')}}
S 'locale' {[Globalization.CultureInfo]::CurrentCulture.Name}
S 'swap' {$n=$r.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management').GetValue('ExistingPageFiles')
if("$n"){foreach($p in [Diagnostics.PerformanceCounterCategory]::new('Paging File').ReadCategory()['% usage'].Values){if($p.InstanceName -eq '_Total'){"$($p.RawValue)$t$($p.Sample.BaseValue)$t$([Environment]::SystemPageSize)"}}}else{"0${t}0${t}0"}}
if($y.AsyncWaitHandle.WaitOne(5000)){S 'disk' {$x.EndInvoke($y)}}
S 'clock' {[DateTime]::Now.ToString('s')}
$o.WriteLine('@@hdir:end')
$o.Flush()
[Environment]::Exit(0)
