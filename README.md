# Mestra Remote: the Windows host

The source of the program Mestra installs on a Windows screen when Remote is turned on. It is a modified RustDesk, licensed under the
GNU Affero General Public License v3.0 (`LICENSE`). Mestra is not affiliated with or endorsed by Purslane Tech Pte. Ltd.

- `rustdesk/`: RustDesk's `master` at commit 115f0e8 of 15 December 2026, 39 commits after the 1.5.5 release, changed as
  `rustdesk/MODIFICATIONS.md` says. `rustdesk/libs/hbb_common` is its submodule at the commit upstream pins (4aa4ed2), kept here as
  ordinary files: there is no submodule to fetch. The first commit of this repository is that source, unchanged.
- `mestra-ticket/`: reads and verifies the signed tickets that open a session. Format: `docs/ticket-v2-wire-format.md`.
- `mestra-host/`: the signed config, the login check, the notice on the screen, pacing. No Windows code, so its tests run anywhere.
- `mestra-h264/`: H.264 through the encoder in Windows or the GPU's driver.
- `deploy/`: the script that installs and removes the host, its tests and its spec.
- `docs/`: building, licences of the dependencies, the ticket's format, hardware H.264 checks on a PC.

Build it: `docs/building.md`. Each shipped version is a tag, named as the program's version (`1.5.5-mestra.N`).
