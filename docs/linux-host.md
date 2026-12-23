# Mestra Remote for the Linux Player (`mestra-remote-linux`): step 1, the software path

A host of our own, in Rust, beside the RustDesk tree and not part of it. It is the design's recommendation for Linux, Pi 4 and Pi 5
(an own small host rather than an extension of the RustDesk tree: Linux, Pi 4 and Pi 5). One binary, `mestra-remote`:

```text
mestra-remote --state-dir DIR --control-socket PATH --player-uid UID
```

`DIR` holds what the Player writes: the signed `host.conf` (verified against the key pinned in `.cargo/config.toml`, the same key as the
Windows host), and the files the host keeps (`host.key`, `host.pub`, `host.uuid`, `nonces`, `host.serial`). The path, the user it runs as
and the unit that starts it are step 2's; every one is an argument.

| Part | File | Reuses |
| --- | --- | --- |
| Ticket login, sessions, pacing, config, host key, control lines | `host.rs`, `session.rs`, `ctl.rs` | `mestra-ticket`, `mestra-host` (the Windows host's own code, unchanged) |
| Wire, key exchange, stream cipher | `wire.rs`, `kx.rs` | the fork's `.proto` files, built by `build.rs`; vectors made by the viewer's own crypto |
| Id server and relay over WSS | `net.rs`, `rendezvous.rs` | the fork's `rendezvous_mediator` flow |
| Capture, `wl_shm` | `wl/capture.rs` | `player/presentc/shot.c`'s route |
| Virtual pointer and keyboard | `wl/input.rs`, `input.rs` | |
| VP9 | `encode.rs` (feature `gst`) | `mestra_h264::{Frame, Packet}` |
| Notice | `band.rs`, `launcher.rs`, `wl/overlay.rs`, `cage/` | `mestra_host::notice::BannerSink`; the decision is `linux-notice.md` |

## Build and test

Builds on Linux, and on macOS for everything except `wl` (the Wayland code, which only compiles for Linux; `ring` needs a C compiler for the target,
so a cross-check from a Mac needs a cross gcc for it: the check is made on a Linux machine).

```text
cd mestra-remote-linux
cargo test --features lab,gst                 # unit tests, the notice rules on a fake screen, real VP9 encode and decode
cargo test --features lab,gst --test cage     # the Wayland code: Linux only, needs `cage` (MESTRA_CAGE_PATCHED=1 with the patched one)
cargo build --release --features gst          # what the image carries (no `lab`: wss only, the pinned key only)
```

It has to build with Debian trixie's rustc, 1.85, which the image uses: `rust-version` in `Cargo.toml` says so, and `cargo update` keeps to it.

`gst` needs the GStreamer development files and, at run time, `vp9enc` (gst-plugins-good). `lab` is for tests: a relay on this machine over
plain `ws://`, a fake screen (`--screen fake:WxH`), `--encoder fake`, a key from the command line. A release has none of them.

* `tests/e2e/run.mjs`, run by `cargo test --features lab --test e2e` with `MESTRA_E2E=1 MESTRA_VIEWER_DIR MESTRA_RELAY_BINS` set: the host
  against the real RustDesk `hbbs` and `hbbr` and the viewer's own `handshake` code. Ten checks (login, input, END, single-use, refusals and their reasons, a viewer that closes,
  view-only, no VP9, HOLD); with `MESTRA_E2E_VP9=1` and a `gst` build, the VP9 that arrives is decoded again with libvpx and shown to carry
  the notice band across the top. `MESTRA_E2E_RATE=1920x1080` measures pictures a second and CPU instead.
* `MESTRA_E2E_EXTERNAL=1` (see the top of `tests/e2e/run.mjs`): the same checks against a host already running under systemd on a patched cage with
  the image's unit, user and folder, and a relay of its own: the run is then the viewer and the Player's side only. On Debian 13 arm64 it passes
  (9 checks, the decode showing the real band at the top of a real cage's output); a second run within a minute meets the relay's own
  "too many requests" limit, which is the relay's and not the host's.
* `tests/cage.rs`: a headless cage and a stand-in for the Player (`player/presentc/testwl.h`'s way). Linux, skipped without `cage`.
  `MESTRA_CAGE_PATCHED=1` runs the part that needs the patched cage.

## The viewer

It decodes VP9 as it stands: `CODEC_ORDER` is H.264, VP9, AV1; `codecOf` takes `vp9s`; WebCodecs gets `vp09.00.41.08` (or `.10`) and each
packet is one whole VP9 frame, which is what the host sends (key flag from libvpx). The host sends VP9 only, and refuses a viewer that does
not offer it ("This viewer cannot decode VP9"), so a browser that has H.264 and no VP9 would need the host to learn a second codec.
One limit to remember: `41` is level 4.1, up to about 2.2 megapixels; 1080p is inside it, a 1440p or 4K picture is not, and the design
already says a Pi never encodes above 1080p.

## What has been run

* **Anywhere:** every unit test; the notice rules on the fake screen; real VP9 encoded by `vp9enc` and decoded again by libvpx; the end-to-end
  run against the real `hbbs`/`hbbr` and the viewer's handshake, with the decode showing the band (11 checks).
* **On Debian 13 arm64 (a plain machine, not the image):** `cargo test --features lab,gst` builds and `tests/cage.rs` runs on Debian's stock
  cage 0.2.0 and on the patched one built from `cage/overlay-layer-v0.2.0.patch`: capture, virtual pointer and keyboard, the finding that a second
  window takes the keyboard, the overlay refused on a stock cage, the band in a captured picture on the patched one with the Player keeping the
  keyboard, clicks going through it, a parked capture noticing cage going away, and the overlay offered to one user only. The list of globals a
  client sees is the same on both cages apart from `zwlr_layer_shell_v1` (Xwayland's `xwayland_shell_v1` is listed on both, so the filter does
  not replace one that wlroots relies on). Input reaches a window in about 170 microseconds (median) from the host's call.
* **Not run:** a good certificate against a real relay in the host itself (a test shows a bad peer is an error, not a panic); a real browser's
  WebCodecs decode of the VP9 (libvpx stood in); a notice on a screen that is unplugged or power-cycled.

## Known gaps, found in review

* **Output transform.** The capture publishes the buffer as it is. `presentc/shot.c` turns a rotated output the right way up; no Linux Player
  code sets a transform (`linplat` has none), so this is not needed today, but a portrait screen would put the band off (0,0) and every notice
  session would be refused, and pointer positions would be in the wrong frame.
* **The control socket** is the host user's, mode 0600, unless `--socket-group GID` is given (then 0660 and that group). The Linux Player runs as
  `mestra-player` and the standby and cage as `mestra-kiosk`: step 2 puts the host's user and `mestra-player` in one group and passes it.
  The kernel's record of who connects (`SO_PEERCRED`) is the check either way.
* **A cage restart.** cage exits when its client does; the capture ends, and the host exits non-zero rather than stay and burn tickets. The unit
  must restart it on failure and be tied to the kiosk unit. The seven-day "no Player" stop (`mestra_host::watch::Alone`) also ends the process
  cleanly: the unit must not restart it on a clean exit (`Restart=on-failure`), or the stop is undone.
* **Multiple outputs, a real font, "End now"**: `linux-notice.md`.

* **Step 2's unit must set** `CAGE_OVERLAY_UID` for cage (the host's own user: the patched cage shows the overlay layer to that user alone, and to
  nobody when it is unset) and `XKB_DEFAULT_LAYOUT=us` (cage gives even a virtual keyboard its own default keymap, and `input::ascii` is US).
* Output scale (as well as transform) fails closed.

## Not done in step 1

Nothing here touches the Player, the image, the server or a device. Step 2, in the order the design gives it (the image already carries
`gstreamer1.0-plugins-good`, which holds `vp9enc`, and `libav` and `-bad`; the Pi profile pins Raspberry Pi's base, bad and alsa packages only): build the patched cage and run
`tests/cage.rs` on it; the unit, its user and the socket's directory; the firewall line for the relay and the Wayland socket's access
(the host dials out, the kiosk user has no network, the cage socket is the kiosk user's, mode 0700); the Player's Go client of this socket
(`player/remotectl` has only a Windows `Dial`, and checks who serves the pipe, which here is `SO_PEERCRED` on the server's end); the wire's
Linux kind (`RemoteHostExe`, `SignerThumbprint` and the zip are Windows shapes); the screen page; a real font and the pointer question in
`linux-notice.md`. Also: the Player's turn-on must leave the state folder as the Windows installer does (`mestra_host::state`: `install.ok` on a first
install, `hold-until` on a re-install), or the first sessions are refused for the quarantine window; a release needs a `mestra-build-commit` file; the
licence files (`LICENSE`, `NOTICE`, `THIRD-PARTY-LICENCES.txt`, the source offer) go in the image beside the binary.
