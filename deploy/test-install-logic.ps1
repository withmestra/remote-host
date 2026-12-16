# Runs the installer's pure logic on any OS: pwsh -NoProfile -File deploy/test-install-logic.ps1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'install-lib.ps1')
$fail = 0
function Check([string]$name, $got, $want) {
  if ("$got" -ne "$want") { Write-Output "FAIL $name : got '$got' want '$want'"; $script:fail++ } else { Write-Output "ok   $name" }
}
Check 'version mestra' (ConvertTo-HostVersion '1.5.5-mestra.2') '1.5.5.2'
Check 'version dotted' (ConvertTo-HostVersion '1.5.5.9') '1.5.5.9'
Check 'version junk' ($null -eq (ConvertTo-HostVersion '1.5.5-evil')) 'True'
Check 'version empty' ($null -eq (ConvertTo-HostVersion '')) 'True'
$v2 = ConvertTo-HostVersion '1.5.5-mestra.2'; $v1 = ConvertTo-HostVersion '1.5.5-mestra.1'
Check 'upgrade allowed' (Test-VersionAllowed $v2 $v1 $false) 'True'
Check 'same allowed' (Test-VersionAllowed $v2 $v2 $false) 'True'
Check 'downgrade refused' (Test-VersionAllowed $v1 $v2 $false) 'False'
Check 'approved rollback' (Test-VersionAllowed $v1 $v2 $true) 'True'
Check 'unparseable refused' (Test-VersionAllowed $null $v1 $true) 'False'
Check 'no floor' (Test-VersionAllowed $v1 $null $false) 'True'
$m = Get-StateMarkers $null 1000 $false;     Check 'first install' "$($m.InstallOk) $($m.HoldUntil)" 'True '
$m = Get-StateMarkers 1000 1500 $false;      Check 'quick re-enable' "$($m.InstallOk) $($m.HoldUntil)" 'True 4900'
$m = Get-StateMarkers 1000 4900 $false;      Check 'window just over' "$($m.InstallOk) $($m.HoldUntil)" 'True '
$m = Get-StateMarkers 1000 1500 $true;       Check 'upgrade keeps record' "$($m.InstallOk) $($m.HoldUntil)" 'False '
$d = Join-Path ([IO.Path]::GetTempPath()) ("mrdocs-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $d | Out-Null
Check 'all docs missing' @(Get-MissingDocs $d).Count 5
foreach ($f in $script:RequiredDocs) { Set-Content -LiteralPath (Join-Path $d $f) -Value 'x' }
Check 'all docs present' @(Get-MissingDocs $d).Count 0
[IO.File]::WriteAllText((Join-Path $d 'NOTICE'), '')
Check 'empty doc counts as missing' (Get-MissingDocs $d) 'NOTICE'
$k = Join-Path $d 'host.pub'
Check 'no key file' (Test-HostKeyFile $k) 'False'
[IO.File]::WriteAllText($k, "4OHi4-Tl5ufo6err7O3u7_Dx8vP09fb3-Pn6-_z9_v8`n")
Check 'key file' (Test-HostKeyFile $k) 'True'
[IO.File]::WriteAllText($k, '')
Check 'empty key file' (Test-HostKeyFile $k) 'False'
[IO.File]::WriteAllText($k, "4OHi4-Tl5ufo6err7O3u7_Dx8vP09fb3-Pn6-_z9_v8=`n")
Check 'padded key file' (Test-HostKeyFile $k) 'False'
Remove-Item -Recurse -Force $d
# Our process ending by itself before it is stopped is not an error; one that is still there and can't be stopped is; and an id that is
# another program's is left alone. No sleeps: a process is waited for.
$self = (Get-Process -Id $PID).Path
function Start-Child([string]$code) { Start-Process -FilePath $self -ArgumentList '-NoProfile', '-Command', $code -PassThru }
$gone = Start-Child 'exit 0'
$gone.WaitForExit()
$err = $null
$out = $null
try { $out = Stop-OurProcess $gone.Id $self } catch { $err = $_ }
Check 'a process that has ended by itself' ($null -eq $err) 'True'
Check 'and nothing is output, so nothing is waited for' ($null -eq $out) 'True'
$err = $null
try { Stop-Process -Id $gone.Id -Force -ErrorAction Stop } catch { $err = $_ }
Check 'plain Stop-Process on it is the error' ($null -ne $err) 'True'
$live = Start-Child 'Start-Sleep 600'
$err = $null
try { Stop-OurProcess $live.Id $self { param($p) throw 'access denied' } } catch { $err = $_ }
Check 'one that is still there and refused is an error' "$err" 'access denied'
Check 'and is still there' (-not $live.HasExited) 'True'
$out = Stop-OurProcess $live.Id (Join-Path $PSScriptRoot 'not-ours.exe')
Check 'nothing is output for another program' ($null -eq $out) 'True'
# A path that can't be read is an error, not a quiet return (the shadowed Get-Process hands back a process whose Path throws).
function Get-Process { param($Id, $ErrorAction) $o = [pscustomobject]@{ Handle = 1; HasExited = $false }; $o | Add-Member -MemberType ScriptProperty -Name Path -Value { throw 'access denied' }; $o }
$err = $null
try { Stop-OurProcess 4242 $self } catch { $err = $_ }
Check 'a path that cannot be read is an error' ("$err" -like 'cannot read the path of process 4242*') 'True'
Remove-Item Function:\Get-Process
Check 'an id that is another program is left alone' (-not $live.HasExited) 'True'
$out = Stop-OurProcess $live.Id $self
Check 'true is output for one that was stopped' "$out" 'True'
Check 'a live process of ours is stopped' ($live.WaitForExit(10000)) 'True'
function Facts($h) { $f = @{ Exists = $true; IsDir = $true; Reparse = $false; Owner = 'S-1-5-32-544'; Aces = @() }; foreach ($k in $h.Keys) { $f[$k] = $h[$k] }; $f }
function Ace($sid, $mask, $inheritOnly = $false, $allow = $true) { , @(@{ Allow = $allow; InheritOnly = $inheritOnly; Mask = $mask; Sid = $sid }) }
Check 'shared folder' (Get-DirProblem (Facts @{ Aces = (Ace 'S-1-5-32-545' 0x1200A9) }) $true) ''
Check 'creator owner is inherit-only' (Get-DirProblem (Facts @{ Aces = (Ace 'S-1-3-0' 0x10000000 $true) }) $true) ''
Check 'a denied right' (Get-DirProblem (Facts @{ Aces = (Ace 'S-1-5-32-545' 0x1301BF $false $false) }) $true) ''
Check 'users may create in it' (Get-DirProblem (Facts @{ Aces = (Ace 'S-1-5-32-545' 0x4) }) $true) 'S-1-5-32-545 may change it'
Check 'missing' (Get-DirProblem @{ Exists = $false } $true) 'it is not there'
Check 'a link' (Get-DirProblem (Facts @{ Reparse = $true }) $true) 'it is a link'
Check 'a file' (Get-DirProblem (Facts @{ IsDir = $false }) $true) 'it is not a folder'
Check 'someone else owns it' (Get-DirProblem (Facts @{ Owner = 'S-1-5-21-1-2-3-1001' }) $false) 'it belongs to S-1-5-21-1-2-3-1001'
if ($fail -gt 0) { exit 1 }
