# Runs the whole installer, as the Player has it (player-script.sh), against a pretend PC in a temporary folder, on any OS:
#   pwsh -NoProfile -File deploy/test-install-run.ps1
# Windows' own commands are stand-ins that note what they are asked. Whatever the script does, nothing outside the host's own folders may
# change: the Player's program, standby and state are beside them and the screen's user needs to read them.
param([string]$Case, [string]$Root)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$sep = [IO.Path]::DirectorySeparatorChar

if ($Case) {   # the child: one run of the script
  $action, $fault = $Case.Split(':')
  $env:ProgramFiles = Join-Path $Root 'pf'; $env:ProgramData = Join-Path $Root 'pd'; $env:SystemRoot = Join-Path $Root 'win'
  $global:Log = Join-Path $Root 'touched.log'; $global:Fault = $fault; $global:Root = $Root
  New-PSDrive -Name HKLM -PSProvider FileSystem -Root (Join-Path $Root 'reg') | Out-Null
  $global:ServiceFile = Join-Path $Root 'service'
  function global:Start-Sleep { }
  # The faults "service", "nostart" and "nokey" are the new program's alone: the old one works.
  function global:Test-NewFault([string]$f) {
    $global:Fault -eq $f -and [IO.File]::ReadAllText((Join-Path $env:ProgramFiles 'Mestra/Remote/mestra-remote.exe')) -eq [IO.File]::ReadAllText((Join-Path $global:PkgDir 'mestra-remote.exe'))
  }
  $global:PkgDir = Join-Path $Root 'pkg'
  function global:icacls.exe { Add-Content -LiteralPath $global:Log -Value $args[0]; $global:LASTEXITCODE = 0 }
  function global:sc.exe {
    $global:LASTEXITCODE = 0
    if ($args[0] -eq 'config' -and $args[3] -eq 'disabled') { [IO.File]::WriteAllText("$global:ServiceFile.disabled", '') }
    if ($args[0] -eq 'delete' -and $global:Fault -eq 'undeletable') { $global:LASTEXITCODE = 5; return }
    if ($args[0] -eq 'delete') { Remove-Item -LiteralPath $global:ServiceFile }
    if ($args[0] -eq 'stop') { $global:State = 'Stopped' }
    if ($args[0] -eq 'description' -and (Test-NewFault 'service')) { $global:LASTEXITCODE = 5 }
    if ($args[0] -eq 'start' -and -not (Test-NewFault 'nostart')) {
      $global:State = 'Running'
      $data = Join-Path $env:ProgramData 'Mestra/Remote'
      Copy-Item -LiteralPath (Join-Path $data 'host.conf') -Destination (Join-Path $data 'host.serial')   # it has taken this config
      if (-not (Test-NewFault 'nokey')) { [IO.File]::WriteAllText((Join-Path $data 'host.pub'), ('A' * 43)) }
      Add-Content -LiteralPath "$global:ServiceFile.ran" -Value ([IO.File]::ReadAllText((Join-Path $env:ProgramFiles 'Mestra/Remote/mestra-remote.exe')))
    }
  }
  function global:Get-CimInstance($Class, $Filter, $ErrorAction) {
    if ($Class -eq 'Win32_Service' -and (Test-Path -LiteralPath $global:ServiceFile)) {
      [pscustomobject]@{ State = $global:State; PathName = [IO.File]::ReadAllText($global:ServiceFile) }
    }
  }
  function global:New-Service($Name, $BinaryPathName, $DisplayName, $StartupType) { Add-Content -LiteralPath "$global:ServiceFile.made" -Value $Name; [IO.File]::WriteAllText($global:ServiceFile, $BinaryPathName) ; $global:State = 'Stopped' }
  $global:State = 'Running'
  # The firewall: one line for each rule, and whether the service was there when it was made.
  $global:RulesFile = Join-Path $Root 'rules'
  function global:Set-Service($Name, $StartupType) { if (Test-Path -LiteralPath "$global:ServiceFile.disabled") { Remove-Item -LiteralPath "$global:ServiceFile.disabled" } }
  function global:Get-NetFirewallRule { if (Test-Path -LiteralPath $global:RulesFile) { Get-Content -LiteralPath $global:RulesFile } }
  function global:Remove-NetFirewallRule {
    $gone = @($input)
    if ($gone.Count -eq 0) { throw 'asked to remove no rule in particular' }
    $left = @(Get-Content -LiteralPath $global:RulesFile | Where-Object { $_ -notin $gone })
    Remove-Item -LiteralPath $global:RulesFile
    if ($left.Count -gt 0) { Set-Content -LiteralPath $global:RulesFile -Value $left }
  }
  function global:New-NetFirewallRule($Group, $DisplayName) {
    if ($global:Fault -eq 'firewall') { throw 'the firewall service is off' }
    Add-Content -LiteralPath $global:RulesFile -Value "$DisplayName $(if (Test-Path -LiteralPath $global:ServiceFile) { 'beside' } else { 'before' }) the service $([guid]::NewGuid())"
  }
  # The registry: a key is a folder and a value a file in it. As there, New-Item -Force empties a key that exists.
  function global:New-Item([string]$Path, $ItemType, [switch]$Force) {
    if ($Path -like 'HKLM:*' -and (Test-Path $Path)) { Microsoft.PowerShell.Management\Remove-Item -Path $Path -Recurse -Force }
    Microsoft.PowerShell.Management\New-Item -Path $Path -ItemType Directory -Force:$Force
  }
  function global:Get-ItemProperty([string]$Path, $Name, $ErrorAction) {
    if (Test-Path "$Path/$Name") { [pscustomobject]@{ $Name = (Get-Content -Path "$Path/$Name") } }   # nothing at all when it is missing
  }
  function global:Set-ItemProperty([string]$Path, $Name, $Value) { Set-Content -Path "$Path/$Name" -Value "$Value" }
  function global:Remove-ItemProperty([string]$Path, $Name, $ErrorAction) { if (Test-Path "$Path/$Name") { Remove-Item -Path "$Path/$Name" } }
  function global:Get-AuthenticodeSignature { if ($global:Fault -eq 'unsigned') { [pscustomobject]@{ Status = 'NotSigned'; SignerCertificate = $null } } else { [pscustomobject]@{ Status = 'Valid'; SignerCertificate = [pscustomobject]@{ Thumbprint = 'AB' } } } }
  # Owners by SID, as on a Windows in any language. The fault "owner" makes the shared folder someone else's, "open" lets users write in it.
  function global:Get-Acl($LiteralPath) {
    $shared = (Split-Path $LiteralPath -Leaf) -eq 'Mestra'
    $mine = $LiteralPath -eq (Join-Path $env:ProgramData 'Mestra/Remote')
    $own = if (($global:Fault -eq 'owner' -and $shared) -or ($global:Fault -eq 'state' -and $mine)) { 'S-1-5-21-1-2-3-1001' } elseif ($shared) { 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464' } else { 'S-1-5-18' }
    $mask = if ($global:Fault -eq 'open' -and $shared) { 0x1301BF } else { 0x1200A9 }
    $acl = [pscustomobject]@{ O = $own; M = $mask }
    $acl | Add-Member ScriptMethod GetOwner { param($t) [pscustomobject]@{ Value = $this.O } }
    $acl | Add-Member ScriptMethod GetAccessRules { param($a, $b, $t) [pscustomobject]@{ AccessControlType = 'Allow'; PropagationFlags = 0; FileSystemRights = $this.M; IdentityReference = [pscustomobject]@{ Value = 'S-1-5-32-545' } } }
    $acl
  }
  $a = @{ Action = $action }
  if ($action -eq 'Install') { $a += @{ PackageDir = (Join-Path $Root 'pkg'); ExpectedSha256 = (Get-FileHash -LiteralPath (Join-Path $Root 'pkg/mestra-remote.exe')).Hash; SignerThumbprint = 'ab' } }
  . (Join-Path $Root 'script.ps1') @a
  exit $LASTEXITCODE   # the script's own exit ends only the script
}

$fail = 0
function Check([string]$name, $got, $want) {
  if ("$got" -ne "$want") { Write-Output "FAIL $name : got '$got' want '$want'"; $script:fail++ } else { Write-Output "ok   $name" }
}
function Put([string]$path, [string]$text) { New-Item -ItemType Directory -Force (Split-Path $path) | Out-Null; [IO.File]::WriteAllText($path, $text) }
# Every file and folder that is not the host's, with what is in it.
function Snapshot {
  $own = @('pf/Mestra/Remote', 'pd/Mestra/Remote') + @($profiles | ForEach-Object { "$_/MestraRemote" })
  (Get-ChildItem -LiteralPath $pc -Recurse -Force | ForEach-Object {
    $rel = $_.FullName.Substring($pc.Length + 1).Replace($sep, '/')
    if ($rel -notmatch '^(pf|pd|win)/' -or ($own | Where-Object { $rel -eq $_ -or $rel.StartsWith("$_/") })) { return }
    if ($_.PSIsContainer) { $rel } else { "$rel=" + [IO.File]::ReadAllText($_.FullName) }
  } | Sort-Object) -join "`n"
}
function Run([string]$case) {
  $out = & (Get-Process -Id $PID).Path -NoProfile -File $PSCommandPath -Case $case -Root $pc 2>&1
  return ($out | Select-Object -Last 1 | Out-String).Trim()
}
function Touched { if (Test-Path "$pc/touched.log") { @(Get-Content "$pc/touched.log" | ForEach-Object { $_.Substring($pc.Length + 1).Replace($sep, '/') } | Where-Object { $_ -notmatch '^p[fd]/Mestra/Remote(/|$)' }) } }

$profiles = 'win/ServiceProfiles/LocalService/AppData/Roaming', 'win/ServiceProfiles/LocalService/AppData/Local', 'win/System32/config/systemprofile/AppData/Roaming', 'win/System32/config/systemprofile/AppData/Local'
$pc = (New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ("mrrun-" + [guid]::NewGuid().ToString('N')))).FullName
try {
  $text = (& sh (Join-Path $PSScriptRoot 'player-script.sh')) -join "`n"
  $said = $text.Replace("`n  Assert-Caller`n", "`n")   # Windows identities are Windows' only
  # The program's version is in its Windows resource.
  $said = $said.Replace('(Get-Item -LiteralPath $srcExe).VersionInfo.ProductVersion', "'1.5.5-mestra.2'").Replace('(Get-Item -LiteralPath $srcExe).VersionInfo.ProductName', "`$(if (`$global:Fault -eq 'other') { 'Mestra Player' } else { 'Mestra Remote' })").Replace('(Get-Item $Exe).VersionInfo.ProductVersion', "'1.5.5-mestra.2'")
  Check 'the stand-ins fit the script' ([regex]::Matches($said, 'Assert-Caller|VersionInfo').Count) 1
  Put "$pc/script.ps1" $said
  New-Item -ItemType Directory "$pc/reg/SOFTWARE" | Out-Null
  foreach ($f in 'mestra-remote.exe', 'host.conf', 'NOTICE', 'LICENCE', 'SOURCE-OFFER.md', 'MODIFICATIONS.md', 'THIRD-PARTY-LICENCES.txt') { Put "$pc/pkg/$f" "new $f" }
  # The Player, installed and in use.
  foreach ($f in 'pf/Mestra/Player/mestra-player.exe', 'pf/Mestra/Standby/standby.exe', 'pf/Mestra/Runtime/1/webview.dll', 'pd/Mestra/Player/device.key', 'pd/Mestra/scripts/task.ps1') { Put "$pc/$f" $f }
  foreach ($p in $profiles) { Put "$pc/$p/Other/keep.txt" 'another program' }
  $before = Snapshot

  foreach ($c in 'owner', 'open') {
    Check "refuses shared folders when $c" ((Run "Install:$c") -match '"ok":false.*can.{1,6}t be used') 'True'
    Check "and leaves them alone ($c)" ((Snapshot) -eq $before -and -not (Touched)) 'True'
  }
  Check 'refuses an unsigned program' ((Run 'Install:unsigned') -match '"ok":false.*signature') 'True'
  Check 'and leaves no stage' @(Get-ChildItem "$pc/pf/Mestra/Remote" -Force).Count 0
  Check 'a first install that fails has nothing to put back' ((Run 'Install:nostart') -match '"detail":"the service did not start"') 'True'
  Check 'and raises no version floor' (Test-Path "$pc/reg/SOFTWARE/MestraRemoteFloor/MinVersion") 'False'
  Check 'an uninstall clears it' ((Run 'Uninstall:') -match '"ok":true') 'True'
  foreach ($n in 'service.made', 'reg/SOFTWARE/MestraRemoteFloor') { Remove-Item -LiteralPath "$pc/$n" -Recurse }
  foreach ($n in 1, 2) {
    Check "install $n" (Run 'Install:') '{"action":"Install","ok":true,"detail":"installed and running"}'
    Check "the host is there $n" ([IO.File]::ReadAllText("$pc/pf/Mestra/Remote/mestra-remote.exe")) 'new mestra-remote.exe'
    Check "and no stage $n" @(Get-ChildItem "$pc/pf/Mestra/Remote" -Filter 'stage-*' -Force).Count 0
    Check "nothing else changed $n" ((Snapshot) -eq $before) 'True'
    Check "no other folder's access changed $n" (Touched) ''
    $rules = @(Get-Content "$pc/rules")
    Check "the firewall has the host's four rules $n" $rules.Count 4
    if ($n -eq 1) { Check 'and had them before the service was there' @($rules -match 'before the service').Count 4 }
  }
  # A deleted service stays until the last program that looks at it has closed it, and can't be made again before that.
  Check 'an update keeps the service' @(Get-Content "$pc/service.made").Count 1
  # An update that can't be done leaves the host that is there, with its service and rules.
  foreach ($c in 'unsigned', 'other', 'state', 'firewall') {
    Check "an update refused: $c" ((Run "Install:$c") -match '"ok":false') 'True'
    Check "leaves the service ($c)" (Test-Path "$pc/service") 'True'
    Check "and the rules ($c)" @(Get-Content "$pc/rules").Count 4
  }
  # One that fails once the old host was stopped puts it back, whole and running, with the config it can take. The next one works.
  foreach ($c in @('service', 'old'), @('nostart', 'old'), @('nokey', 'new')) {
    $fault, $conf = $c
    foreach ($f in 'mestra-remote.exe', 'host.conf', 'NOTICE') { Put "$pc/pf.old/$f" ([IO.File]::ReadAllText("$pc/pkg/$f")); Put "$pc/pkg/$f" "$fault $f" }
    Check "an update that fails: $fault" ((Run "Install:$fault") -match '"ok":false,"detail":"the old host is back: ') 'True'
    Check "the old program is back ($fault)" ([IO.File]::ReadAllText("$pc/pf/Mestra/Remote/mestra-remote.exe")) ([IO.File]::ReadAllText("$pc/pf.old/mestra-remote.exe"))
    Check "and runs ($fault)" (Get-Content "$pc/service.ran" | Select-Object -Last 1) ([IO.File]::ReadAllText("$pc/pf.old/mestra-remote.exe"))
    Check "with its documents ($fault)" ([IO.File]::ReadAllText("$pc/pf/Mestra/Remote/NOTICE")) ([IO.File]::ReadAllText("$pc/pf.old/NOTICE"))
    Check "and the $conf config ($fault)" ([IO.File]::ReadAllText("$pc/pd/Mestra/Remote/host.conf")) $(if ($conf -eq 'old') { [IO.File]::ReadAllText("$pc/pf.old/host.conf") } else { "$fault host.conf" })
    Check "and no stage ($fault)" @(Get-ChildItem "$pc/pf/Mestra/Remote" -Filter 'stage-*' -Force).Count 0
    Check "the next one works ($fault)" ((Run 'Install:') -match '"ok":true') 'True'
  }
  [IO.Directory]::Delete("$pc/pf.old", $true)
  # A service that can't be deleted is off, and an install puts it back to work.
  Check "an uninstall that can't delete the service says so" ((Run 'Uninstall:undeletable') -match '"ok":false') 'True'
  Check 'the service is disabled' (Test-Path "$pc/service.disabled") 'True'
  Check 'and what the Player looks at is there' (Test-Path "$pc/pf/Mestra/Remote") 'True'
  Check 'an install brings it back' ((Run 'Install:') -match '"ok":true') 'True'
  Check 'and enables it' (Test-Path "$pc/service.disabled") 'False'
  # The host's key and logs, and a link planted there that leads to the Player.
  foreach ($p in $profiles) { Put "$pc/$p/MestraRemote/config/key" 'private' }
  New-Item -ItemType SymbolicLink -Path "$pc/$($profiles[0])/MestraRemote/log" -Target "$pc/pf/Mestra/Player" | Out-Null
  foreach ($n in 1, 2) {
    Check "uninstall $n" (Run 'Uninstall:') '{"action":"Uninstall","ok":true,"detail":"removed"}'
    Check "nothing else changed by it $n" ((Snapshot) -eq $before) 'True'
    Check "no other folder's access changed by it $n" (Touched) ''
    Check "nothing of the host is left $n" @(@('pf/Mestra/Remote', 'pd/Mestra/Remote') + @($profiles | ForEach-Object { "$_/MestraRemote" }) | Where-Object { Test-Path "$pc/$_" }).Count 0
  }
  # A file that can't be deleted stops an uninstall after the record of used tickets has gone. The next install still holds.
  $floor = "$pc/reg/SOFTWARE/MestraRemoteFloor"
  Check 'the version floor outlives an uninstall' (Get-Content "$floor/MinVersion") '1.5.5-mestra.2'
  Check 'install again' ((Run 'Install:') -match '"ok":true') 'True'
  Check 'the uninstall time is used up' (Test-Path "$floor/UninstalledAt") 'False'
  $stuck = "$pc/$($profiles[0])/MestraRemote/log"
  Put "$stuck/host.log" 'in use'
  & chmod 500 $stuck
  Check 'an uninstall that is stopped says so' ((Run 'Uninstall:') -match '"ok":false') 'True'
  & chmod 700 $stuck
  Check 'the private key is still there, and so is what the Player looks at' (Test-Path "$pc/pf/Mestra/Remote") 'True'
  & chmod 500 "$pc/pf/Mestra/Remote"
  Check 'stopped again, at the last folder' ((Run 'Uninstall:') -match '"ok":false') 'True'
  & chmod 700 "$pc/pf/Mestra/Remote"
  Check 'the record of used tickets has gone' (Test-Path "$pc/pd/Mestra/Remote") 'False'
  Check 'it left its time' (Test-Path "$floor/UninstalledAt") 'True'
  Check 'install after it' ((Run 'Install:') -match '"ok":true') 'True'
  Check 'which holds back tickets' (Test-Path "$pc/pd/Mestra/Remote/hold-until") 'True'
} finally { [IO.Directory]::Delete($pc, $true) }
if ($fail -gt 0) { exit 1 }
