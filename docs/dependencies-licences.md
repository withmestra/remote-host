# Dependencies and licences (16 Dec 2026)

How this was checked: `cargo metadata --filter-platform x86_64-pc-windows-msvc` on the stripped tree resolves 555 packages
(the Windows host's whole graph; 483 distinct crates after `webm` was removed). For each, the manifest `license` field and the licence files in its source directory were read.
Git dependencies were also listed on GitHub (licence API and root files). Native libraries come from vcpkg (`vcpkg.json`).
Linux-only and macOS-only crates are not in the Windows graph and are not shipped.

## Unlicensed dependencies the build had, and what was done

| Crate | Licence found | Used for | Action |
| --- | --- | --- | --- |
| `hwcodec` (rustdesk-org) | none: no file, no manifest field, not a fork | hardware H.264/H.265 via FFmpeg | **Removed.** Features `hwcodec`/`vram` deleted from `Cargo.toml` and `libs/scrap/Cargo.toml`; vcpkg `ffmpeg`, `mfx-dispatch`, `amd-amf`, `ffnvcodec` deleted. H.264 is now `mestra-h264` (Media Foundation, below). |
| `default_net` (rustdesk-org, the unlicensed repo) | none: no file, no field, not a fork | one call, `get_mac` in `hbb_common/src/fingerprint.rs` | **Removed.** The existing `mac_address` fallback is now the only path. Note: a different crate, `default-net` (hyphen; the `rustdesk-org/netdev` fork, MIT, used by `src/lan.rs`), is still in the tree and is licence-clean; it goes with `lan.rs`. |
| `impersonate-system` (rustdesk-org, fork of FULLSHADE/Auto-Elevate, itself unlicensed) | none | `run_as_system` in `platform/windows.rs` (the unelevated-installer path) | **Removed.** `run_as_system` now refuses. The service is created by the Mestra installer (`deploy/install-mestra-remote.ps1`) which already runs as SYSTEM, so nothing needs it. |
| `evdev` (rustdesk-org) | no file; manifest says `Apache-2.0 OR MIT` (upstream emberian/evdev) | Linux input | Not in the Windows graph, never shipped. Remove if a Linux host is ever built. |
| `rust-webm` -> `webm`, `webm-sys` (rustdesk-org fork of DiamondLovesYou/rust-webm) | manifest `MPL-2.0`, no licence file in the fork | session recording | **Removed** (16 Dec). `libs/scrap/src/common/record.rs` and the `record-screen` example are deleted, replaced by a 30-line stub of the types callers still name (`Recorder::new` always fails). Verified: neither crate is in the Windows graph any more. |

## Path crates inside the RustDesk tree (no `license` field)

`rustdesk`, `hbb_common`, `base`, `clipboard`, `virtual_display`, `dylib_virtual_display`, `remote_printer`, `rustdesk-portable-packer`:
part of the AGPL-3.0 repository (`LICENCE` kept). `hbb_common`'s own repository has no licence file; RustDesk's AGPL repository held it until early 2025, and it is treated as AGPL-3.0 here. `portable` is gone from the workspace, and
`remote_printer` is a stub.
`mestra-ticket` and `mestra-host` are `AGPL-3.0-only`. `mestra-h264` (the hardware H.264 encoder, added 16 Dec;
`LICENSE` and `NOTICE` in its folder) is `AGPL-3.0-or-later`. It brought no new third-party crate: its two dependencies,
`windows 0.61.1` and `thiserror 2.0.17` (both MIT OR Apache-2.0), were already in the Windows graph, and the only package it adds to
`Cargo.lock` is itself. `THIRD-PARTY-LICENCES.txt` was regenerated with it. It contains no codec: it calls the encoder in Windows or in the GPU
driver (`mestra-h264/docs/design.md`, "Patent and licence position").

## The rest of the Windows graph

| Licence (as declared) | Packages | Action |
| --- | --- | --- |
| MIT, Apache-2.0, dual or compound of them | about 500 | none |
| BSD-2/3, ISC, Zlib, 0BSD, X11, Unlicense, CC0, MIT-0, BSL-1.0, IJG, CDLA-Permissive-2.0 | about 70 | none |
| MPL-2.0 | `option-ext` (licence file present) | ship its text in the notices |
| no licence file in the checkout but a licence declared | about 45 (dasp, phf, nokhwa, webrtc, ...) | declared licences are permissive; `cargo deny` accepts the manifest field; generate the notices file from `cargo about` at release |
| GPL, LGPL, EPL, CDDL, unlicensed | **none found** | `deny.toml` fails the build on any |

Native libraries, as the Windows build links them (`tools/native-licences/links.txt`, read from the build machine on 17 Dec). Every one is in
`THIRD-PARTY-LICENCES.txt`:

| From | Libraries |
| --- | --- |
| vcpkg | libvpx (BSD-3), aom (BSD-2; its fastfeat part is BSD-3, vector MIT, x86inc ISC), libyuv (BSD-3), opus (BSD-3) |
| a crate that bundles them | mozjpeg (IJG, BSD-3, Zlib), libsodium (ISC), zstd (BSD-3), KCP (MIT), ring's C and assembly (Apache-2.0, ISC, MIT, BSD-3), machine-uid (MIT) |
| this tree | FreeRDP's Windows clipboard code (Apache-2.0), `rustdesk/libs/clipboard/src/windows/wf_cliprdr.c` |

vcpkg also installs libjpeg-turbo, because its libyuv port depends on it, but the program doesn't link it: its JPEG code is mozjpeg's. The Rust
standard library is listed too. Windows' own libraries and Microsoft's C runtime need no notice.

## Gate (run 16 Dec)

`cargo deny --manifest-path rustdesk/Cargo.toml --config rustdesk/deny.toml check licenses sources` (cargo-deny 0.22.3, Windows target): **licenses ok, sources ok**. The workspace crates now declare `AGPL-3.0-only`; `allow-git` lists the 32 exact git sources in `Cargo.lock`. Only warnings remain (allowances for sources that are not in the Windows graph).

`THIRD-PARTY-LICENCES.txt` (544 crates) is generated by `tools/gen-third-party-licences.py` and installed with the host; the installer refuses a package without it, `NOTICE`, `LICENCE`, `SOURCE-OFFER.md` and `MODIFICATIONS.md`. The script writes nothing when any crate or linked native library has no licence text; `docs/building.md` says how to check it against a build.

`docs/git-dependency-licences.txt` holds what GitHub said about the licence of each git dependency on 16 December 2026.

## The Linux host (`mestra-remote-linux`, 17 Dec)

Its own graph, `cargo metadata --filter-platform x86_64-unknown-linux-gnu --features gst,lab` from `mestra-remote-linux/`: 161 packages, of which
four are ours (`mestra-remote-linux`, `mestra-host`, `mestra-ticket`: AGPL-3.0-only; `mestra-h264`: AGPL-3.0-or-later). The other 157 declare
MIT, Apache-2.0, BSD-2/3, ISC, Zlib, Unicode-3.0 or Unlicense, alone or in combination: no GPL, LGPL, MPL or unlicensed crate. `font8x8` (MIT) draws
the notice band; `evdev` and the other RustDesk Linux crates listed above are not used (input is Wayland's virtual pointer and keyboard).
It carries no codec: with `--features gst` it links the GStreamer libraries (LGPL, dynamic) and libvpx (BSD-3-Clause, through GStreamer's `vp9enc`)
that the image already has. The cage patch in `mestra-remote-linux/cage/` is under cage's MIT licence. Check again with the command above after any
change to `Cargo.toml`.
