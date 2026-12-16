# Mestra Remote install-on-enable, remove-on-disable (spec)

Why: the host is never installed with the Player; it is delivered when an owner
enables Remote and accepts the terms, and removed when they disable it.

## Flow

1. Owner enables Remote and accepts in Studio. The Mestra service records the acceptance, then queues `remote.install` for the screen.
2. Player (SYSTEM, already running) downloads from the release manifest: `mestra-remote.exe`, its SHA-256, the signer thumbprint, the
   licence documents, and a **per-screen `host.conf`** that the Mestra service signed for this screen id (`mestra-host/src/config.rs`;
   the serial rises with every change). Download over the Player's existing authenticated channel into a temp folder.
3. Player runs `powershell -NoProfile -ExecutionPolicy Bypass -File install-mestra-remote.ps1 -Action Install -PackageDir <dir>
   -ExpectedSha256 <hash> -SignerThumbprint <thumb>` and reads the one JSON line and the exit code.
4. Player reports `installed | failed(detail)` to Mestra; the fleet view shows "not enabled" (no host), "installed", or "missing".
5. Disable (or an "on until" time passing): Player runs `-Action Uninstall`, reports `removed`. Mestra refuses new tickets for the screen
   at the same moment, so there is no access while it is off even if the uninstall is delayed.
6. A config change (new serial) only replaces `host.conf` and restarts the service; no reinstall.

## The package, the key and the Player's copy of the script

- **Package**: one zip holding exactly `mestra-remote.exe`, `NOTICE`, `LICENCE`, `SOURCE-OFFER.md`, `MODIFICATIONS.md` and
  `THIRD-PARTY-LICENCES.txt` at its top level. Mestra pins the zip's SHA-256; the Player checks it, unpacks only those names, adds the
  screen's `host.conf`, and passes the exe's own SHA-256 to the script.
- **Putting a build on offer**: the build box always writes `signable: false` in build.json, with the hash of the unsigned program. The
  signing step checks that the commit is on the published main, signs `mestra-remote.exe`, and writes a build.json for the signed program:
  `signable: true`, `version` (the program's ProductVersion, such as `1.5.5-mestra.3`) and `exeSha256` of the signed file. Mestra checks
  all of it, its signature included, before it pins the package. The
  signing certificate changes every few days, so the thumbprint is read from each build and never reused.
- **Why a session ended**: when Mestra or the length limit ends one, the viewer's close reason is `Closed by Mestra: <code>`, the code one of
  `ended`, `limit`, `idle`, `window`, `off`, `stopped`, `moved`, `lost` (`mestra-host/src/sessions.rs` says what each means).
- **`host.pub`**: the host's `--server` process writes its public key to the state folder at each start (`mestra-host/src/hostkey.rs`:
  base64url of 32 bytes, no padding, one line) once the key pair is stored. Install removes an older file, waits up to 60 s for the new
  one and fails without it; the Player sends it to Mestra, which pins it and hands it to the viewer.
- **The Player's copy**: `deploy/player-script.sh` joins the script and `install-lib.ps1` into one file, which the Player embeds and
  its release signs. Run it again after any change to either.
- **Control pipe**: STATUS lists the open sessions, so the Player can report them and end those Mestra has ended. The host does not
  register with the relay until the pipe is up.

## End state after Install

| Item | Value |
| --- | --- |
| Binary | `%ProgramFiles%\Mestra\Remote\mestra-remote.exe` (Authenticode-checked against the Mestra publisher thumbprint and the manifest hash before anything changes) |
| Service | `MestraRemote`, "Mestra Remote", LocalSystem, automatic, restart on failure (5 s, 5 s, 60 s); `--service` spawns `--server` into the active console session (the kiosk screen) and follows session changes |
| State | `%ProgramData%\Mestra\Remote\` ACL `SYSTEM:F` only, no inheritance: `host.conf`, `host.serial`, `nonces` |
| Firewall | inbound block for the program; outbound block for every TCP port except 443 and for all UDP; outbound TCP 443 allowed. Windows Firewall cannot filter by host name: the host dials only the relay in its signed config |
| UI | none: no tray, no window, no shortcut, no Start menu entry, no Run key |
| Registry | `HKLM\SOFTWARE\MestraRemote` (Version, Sha256) as a health marker |

## End state after Uninstall (verified, exit 1 if anything remains)

Service stopped (child `--server` ended by exact PID) and deleted; all firewall rules named `Mestra Remote*` removed; the program folder,
the state folder (including nonces and config) and the registry key deleted. A customer's own RustDesk install is never touched.

A removal disables the service before anything else, so a host that can't be removed is off the relay and stays off over a restart. The folders the
Player looks at go last, so a removal that is cut short is tried again.

## Properties

- Idempotent both ways; Install over an existing install keeps the service (a deleted one can linger and block a new one of its name), replaces rules and binary, and keeps nonces and `host.conf` unless replaced.
- Order inside Install: the files, the version floor, the state folder, the registry and the firewall first. The service that is there is
  touched only after all of them, so a refused update leaves the old host running. The firewall rules are there before the service.
- An update that fails after that (a file, the service, no start, no key) puts the old host back: its program, documents and config, or the new
  config when the host has already taken it, as it accepts no older one. The answer is then "the old host is back: ..." and still a failure:
  Mestra shows it as failed and gives no ticket until an install succeeds. The version floor and the health marker are written only once the new
  host has left its key. An installer that is killed half-way puts nothing back; the next install does the whole work again.
- `Remove-NetFirewallRule` is called only with rules in hand (`Remove-TheseRules`).
- The registry and the service are read through `Get-RegValue` and `Get-ServiceFact`: in strict mode a property of nothing throws.
- Needs: Windows 10+ x64, PowerShell 5.1, SYSTEM or an elevated administrator, outbound 443 to the relay.
- A Rust version of the same steps is a straight port (`windows-service`, `windows` crate); PowerShell is used because the Player's
  updater can run it unchanged and it is auditable by the customer's IT.

## Hardening added after the review (16 Dec)

- The package is copied into a SYSTEM-only staging folder first; hash, signature, version and the five licence documents are
  checked on the copy, never on the Player's download folder.
- `%ProgramFiles%\Mestra` and `%ProgramData%\Mestra` are the Player's: they are checked (a real folder, owned by and writable to only SYSTEM,
  Administrators or TrustedInstaller, by SID) and never made, changed or deleted; anything else refuses the install. Only `Mestra\Remote` in
  each is created, with owner SYSTEM and an explicit DACL, and deleted; links in them are removed, not followed. `test-install-run.ps1` runs the
  whole script against a pretend PC and fails when anything else changes.
- Downgrade floor: `HKLM\SOFTWARE\MestraRemoteFloor\MinVersion` (kept by Uninstall). A lower version is refused unless the
  manifest marks an approved rollback (`-ApprovedRollback`).
- The signed program's product name must be "Mestra Remote": Mestra signs other programs with the same certificate.
- Replay window: Uninstall records `UninstalledAt` in the floor key. A re-install within 3900 s writes `hold-until` into the state
  folder, so the host refuses every login until then; a first install writes `install.ok`; an upgrade keeps its record. The host
  (`mestra-host/src/state.rs`) quarantines on its own if `nonces` or `host.serial` is missing or empty and `install.ok` is absent.
- `New-Service` quotes the path and it is read back; every `sc.exe` call checks its exit code; firewall rules carry the group
  "Mestra Remote" and only that group is removed.
- The caller must be SYSTEM (`-AllowAdministrator` for manual runs). Pure logic is tested by `deploy/test-install-logic.ps1`
  (`pwsh -NoProfile -File deploy/test-install-logic.ps1`); `deploy/test-install-run.ps1` runs the rest against a pretend PC.
