$ErrorActionPreference = 'Stop'
$App = 'Ego Desktop'
$Base = 'https://raw.githubusercontent.com/ego-blockchain/ego-blockchain-/founders'
$Modulus = '0ztQbXggleBRaOreivOVDHrwpHo/XVEvwHLCy/z2bQHUrh5CH6UkOkeO22pvucli4mnlJpRBdPvL08YdYUuD3CFkqRVl0K7kv4ezFabw90uuMHOo+s/XsL7LXG1vcgvlj7KBPn8dRDmJw3gy1C3ZtPzrTSv8137pJ0UAaebN5RUoqz46tKxVo43JEi/anXB+uFkveEBuM6HFfY2MnNNBzyA4P8e1j3u1MH71gTn4brVGJLMqfvYhqEe/QdfWr7ZTw66ILwAYOkSMBAFyGXptQnWW5T8yfSJObqj8QgHVM3EFWYtqjDZQU3t/ZJ5ffK+1/udW1l2j7cusP3B1wcmn8qRNCjWVT6TzunhvkNQCFtyj7/fYuQGTn1yGDKKVSquBbmwD/VQV9++wMLBu/ikGfonRHR1Jd9U2R0KzzQ0R5iCtwcNxUWVF66piB2whkUWBQwW7zEAgo+31BqenVZ+3nUho7Bxob6vLoge9qpRhSyU0nV6FDDDI9lza679T85VR'
$Founder = 'ego1yz4mwaut2q5rswqqs60zg9lmukr2sdm5pct0zw6n'
function Stop-Setup($m) { Write-Host "NOT SET UP: $m" -ForegroundColor Red; throw $m }

$me = [Security.Principal.WindowsIdentity]::GetCurrent()
if (-not ([Security.Principal.WindowsPrincipal]$me).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { Stop-Setup 'Open PowerShell with "Run as administrator" and paste the command again.' }
$data = Join-Path $env:APPDATA 'EgoMainnet'
if (-not (Test-Path "$data\p2p_identity.bin")) { Stop-Setup "The founder wallet folder $data is not on this Windows account." }
$list = Get-Content "$data\wallets.json" -Raw | ConvertFrom-Json
if (($list.wallets | Where-Object { $_.id -eq $list.active_id }).address -ne $Founder) { Stop-Setup "The founder wallet $Founder is not the active mainnet wallet on this Windows account." }
$old = Get-ItemProperty HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\* -ErrorAction SilentlyContinue | Where-Object { $_.DisplayName -eq 'Ego Desktop' -and [version]$_.DisplayVersion -le [version]'0.3.724' }
if ($old) { Stop-Setup 'The old testnet app "Ego Desktop" is still installed. Install Ego Desktop Testnet 0.3.725 from egoblockchain.com/download, start it, then paste this command again.' }

$dir = Join-Path $env:ProgramFiles 'EgoLaunch'
New-Item -ItemType Directory -Force $dir | Out-Null

$install = @'
$App = '@APP@'; $Base = '@BASE@'; $Modulus = '@MODULUS@'
$dir = Join-Path $env:ProgramFiles 'EgoLaunch'
$exe = Join-Path $env:ProgramFiles "$App\$App.exe"
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
function Write-Launch($m) { "$(Get-Date -Format s) $m" | Out-File "$dir\log.txt" -Append -Encoding utf8 }
function Test-Signed($file, $sig) {
  $rsa = New-Object Security.Cryptography.RSACryptoServiceProvider
  $rsa.FromXmlString("<RSAKeyValue><Modulus>$Modulus</Modulus><Exponent>AQAB</Exponent></RSAKeyValue>")
  $rsa.VerifyData([IO.File]::ReadAllBytes($file), 'SHA256', [IO.File]::ReadAllBytes($sig))
}
Write-Launch 'waiting for the final release'
while ($true) {
  try {
    $t = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    Invoke-WebRequest -UseBasicParsing "$Base/launch.txt?$t" -OutFile "$dir\launch.txt" -ErrorAction Stop
    Invoke-WebRequest -UseBasicParsing "$Base/launch.sig?$t" -OutFile "$dir\launch.sig" -ErrorAction Stop
    if (Test-Signed "$dir\launch.txt" "$dir\launch.sig") {
      $lines = Get-Content "$dir\launch.txt"
      $serial = [int](($lines | Where-Object { $_ -like 'serial *' }) -split ' ')[1]
      $done = 0; if (Test-Path "$dir\done.txt") { $done = [int](Get-Content "$dir\done.txt") }
      $win = $lines | Where-Object { $_ -like 'win *' }
      if ($serial -gt $done -and $win) {
        $part = $win -split ' '
        Write-Launch "release $serial found, downloading"
        Invoke-WebRequest -UseBasicParsing $part[2] -OutFile "$dir\ego.msi" -ErrorAction Stop
        if ((Get-FileHash "$dir\ego.msi" -Algorithm SHA256).Hash -ne $part[1]) { throw 'the installer does not match the signed list' }
        Stop-ScheduledTask -TaskName EgoLaunchNode -ErrorAction SilentlyContinue
        Get-Process | Where-Object { $_.Path -in $exe, (Join-Path $env:ProgramFiles 'Ego Desktop Mainnet\Ego Desktop Mainnet.exe') } | Stop-Process -Force
        Start-Sleep 5
        $p = Start-Process msiexec.exe -ArgumentList "/i `"$dir\ego.msi`" /qn /norestart /l*v `"$dir\msi.log`"" -Wait -PassThru
        if ($p.ExitCode -notin 0, 3010) { throw "the installer ended with code $($p.ExitCode)" }
        if (-not (Test-Path $exe)) { throw 'the app is missing after the install' }
        "$serial" | Out-File "$dir\done.txt" -Encoding ascii
        Write-Launch "release $serial installed"
      }
      if ((Test-Path "$dir\done.txt") -and (Get-ScheduledTask EgoLaunchNode).State -ne 'Running') { Start-ScheduledTask EgoLaunchNode; Write-Launch 'node started' }
    } else { Write-Launch 'the release list has a wrong signature, ignored' }
  } catch { if ("$_" -notmatch '404') { Write-Launch "will try again: $_" } }
  Start-Sleep 300
}
'@
$install = $install.Replace('@APP@', $App).Replace('@BASE@', $Base).Replace('@MODULUS@', $Modulus)
$install | Out-File "$dir\install.ps1" -Encoding utf8

$node = @'
$exe = Join-Path $env:ProgramFiles '@APP@\@APP@.exe'
Get-ChildItem Env: | Where-Object { $_.Name -like 'EGO_*' } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
while ($true) {
  if (Test-Path $exe) { Start-Process $exe -ArgumentList '--server' -WindowStyle Hidden -Wait }
  Start-Sleep 10
}
'@
$node.Replace('@APP@', $App) | Out-File "$dir\node.ps1" -Encoding utf8

Remove-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Run -Name EgoMainnet -ErrorAction SilentlyContinue
$set = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
$at = New-ScheduledTaskTrigger -AtLogOn -User $me.Name
foreach ($t in @(@('EgoLaunchInstall', 'install.ps1', 'Highest'), @('EgoLaunchNode', 'node.ps1', 'Limited'))) {
  $act = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$dir\$($t[1])`""
  $who = New-ScheduledTaskPrincipal -UserId $me.Name -LogonType Interactive -RunLevel $t[2]
  Stop-ScheduledTask -TaskName $t[0] -ErrorAction SilentlyContinue
  Register-ScheduledTask -TaskName $t[0] -Action $act -Trigger $at -Principal $who -Settings $set -Force | Out-Null
}
Start-ScheduledTask EgoLaunchInstall
Start-Sleep 8
if ((Get-ScheduledTask EgoLaunchInstall).State -ne 'Running') { Stop-Setup 'The background task did not start.' }
Write-Host 'READY. This PC will install Ego Desktop by itself when the final release is out. Keep it on, online and logged in.' -ForegroundColor Green
