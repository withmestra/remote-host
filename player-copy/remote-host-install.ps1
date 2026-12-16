<#
.SYNOPSIS
  Installs or removes the Mestra Remote host. Run by the Mestra Player's updater (as SYSTEM) when an owner enables or disables
  Remote. It is never part of the Player installer. See installer-spec.md.
.PARAMETER Action
  Install or Uninstall. Both are idempotent.
.PARAMETER PackageDir
  Install only: folder holding mestra-remote.exe, host.conf and the five licence documents (NOTICE, LICENCE, SOURCE-OFFER.md,
  MODIFICATIONS.md, THIRD-PARTY-LICENCES.txt). The folder is copied first and everything is checked on the copy.
.PARAMETER ExpectedSha256
  Install only: SHA-256 of mestra-remote.exe from the release manifest.
.PARAMETER SignerThumbprint
  Install only: thumbprint of the Mestra publisher certificate the exe must be signed with.
.PARAMETER ApprovedRollback
  Install only: the manifest marks this build as an approved rollback, so a lower version than the floor is allowed.
.PARAMETER AllowAdministrator
  Manual runs only: accept an elevated administrator instead of SYSTEM.
.OUTPUTS
  One JSON line on stdout: {"action":..,"ok":..,"detail":..}. Exit code 0 only when the end state is verified.
#>
[CmdletBinding()]
param(
  [Parameter(Mandatory)][ValidateSet('Install', 'Uninstall')][string]$Action,
  [string]$PackageDir,
  [string]$ExpectedSha256,
  [string]$SignerThumbprint,
  [switch]$ApprovedRollback,
  [switch]$AllowAdministrator
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
# Pure helpers for install-mestra-remote.ps1, in their own file so deploy/test-install-logic.ps1 can run them on any OS.

# "1.5.5-mestra.2" or "1.5.5.2" -> [version]. Anything else is refused ($null), never guessed.
function ConvertTo-HostVersion([string]$text) {
  if ($text -match '^(\d+)\.(\d+)\.(\d+)-mestra\.(\d+)$') { return [version]"$($Matches[1]).$($Matches[2]).$($Matches[3]).$($Matches[4])" }
  if ($text -match '^(\d+)\.(\d+)\.(\d+)\.(\d+)$') { return [version]$text }
  return $null
}

# Refuse a build older than the floor (the highest version ever installed here) unless the caller says it is an approved rollback.
function Test-VersionAllowed([version]$candidate, [version]$floor, [bool]$approvedRollback) {
  if ($null -eq $candidate) { return $false }
  if ($null -eq $floor) { return $true }
  if ($candidate -ge $floor) { return $true }
  return $approvedRollback
}

# After a disable, a ticket captured before it can live this long (lifetime cap + skew both ways + margin; mestra-host state::WINDOW).
$script:HoldWindowSeconds = 3900

# What the new state folder must carry. $lastUninstallUnix is $null when this screen never had the host removed.
# Returns @{ InstallOk = bool; HoldUntil = int64 or $null }.
function Get-StateMarkers($lastUninstallUnix, [int64]$nowUnix, [bool]$stateDirExisted) {
  if ($stateDirExisted) { return @{ InstallOk = $false; HoldUntil = $null } }   # an upgrade keeps its record
  $hold = $null
  if ($null -ne $lastUninstallUnix) {
    $until = [int64]$lastUninstallUnix + $script:HoldWindowSeconds
    if ($nowUnix -lt $until) { $hold = $until }
  }
  return @{ InstallOk = $true; HoldUntil = $hold }
}

# A registry value, or nothing when the value or its key is not there: strict mode throws on a property of nothing.
function Get-RegValue([string]$key, [string]$name) {
  $item = Get-ItemProperty -Path $key -Name $name -ErrorAction SilentlyContinue
  if ($null -ne $item) { $item.$name }
}

# Makes a registry key and keeps what is in one that is there: New-Item -Force empties it.
function Ensure-Key([string]$path) { if (-not (Test-Path $path)) { New-Item -Path $path -Force | Out-Null } }

# How long an install waits for the host's public key after the service runs.
$script:HostKeyWaitSeconds = 60

# host.pub holds one 32-byte key as base64url without padding (43 characters; mestra-host/src/hostkey.rs).
function Test-HostKeyFile([string]$path) {
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return $false }
  return ([string](Get-Content -LiteralPath $path -TotalCount 1)) -cmatch '^[A-Za-z0-9_-]{43}$'
}

# The folders this script shares with the Player: %ProgramFiles%\Mestra holds the Player, which the screen's own user must be able to read
# and run, and %ProgramData%\Mestra its state and device key. They are checked and never made, changed, taken over or deleted here.
# Everything is compared by SID: an owner's name is in the language of the Windows.
$script:TrustedSids = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')   # SYSTEM, Administrators, TrustedInstaller
# The rights that let a holder change a folder or what is in it (as player/cmd/mestra-setup/secure.go has them).
$script:WriteRights = 0x2 -bor 0x4 -bor 0x10 -bor 0x40 -bor 0x100 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x2000000 -bor 0x10000000 -bor 0x40000000

# Why a folder can't be trusted, or '' when it can. $f: Exists, IsDir, Reparse, Owner (SID), Aces (Allow, InheritOnly, Mask, Sid).
function Get-DirProblem($f, [bool]$checkAces) {
  if (-not $f.Exists) { return 'it is not there' }
  if ($f.Reparse) { return 'it is a link' }
  if (-not $f.IsDir) { return 'it is not a folder' }
  if ($f.Owner -notin $script:TrustedSids) { return "it belongs to $($f.Owner)" }
  if ($checkAces) {
    foreach ($a in $f.Aces) {
      if ($a.Allow -and -not $a.InheritOnly -and ($a.Mask -band $script:WriteRights) -ne 0 -and $a.Sid -notin $script:TrustedSids) { return "$($a.Sid) may change it" }
    }
  }
  return ''
}

$script:RequiredDocs = @('NOTICE', 'LICENCE', 'SOURCE-OFFER.md', 'MODIFICATIONS.md', 'THIRD-PARTY-LICENCES.txt')

function Get-MissingDocs([string]$dir) {
  return @($script:RequiredDocs | Where-Object { -not (Test-Path -LiteralPath (Join-Path $dir $_) -PathType Leaf) -or ((Get-Item -LiteralPath (Join-Path $dir $_)).Length -eq 0) })
}

# Ends one of our processes. The list it came from is a moment old: the process may have ended by itself since (the service says "stopped" just
# before its process goes), and that is not an error; its id may even belong to another program by now, which must be left alone. So the id is
# looked up once, the process it finds must be the program at $exe, and that same object is the one stopped. Any other failure, such as a refusal
# while it is still there, is an error. $stop is the way to stop it, so that a test can refuse.
function Stop-OurProcess([int]$id, [string]$exe, [scriptblock]$stop = { param($p) $p.Kill() }) {
  $p = Get-Process -Id $id -ErrorAction SilentlyContinue
  if (-not $p) { return }
  $path = try { $p.Path } catch { $null }
  if (-not $path -or $path -ne $exe) { return }
  try {
    & $stop $p
  } catch {
    $p.Refresh()
    if (-not $p.HasExited) { throw }
  }
}

$ServiceName = 'MestraRemote'
$DisplayName = 'Mestra Remote'
$MestraRoot  = Join-Path $env:ProgramData 'Mestra'
$ProgRoot    = Join-Path $env:ProgramFiles 'Mestra'
$ProgDir     = Join-Path $ProgRoot 'Remote'
$DataDir     = Join-Path $MestraRoot 'Remote'
# What the host writes as LocalSystem: its identity key, config and logs, under the app name. `Config::patch` sends the SYSTEM profile's
# path to LocalService's, so that is where they are; both are cleared.
$ProfileDirs = @(foreach ($root in 'ServiceProfiles\LocalService', 'System32\config\systemprofile') {
  foreach ($sub in 'AppData\Roaming', 'AppData\Local') { Join-Path $env:SystemRoot "$root\$sub\MestraRemote" }
})
$Exe         = Join-Path $ProgDir 'mestra-remote.exe'
$RegKey      = 'HKLM:\SOFTWARE\MestraRemote'
# The floor and the last uninstall time live outside the key the uninstall removes (review 1.5, 5.3).
$FloorKey    = 'HKLM:\SOFTWARE\MestraRemoteFloor'
$FwGroup     = 'Mestra Remote'

function Done([bool]$ok, [string]$detail) {
  [pscustomobject]@{ action = $Action; ok = $ok; detail = $detail } | ConvertTo-Json -Compress
  exit ($(if ($ok) { 0 } else { 1 }))
}

function Now-Unix { [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() }

function Assert-Caller {
  $id = [Security.Principal.WindowsIdentity]::GetCurrent()
  if ($id.User.Value -eq 'S-1-5-18') { return }
  if ($AllowAdministrator -and (New-Object Security.Principal.WindowsPrincipal $id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { return }
  Done $false 'must run as SYSTEM (the Player); -AllowAdministrator is for manual runs'
}

# Run a native command and fail on a non-zero exit. Arguments are passed as an array, so PowerShell quotes each one.
function Invoke-Native([string]$file, [string[]]$arguments) {
  $out = & $file @arguments 2>&1
  if ($LASTEXITCODE -ne 0) { throw "$file $($arguments -join ' ') failed ($LASTEXITCODE): $out" }
}

function Get-DirFacts([string]$path) {
  $item = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
  if (-not $item) { return @{ Exists = $false } }
  $sid = [Security.Principal.SecurityIdentifier]
  $acl = Get-Acl -LiteralPath $path
  return @{
    Exists = $true; IsDir = [bool]$item.PSIsContainer; Reparse = [bool]($item.Attributes -band [IO.FileAttributes]::ReparsePoint)
    Owner = $acl.GetOwner($sid).Value
    Aces = @($acl.GetAccessRules($true, $true, $sid) | ForEach-Object {
      @{ Allow = $_.AccessControlType -eq 'Allow'; InheritOnly = [bool]([int]$_.PropagationFlags -band 2); Mask = [int]$_.FileSystemRights; Sid = $_.IdentityReference.Value }
    })
  }
}

# A folder shared with the Player: looked at, never touched.
function Assert-SharedParent([string]$path) {
  $why = Get-DirProblem (Get-DirFacts $path) $true
  if ($why) { Done $false "$path can't be used: $why" }
}

# One of the host's own folders, which only SYSTEM and Administrators can touch, owned by SYSTEM. One that is there already and is a link,
# or is someone else's, is refused: nobody but an administrator can have put it in a parent that passed Assert-SharedParent.
function Ensure-SecureDir([string]$path) {
  if (-not (Test-OwnPath $path)) { throw "$path is not the host's" }
  $f = Get-DirFacts $path
  if ($f.Exists) {
    $why = Get-DirProblem $f $false
    if ($why) { throw "$path can't be used: $why" }
  } else {
    New-Item -ItemType Directory -Path $path | Out-Null
  }
  Invoke-Native icacls.exe @($path, '/setowner', '*S-1-5-18')
  Invoke-Native icacls.exe @($path, '/inheritance:r', '/grant:r', '*S-1-5-18:(OI)(CI)F', '*S-1-5-32-544:(OI)(CI)F')
}

# Whether a path is one this script may secure or delete: the host's two folders, what is in them, and what the host wrote in a profile.
function Test-OwnPath([string]$path) {
  foreach ($own in @($ProgDir, $DataDir) + $ProfileDirs) {
    if ($path -eq $own -or $path.StartsWith($own + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { return $true }
  }
  return $false
}

# Deletes one of the host's folders. A link, there or inside, is removed and never followed (Remove-Item -Recurse follows one in Windows
# PowerShell), so nothing planted in a profile can lead it into another folder.
function Remove-OwnDir([string]$path) {
  if (-not (Test-OwnPath $path)) { throw "$path is not the host's" }
  $item = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
  if (-not $item) { return }
  if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { $item.Delete() }
  elseif ($item.PSIsContainer) { [IO.Directory]::Delete($path, $true) }
  else { [IO.File]::Delete($path) }
}

# One property of the service, or nothing when there is no service: strict mode throws on a property of nothing.
function Get-ServiceFact([string]$name) {
  $svc = Get-CimInstance Win32_Service -Filter "Name='$ServiceName'" -ErrorAction SilentlyContinue
  if ($svc) { $svc.$name }
}

function Stop-HostService {
  if (-not (Get-ServiceFact 'State')) { return }
  if ((Get-ServiceFact 'State') -ne 'Stopped') { & sc.exe stop $ServiceName | Out-Null }
  for ($i = 0; $i -lt 30; $i++) {
    if ((Get-ServiceFact 'State') -in $null, 'Stopped') { break }
    Start-Sleep -Seconds 1
  }
  # The service starts --server and --notice children in the console session; end them by exact path and PID, never by pattern.
  foreach ($p in Get-CimInstance Win32_Process -Filter "Name='mestra-remote.exe'" -ErrorAction SilentlyContinue) {
    if ($p.ExecutablePath -eq $Exe) {
      Stop-OurProcess $p.ProcessId $Exe   # it may have ended by itself since the list was made, and its id may be another program's by now
      Wait-Process -Id $p.ProcessId -Timeout 10 -ErrorAction SilentlyContinue   # its files can be deleted once it has gone
    }
  }
}

function Remove-HostService {
  Stop-HostService
  if (Get-ServiceFact 'State') {
    Invoke-Native sc.exe @('delete', $ServiceName)
  }
}

function Remove-Rules {
  # By group: only rules this script made. A customer's own rule that happens to share a name prefix is left alone.
  Remove-TheseRules @(Get-NetFirewallRule -Group $FwGroup -ErrorAction SilentlyContinue)
}

# Never called with none: what Remove-NetFirewallRule does without a rule to remove is not left to find out on a customer's PC.
function Remove-TheseRules([object[]]$rules) {
  $rules = @($rules | Where-Object { $null -ne $_ })
  if ($rules.Count -gt 0) { $rules | Remove-NetFirewallRule }
}

# Puts the service to work and waits until the host has left its public key; Mestra pins it, so an install without it is not one.
function Start-Host {
  Set-Service -Name $ServiceName -StartupType Automatic
  Invoke-Native sc.exe @('description', $ServiceName, 'Mestra Remote host. Accepts sessions only with a ticket signed by Mestra.')
  Invoke-Native sc.exe @('failure', $ServiceName, 'reset=', '86400', 'actions=', 'restart/5000/restart/5000/restart/60000')
  Invoke-Native sc.exe @('sidtype', $ServiceName, 'unrestricted')
  # An older file would be read as this host's, so it goes first.
  $pub = Join-Path $DataDir 'host.pub'
  Remove-Item -LiteralPath $pub -Force -ErrorAction SilentlyContinue
  Invoke-Native sc.exe @('start', $ServiceName)
  for ($i = 0; $i -lt 20; $i++) {
    if ((Get-ServiceFact 'State') -eq 'Running') { break }
    Start-Sleep -Seconds 1
  }
  if ((Get-ServiceFact 'State') -ne 'Running') { throw 'the service did not start' }
  # `--service` is up; its `--server` child (in the console session) writes the key once its signed config is loaded.
  for ($i = 0; $i -lt $script:HostKeyWaitSeconds; $i++) {
    if (Test-HostKeyFile $pub) { return }
    Start-Sleep -Seconds 1
  }
  throw 'the host did not leave its key'
}

function Get-Serial {
  $f = Join-Path $DataDir 'host.serial'
  if (Test-Path -LiteralPath $f) { [IO.File]::ReadAllText($f) } else { '' }
}

# Copies the host that is here, while it still runs, so an update that fails can put it back. Nothing when there is no whole one.
function Save-Host([string]$to, [string]$binPath) {
  $conf = Join-Path $DataDir 'host.conf'
  if ((Get-ServiceFact 'PathName') -ne $binPath -or -not (Test-Path -LiteralPath $Exe) -or -not (Test-Path -LiteralPath $conf)) { return }
  Ensure-SecureDir $to
  foreach ($f in @($Exe, $conf) + @($script:RequiredDocs | ForEach-Object { Join-Path $ProgDir $_ })) {
    if (Test-Path -LiteralPath $f) { Copy-Item -LiteralPath $f -Destination $to -Force }
  }
  return $to
}

function Restore-Host([string]$from, [string]$serial) {
  Stop-HostService
  foreach ($f in @('mestra-remote.exe') + $script:RequiredDocs) {
    $old = Join-Path $from $f
    if (Test-Path -LiteralPath $old) { Copy-Item -LiteralPath $old -Destination $ProgDir -Force }
  }
  # The host takes no config older than the last it took: once the new one has been taken, it stays.
  if ((Get-Serial) -eq $serial) { Copy-Item -LiteralPath (Join-Path $from 'host.conf') -Destination (Join-Path $DataDir 'host.conf') -Force }
  Start-Host
}

function Install-Host {
  if (-not $PackageDir -or -not $ExpectedSha256 -or -not $SignerThumbprint) { Done $false 'PackageDir, ExpectedSha256 and SignerThumbprint are required' }
  if (-not (Test-Path -LiteralPath $PackageDir -PathType Container)) { Done $false "missing $PackageDir" }

  # 1. Copy the package into a SYSTEM-only staging folder FIRST. Everything below is checked on the copy, so nothing a
  #    non-admin can write to is ever trusted (the Player's download folder may be user-writable).
  #    The Player's folders above are only checked; the stage is inside the host's own.
  Assert-SharedParent $ProgRoot
  Assert-SharedParent $MestraRoot
  Ensure-SecureDir $ProgDir
  Get-ChildItem -LiteralPath $ProgDir -Filter 'stage-*' -Force | ForEach-Object { Remove-OwnDir $_.FullName }   # an install that was cut short
  $stage = Join-Path $ProgDir ("stage-" + [guid]::NewGuid().ToString('N'))
  Ensure-SecureDir $stage
  try {
    Copy-Item -Path (Join-Path $PackageDir '*') -Destination $stage -Recurse -Force
    $srcExe = Join-Path $stage 'mestra-remote.exe'
    $srcCfg = Join-Path $stage 'host.conf'
    foreach ($f in $srcExe, $srcCfg) { if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { Done $false "missing $(Split-Path $f -Leaf)" } }
    $missing = @(Get-MissingDocs $stage)
    if ($missing.Count -gt 0) { Done $false ("package lacks required licence documents: " + ($missing -join ', ')) }

    # 2. Verify the copy: hash from the manifest, the Authenticode chain and the exact publisher, then the version floor.
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $srcExe).Hash
    if ($hash -ne $ExpectedSha256.ToUpperInvariant()) { Done $false 'sha256 does not match the manifest' }
    $sig = Get-AuthenticodeSignature -LiteralPath $srcExe
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Thumbprint -ne $SignerThumbprint.ToUpperInvariant()) {
      Done $false "signature is not valid for the Mestra publisher ($($sig.Status))"
    }
    # Mestra signs other programs too: this must be the host.
    if ((Get-Item -LiteralPath $srcExe).VersionInfo.ProductName -ne $DisplayName) { Done $false 'the program is not Mestra Remote' }
    $newVer = ConvertTo-HostVersion ((Get-Item -LiteralPath $srcExe).VersionInfo.ProductVersion)
    $floorText = Get-RegValue $FloorKey 'MinVersion'
    $floor = if ($floorText) { ConvertTo-HostVersion $floorText } else { $null }
    if (-not (Test-VersionAllowed $newVer $floor ([bool]$ApprovedRollback))) {
      Done $false "version $newVer is below the installed floor $floor (a rollback needs the manifest's approval)"
    }

    # The rest of what can be refused or fail, while a host that is already here still runs: the state folder, what the registry says, and
    # the firewall. Nothing inbound for the program; outbound TCP 443 only; other TCP ports and all UDP blocked. Windows Firewall cannot
    # filter by host name or other IP protocols: the host dials only the relay in its signed config. The rules are there before the
    # service is, and the old ones go once the new ones stand.
    $state = Get-DirFacts $DataDir
    if ($state.Exists) {
      $why = Get-DirProblem $state $false
      if ($why) { Done $false "$DataDir can't be used: $why" }
    }
    $marks = Get-StateMarkers (Get-RegValue $FloorKey 'UninstalledAt') (Now-Unix) $state.Exists
    Ensure-Key $FloorKey
    $oldRules = @(Get-NetFirewallRule -Group $FwGroup -ErrorAction SilentlyContinue)
    New-NetFirewallRule -Group $FwGroup -DisplayName 'Mestra Remote inbound block' -Direction Inbound -Program $Exe -Action Block -Profile Any | Out-Null
    New-NetFirewallRule -Group $FwGroup -DisplayName 'Mestra Remote outbound 443' -Direction Outbound -Program $Exe -Protocol TCP -RemotePort 443 -Action Allow -Profile Any | Out-Null
    New-NetFirewallRule -Group $FwGroup -DisplayName 'Mestra Remote outbound non-443 block' -Direction Outbound -Program $Exe -Protocol TCP -RemotePort 1-442, 444-65535 -Action Block -Profile Any | Out-Null
    New-NetFirewallRule -Group $FwGroup -DisplayName 'Mestra Remote outbound udp block' -Direction Outbound -Program $Exe -Protocol UDP -Action Block -Profile Any | Out-Null
    Remove-TheseRules $oldRules

    # 3. Nothing was touched until here. From here on a failure puts back the host that was here: a whole one, not a mix.
    $binPath = "`"$Exe`" --service"
    $old = Save-Host (Join-Path $stage 'old') $binPath
    $serial = Get-Serial
    try {
      Set-NewHost $stage $hash $marks $binPath
    } catch {
      $why = $_.Exception.Message
      if (-not $old) { Done $false $why }
      try { Restore-Host $old $serial } catch { Done $false "no host runs: $why; the old one: $($_.Exception.Message)" }
      Done $false "the old host is back: $why"
    }

    # 7. Markers, once it works: health check and the version floor (which an uninstall does not remove).
    New-Item -Path $RegKey -Force | Out-Null
    Set-ItemProperty -Path $RegKey -Name 'Version' -Value ((Get-Item $Exe).VersionInfo.ProductVersion)
    Set-ItemProperty -Path $RegKey -Name 'Sha256' -Value $hash
    if ($null -eq $floor -or $newVer -gt $floor) { Set-ItemProperty -Path $FloorKey -Name MinVersion -Value ((Get-Item $Exe).VersionInfo.ProductVersion) }
    Remove-ItemProperty -Path $FloorKey -Name UninstalledAt -ErrorAction SilentlyContinue
  } finally {
    try { Remove-OwnDir $stage } catch { }
  }
  Done $true 'installed and running'
}

# Steps 3 to 6 of an install, all of which throw: the binary is replaced, and the state folder (nonces, serial) is kept.
function Set-NewHost([string]$stage, [string]$hash, $marks, [string]$binPath) {
  Stop-HostService

  # 4. Program files: SYSTEM and Administrators write, everyone reads. Owned by SYSTEM, never a user-made folder.
  Invoke-Native icacls.exe @($ProgDir, '/grant:r', '*S-1-5-32-545:(OI)(CI)RX')
  Copy-Item -LiteralPath (Join-Path $stage 'mestra-remote.exe') -Destination $Exe -Force
  foreach ($doc in $script:RequiredDocs) { Copy-Item -LiteralPath (Join-Path $stage $doc) -Destination $ProgDir -Force }
  if ((Get-FileHash -Algorithm SHA256 -LiteralPath $Exe).Hash -ne $hash) { throw 'installed binary does not match what was verified' }

  # 5. The state folder is SYSTEM's only. A fresh one gets install.ok (a clean first start) and, when the host was
  #    removed within the last ticket window, hold-until (so a ticket captured before the disable cannot be used after a
  #    quick re-enable). An upgrade keeps its record untouched.
  Ensure-SecureDir $DataDir
  if ($marks.InstallOk) { Set-Content -LiteralPath (Join-Path $DataDir 'install.ok') -Value '1' }
  if ($null -ne $marks.HoldUntil) { Set-Content -LiteralPath (Join-Path $DataDir 'hold-until') -Value ([string]$marks.HoldUntil) }
  Copy-Item -LiteralPath (Join-Path $stage 'host.conf') -Destination (Join-Path $DataDir 'host.conf') -Force

  # 6. The service: LocalSystem, automatic, restart on failure. `--service` starts `--server` in the active console session
  #    (the kiosk's screen) via WTS and follows session changes. New-Service quotes the path itself; read it back to be sure.
  #    One that is there is kept: Windows goes on with a deleted service while any program looks at it, and refuses a new one of its name.
  if ((Get-ServiceFact 'PathName') -ne $binPath) {
    Remove-HostService
    New-Service -Name $ServiceName -BinaryPathName $binPath -DisplayName $DisplayName -StartupType Automatic | Out-Null
    $pathName = Get-ServiceFact 'PathName'
    if ($pathName -ne $binPath) { Remove-HostService; throw "service path is not quoted as expected: $pathName" }
  }
  Start-Host
}

function Uninstall-Host {
  # The uninstall time is kept (floor key), so a quick re-enable cannot reopen a window for a captured ticket (review 1.5). First, as any
  # step below can fail once the record of used tickets has gone.
  Ensure-Key $FloorKey
  Set-ItemProperty -Path $FloorKey -Name UninstalledAt -Value (Now-Unix)
  # Disabled before anything else: whatever fails below, a host that can't be removed is off the relay and stays off over a restart.
  if (Get-ServiceFact 'State') { Invoke-Native sc.exe @('config', $ServiceName, 'start=', 'disabled') }
  Remove-HostService
  Remove-Rules
  # The folders the Player looks at go last (remoteHostPresent), so one that can't be deleted is tried again.
  foreach ($p in $ProfileDirs + @($DataDir, $ProgDir)) { Remove-OwnDir $p }
  if (Test-Path $RegKey) { Remove-Item -Path $RegKey -Recurse -Force }
  Set-ItemProperty -Path $FloorKey -Name UninstalledAt -Value (Now-Unix)   # again: the host took tickets until it had stopped
  $leftovers = @()
  if (Get-ServiceFact 'State') { $leftovers += 'service' }
  if (Get-NetFirewallRule -Group $FwGroup -ErrorAction SilentlyContinue) { $leftovers += 'firewall rules' }
  foreach ($p in @($ProgDir, $DataDir, $RegKey) + $ProfileDirs) { if (Test-Path -LiteralPath $p) { $leftovers += $p } }
  if ($leftovers.Count -gt 0) { Done $false ("still present: " + ($leftovers -join ', ')) }
  Done $true 'removed'
}

try {
  Assert-Caller
  if ($Action -eq 'Install') { Install-Host } else { Uninstall-Host }
} catch {
  Done $false $_.Exception.Message
}
