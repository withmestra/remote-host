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
# looked up once and its handle taken at once, so that the check and the stop are of the one process and not of whatever has the id by then;
# the process it finds must be the program at $exe. Any other failure, such as a refusal while it is still there, or a path that can't be
# read, is an error. $stop is the way to stop it, so that a test can refuse. It outputs $true only when it stopped a process of ours, so that
# the caller waits for that one to exit and not for one that was never there.
function Stop-OurProcess([int]$id, [string]$exe, [scriptblock]$stop = { param($p) $p.Kill() }) {
  $p = Get-Process -Id $id -ErrorAction SilentlyContinue
  if (-not $p) { return }
  try { $null = $p.Handle } catch { if ($p.HasExited) { return }; throw }
  $path = try { $p.Path } catch { if ($p.HasExited) { return }; throw "cannot read the path of process ${id}: $($_.Exception.Message)" }
  if (-not $path) { throw "cannot read the path of process $id" }
  if ($path -ne $exe) { return }
  try {
    $null = & $stop $p
  } catch {
    $p.Refresh()
    if (-not $p.HasExited) { throw }
    return
  }
  $true
}
