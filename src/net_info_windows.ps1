if($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage'){exit 77}
$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
$w=[PowerShell]::Create().AddScript({
$i=[Console]::OpenStandardInput()
try{$i=[IO.FileStream]::new($i.GetType().GetField('_handle',36).GetValue($i).DangerousGetHandle(),'Read',$false,1,$true)}catch{}
try{[void]$i.ReadAsync([byte[]]::new(1),0,1).Wait(40000)}catch{}
[Diagnostics.Process]::GetCurrentProcess().Kill()})
[void]$w.BeginInvoke()
$o=[IO.StreamWriter]::new([Console]::OpenStandardOutput(),[Text.UTF8Encoding]::new($false))
$o.NewLine="`n"
$t="`t"
function W($l){$o.WriteLine(($l -replace '[\x00-\x08\x0a-\x1f\x7f]',' '))}
W '@@hdir:net'
foreach($a in [Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()){
$p=try{$a.GetIPProperties()}catch{}
$m=try{$p.GetIPv4Properties().Mtu}catch{try{$p.GetIPv6Properties().Mtu}catch{}}
$s=try{$a.GetIPStatistics()}catch{}
W "a$t$([int]$a.NetworkInterfaceType)$t$([int]($a.OperationalStatus -eq 'Up'))$t$m$t$([BitConverter]::ToString($a.GetPhysicalAddress().GetAddressBytes()))$t$($s.BytesReceived)$t$($s.BytesSent)$t$($a.Name)"
foreach($u in $p.UnicastAddresses){W "u$t$($u.Address)/$($u.PrefixLength)"}
foreach($g in $p.GatewayAddresses){W "g$t$($g.Address)"}
foreach($d in $p.DnsAddresses){W "d$t$d"}
}
foreach($d in '203.0.113.1','2001:db8::1'){
try{$d=[Net.IPAddress]$d
$k=[Net.Sockets.Socket]::new($d.AddressFamily,'Dgram','Udp')
$k.Connect($d,9)
W "w$t$($k.LocalEndPoint.Address)"
$k.Close()}catch{}
}
W '@@hdir:end'
$o.Flush()
[Environment]::Exit(0)
