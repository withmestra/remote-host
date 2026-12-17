# Modifications to RustDesk

Dated notices under AGPL-3.0 section 5(a). Upstream copyright notices are kept in every file. This list is of what the tree does
now, not of intentions. The base is RustDesk's `master` at commit 115f0e8 of 15 December 2026, 39 commits after the 1.5.5 release, with
`hbb_common` at 4aa4ed2; it is the first commit of the source repository (`SOURCE-OFFER.md`), unchanged, and the full
change set is the difference from it.

16 and 17 December 2026, Mestra (16 December unless a line says 17):

- **Login.** `src/server/connection.rs` admits a session only with a valid Mestra ticket (`src/mestra/`, crates `mestra-ticket`,
  `mestra-host`). Password, remembered-session, trusted-device, two-factor, click-to-approve and web-console authorization are
  removed, and so is the switch-sides path (its response arm, its IPC arms and its bookkeeping) and the `flutter` feature that
  compiled it. Permissions come from the ticket only. Chat, voice call, virtual display, switch-sides requests, the RustDesk
  terminal, elevation requests and session selection from the viewer are ignored.
- **Transport.** `src/server.rs` ignores the relay's `secure` flag and refuses a peer that skips or declines the key exchange.
- **Configuration.** No default server, key or API server. The relay, screen id and options come from a Mestra-signed file
  (`mestra::init`, called from `load_custom_client`). RustDesk's signed `custom.txt`, settings from the exe name or environment,
  and the settings and config IPC messages are removed. The host does not register until the signed config is loaded.
- **Removed or switched off.** Update check and updater, web console heartbeat, audit and strategy push (`get_api_server` returns
  nothing; the heartbeat thread does not start), telemetry request, direct (LAN/IP) server and LAN discovery, session recording
  (`webm`), printer driver, hardware codec (`hwcodec`, FFmpeg), `default_net` (the unlicensed fork), `impersonate-system`, the
  command-line configuration options, the installer entry points, packaging for other platforms, Flutter UI sources, RustDesk's logo,
  app icons and artwork, default WebRTC STUN servers.
- **Added.** Ticket and config verification, nonce record, kill switch and End commands from the Player (`mestra::pipe`), the
  "being viewed" notice (`mestra::notice_win`), the install and removal script, third-party licence texts.
- **H.264.** Hardware H.264 through Windows Media Foundation (crate `mestra-h264`, seam `libs/scrap/src/common/h264.rs`) in place of
  `hwcodec`: negotiation in `libs/scrap/src/common/codec.rs`, the `--check-h264` probe in `src/main.rs`, a key frame on refresh without
  a new encoder and no message for an empty frame in `src/server/video_service.rs`, fewer and slower repeats on a still screen in
  `src/server/video_service/static_refresh.rs`, and the host again tells viewers when its codecs change (`src/server/connection.rs`).
  An orderly stop (`src/ipc.rs`) and the exit code the service sees (`src/platform/windows.rs`) tell an encoder crash from a kill, for which
  the service also accepts preshutdown; `--server` shows no error boxes (`src/main.rs`); the QoS lock is free while a bitrate is set; the
  crash handler no longer turns `enable-hwcodec` off (`libs/base/src/platform/mod.rs`).
- **Pictures, mouse and sessions.** New pictures wait while earlier ones are still on their way (`src/mestra/pace.rs`); the mouse lands on the
  pixel asked for (`libs/enigo/src/absolute.rs`); the relay answer goes out on the registered connection (`src/rendezvous_mediator.rs`);
  no session end locks the PC (`src/server/connection.rs`); the host tells viewers the commit it was built from.
- **17 December.** The viewer's lock-screen key is refused (`src/server/input_service.rs`); a clock or ticker no longer restarts the sharpening
  of a still picture (`src/server/video_service/static_refresh.rs`, `src/server/video_service.rs`); a notice that is blank counts as not
  shown and is painted again; it is drawn when it would look different, and otherwise every ten seconds (`src/mestra/notice_win.rs`);
  the last picture of RustDesk's logo, in the unused windows, is blank (`src/ui.rs`); a notice that looks blank with
  no window over it, or that moves while the host looks at it, is looked at once more after 100 ms, and each time one was hidden or gone is in
  the log (`mestra-host/src/notice.rs`, `src/mestra/notice_win.rs`).
- **17 December, 1.5.5-mestra.3.** When a session ends, for any reason, every key and mouse button it holds is let go of at once, where a key
  waited for a six-minute timeout and a button was never let go (`mestra-host/src/held.rs`, `src/server/input_service.rs`,
  `src/server/connection.rs`).
- At session end a released key or mouse button is judged still down only if it is still seen down after up to 10 looks 2 ms apart, as Windows
  has not taken the up event when the call returns (`mestra-host/src/held.rs`, `src/server/input_service.rs`).
- The host tells the Player, in `STATUS ended`, which sessions the viewer closed itself: the viewer's close reason, as against a dropped link
  (`mestra-host/src/sessions.rs`, `mestra-host/src/control.rs`, `src/mestra/signal.rs`, `src/server/connection.rs`); only the close of the session's
  desktop connection counts, not a file connection's. Known, low: a viewer that closes and reconnects the same session before the next
  `STATUS ended`, or Mestra ending the connection that is left, can still read as `viewer`; the Player ignores that code today.
- A look made while Windows shows its secure desktop, or as it switches to or from it, no longer counts as the notice hidden by a window: the
  desktop is asked at the start and the end of a look, and for half a second after; such a look is neutral, neither adding to the time the
  notice was unseen nor taking any off, and a look just after it that found it hidden is a hidden look like any other (`mestra-host/src/notice.rs`,
  `src/mestra/notice_win.rs`).
- Held keys and buttons: the release at a session's end first switches to the desktop that has the input and forgets only what it let go of;
  an input two sessions hold goes with the last of them; buttons have the stuck-input timeout keys have; `--server` lets go of modifiers and
  buttons left by a crash when it starts (the eight modifiers whether or not Windows says they are down); a connection can hold only 64
  inputs, and a press past that is refused (`mestra-host/src/held.rs`, `src/server/input_service.rs`).
- A cover that goes away just before each look no longer keeps the notice hidden: the looks are at random times (exponential gaps, 20 ms to
  1 s, about 250 ms on average, from the operating system's random source), on one long-lived thread, with the pixels read first; a look that finds the notice shown (or its window frozen) repays a quarter of the unseen time; and the session
  also ends when a quarter or more of the time in 10 s was found hidden (each look stands for the time since the one before it, so a slow
  look weighs more and slowing the looks does not dodge it), judged only over a full window (at least 8 looks spanning 8 s; those on the secure
  desktop are not counted). A look that finds it shown again within 300 ms of a hidden one is counted in the log
  (`mestra-host/src/notice.rs`, `src/mestra/mod.rs`, `src/mestra/notice_win.rs`).
- The banner processes the host starts are listed in `notice-pids` in its state folder (SYSTEM and Administrators only, set by the installer), one
  line each with the process id and creation time, written whole and removed when the banner ends, so that the standby can tell them from
  any other window of the same name; the look thread checks before every look that it is on the user's desktop, and is replaced if it cannot
  be (`mestra-host/src/pids.rs`, `src/mestra/child_win.rs`, `src/mestra/notice_win.rs`).
- The nonce record lets go of its own handle on the file before it replaces it when it compacts (Windows will not rename over an open file); a
  compaction that fails no longer fails the ticket and is tried again; the host's public key file is written with a few retries
  (`mestra-ticket/src/nonce.rs`, `mestra-host/src/hostkey.rs`).
- A touch pinch from a viewer is refused: it pressed Ctrl with no record of it (`src/server/input_service.rs`).
- The installer no longer fails when one of the host's processes ends by itself just before it stops it (`deploy/install-lib.ps1`, `deploy/install-mestra-remote.ps1`); it stops the process it looked up, and only if it is the host's program.
- **Still in the tree, not used by the installed service.** RustDesk's own windows and tray (`src/ui*`, `src/tray.rs`), its controller side
  (`src/client*`), its updater (`src/updater*`), LAN discovery (`src/lan.rs`), the direct server in `src/rendezvous_mediator.rs` and the web
  console's client (`src/hbbs_http*`), which has no server to ask. `--cm` and `--whiteboard` return at once. `libs/remote_printer` and
  `libs/scrap/src/common/record.rs` are stubs, so that the code that names them compiles.
- **Renamed.** Product, service, registry and directory names to Mestra Remote.
