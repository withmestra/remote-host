# Testing hardware H.264 on a Windows PC

For a Windows PC with a hardware encoder (written for an i5-7260U, Quick Sync) once nobody else is using it. Every step is read-only except 3, which needs the new host
installed. Nothing here stops, starts or changes the Player, but the two share the GPU: an encoder that makes the driver reset would blank
the Player for a moment. So have someone who can see the screen, and stop at the first flicker. `--check-h264` opens the hardware encoder,
encodes 12 frames, changes the bitrate, asks for a key frame, prints one line and exits, in 20 s at most.

    h264 ok=1 d3d=0 bitrate=1 first_ms=120 frame_ms=6 text=<encoder name> (hardware, async) order=promised sps=6742...     the shape of a pass; the numbers are examples
    h264 ok=0 d3d=0 bitrate=0 first_ms=0 frame_ms=0 text=without D3D: <why>; with D3D: <why>    a failure, both ways it was tried

## 1. As the signed-in administrator (5 minutes)

Step 2 runs the exe as SYSTEM, and Windows loads DLLs from an exe's own folder first. So the folder must be one that only administrators and
SYSTEM can write to, from the moment it exists, with nothing in it but the two programs. **Not `C:\ProgramData` or a profile.** In an elevated
Windows PowerShell 5.1 (`powershell`, not `pwsh`); stop if anything throws:

```powershell
$ErrorActionPreference = 'Stop'
$from = '<folder the build and PsExec64.exe were copied to>'; $sha = '<the build''s sha256>'
$d = 'C:\Program Files\Mestra H264 check'; $exe = "$d\mestra-remote.exe"; $ps = "$d\PsExec64.exe"

# Create it with its permissions, not before them. Never reuse a folder that is already there.
if (Test-Path -LiteralPath $d) { throw "$d exists: find out why, delete it, start again" }
$acl = New-Object Security.AccessControl.DirectorySecurity
$acl.SetSecurityDescriptorSddlForm('O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)')
[void][IO.Directory]::CreateDirectory($d, $acl)

function Assert-Folder([string[]]$holds) {
    $sid = [Security.Principal.SecurityIdentifier]; $ok = 'S-1-5-18', 'S-1-5-32-544'          # SYSTEM, Administrators
    foreach ($p in @($d) + @($holds | % { "$d\$_" })) {
        $a = Get-Acl -LiteralPath $p
        $who = @($a.GetAccessRules($true, $true, $sid) | % { $_.IdentityReference.Value })
        if (-not $who -or ($who | ? { $_ -notin $ok })) { throw "$p is open to $who" }
    }
    $a = Get-Acl -LiteralPath $d
    if (-not $a.AreAccessRulesProtected -or $a.GetOwner($sid).Value -notin $ok) { throw "$d inherits, or has another owner" }
    $there = @(gci -LiteralPath $d -Force | % Name)
    if (Compare-Object @($holds + '-') @($there + '-')) { throw "$d holds: $there" }
}
Assert-Folder @()                                                                           # before anything is copied in

Copy-Item "$from\mestra-remote.exe", "$from\PsExec64.exe" $d
Assert-Folder 'mestra-remote.exe', 'PsExec64.exe'                                           # before anything is run
if ((Get-FileHash $exe).Hash -ne $sha) { throw 'not the build' }
$s = Get-AuthenticodeSignature $ps
if ($s.Status -ne 'Valid' -or $s.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') { throw 'not PsExec' }
cd $d

function Check($out, $what) { Start-Process $exe "--check-h264 $what".Trim() -Wait -RedirectStandardOutput "$d\$out.txt"; gc "$d\$out.txt" }
Check admin
Check software software
```

`software.txt` is Microsoft's CPU encoder, which the host never uses; its `frame_ms` (1280x720) is for comparison only. Over SSH this runs
in session 0, so a failure here does not decide anything. Step 2 does.

## 2. As SYSTEM in the console session: the case that matters

The host encodes as SYSTEM in the session that owns the screen. With Sysinternals PsExec (`-s` SYSTEM, `-i N` session N):

```powershell
$n = (Get-Process explorer,mestra-player -ErrorAction SilentlyContinue | ? SessionId -ne 0 | select -First 1).SessionId; $n; query session
$ErrorActionPreference = 'Continue'      # PsExec writes its banner to stderr
function SystemCheck($out, $what, [string[]]$where) {
    $run = "Start-Process '$exe' '$("--check-h264 $what".Trim())' -WorkingDirectory '$d' -Wait -RedirectStandardOutput '$d\$out.txt'"
    & $ps -accepteula -s @where powershell -NoProfile -Command $run; gc "$d\$out.txt"
}
SystemCheck system-console '' '-i',$n
SystemCheck system-session0 '' @()
```

Check that `$n` is the session `query session` marks `console  Active`. **`system-console.txt` must say `ok=1`.** If it says `ok=0`, the
host will run on VP9/AV1 there; send the line back, it names the call that failed. Session 0 is only for the record.
Repeat the `system-console` line at the sign-in screen (nobody signed in) if the PC is ever left there.

Then the failures, made on purpose and judged as the host judges them (`host` starts the check as a child, as the host does). None of them
touches the encoder or the display:

```powershell
SystemCheck forced-fail  'host fail'  '-i',$n     # ok=0 text=failed on purpose
SystemCheck forced-crash 'host crash' '-i',$n     # ok=0 text=the check ended without a result (exit code: 0xc0000005)
SystemCheck forced-hang  'host hang'  '-i',$n     # after 25 s: ok=0 text=the check did not end within 25 s; stopped
Get-CimInstance Win32_Process -Filter "Name='mestra-remote.exe'" | ? CommandLine -match 'check-h264'     # must print nothing
```

**Watch the screen during `forced-crash`: no error box may appear over the Player.** After any of these three results the host offers
VP9/AV1 and probes again later; that choice itself is tested on the Mac (`libs/scrap/src/common/h264/tests.rs`).

Keep the `sps=` value: it is the SPS as viewers get it. `order=promised` means it says that no frame is reordered, so viewers hold none back.
`order=not promised` means `mestra-h264/src/sps.rs` could not be sure of that or could not read it; send the line back, and compare
input-to-picture time in step 3 with the stock host's 41 ms p50.

## 3. In the host

Install the build the usual way (`deploy/install-mestra-remote.ps1`), then, before any session:

```powershell
$log = 'C:\Windows\ServiceProfiles\LocalService\AppData\Roaming\MestraRemote\log\server'
gc (gci $log -File | sort LastWriteTime | select -Last 1).FullName | sls 'h264|encoder|SWITCH|fallback'
```

1. `h264 probe: h264 ok=1 ...` is there within seconds of the service starting. This is step 2 again, done by the real host.
   Also there: `error boxes are off`. `C:\ProgramData\Mestra\Remote\h264-history` must be writable only by SYSTEM and Administrators, as its
   folder is; it reads `0 0 ...` when nothing is open, `1 0 ...` during a session (`2 0 ...` for a moment in the probe), and `0 0 ...` again after the service is stopped or
   Windows is restarted in mid-session. A second number above 0 means a crash was counted.
2. Open a session. The log has `encoder: H264` and `h264 encoder: EncoderInfo { name: ..., hardware: true, ... }`; the viewer shows h264.
3. Moving picture: a window that moves all the time, the same one for each codec. To beat on that PC: 28.6 fps
   at 5.8 % CPU (VP9 gave 14.6). Note the first-frame time too (stock 251 ms p50).
4. Still picture: stop the movement on a page of small text. It must turn sharp within about 4 s and the bitrate must then be close to 0
   (the notice changes its text once a minute). A change of under a sixteenth of the picture (a clock, a ticker) gets `SMALL_REPEATS` repeats, plus one
   for each frame the encoder has to save on, and never
   starts the sharpening again; a ticker that changes a sixteenth or more at once does, each time. If a still picture
   stays soft, raise `MAX_REPEATS` in `mestra-h264/src/still.rs`; if it was sharp at once, lower it.
   If instead the last change is missing, or the log repeats `key frame for refresh` every 3 s or so, the viewer's decoder is holding frames:
   see the `order=` note above.
5. Press refresh, or reload the viewer, on a still screen: the picture comes back, and the log says `key frame for refresh` with no new
   `h264 encoder:` line after it.
6. Change the resolution and the orientation in a session: the picture follows, with a new `h264 encoder:` line. Include a
   width and a height that are not multiples of 16 (1366x768, 800x600, 1920x1080) and look at the bottom edge and the colours: a green or smeared band means the
   driver wants its input padded. The probe (1280x720) cannot see this.
   Then, with movement, raise the viewer's quality to the maximum: the kbps must rise and the log must show no `set bitrate` error.
7. Two viewers at once, then 30 minutes of movement: memory of `mestra-remote.exe` level, no `h264 encoder failed`.

An encoder lost in mid-session is not provoked here: doing so means resetting the display driver, which blanks the Player. The Mac tests cover
it with a fake encoder, and `h264 encoder failed for good` in the log says if it ever happens.

Afterwards: `cd \; Remove-Item -LiteralPath $d -Recurse`.
