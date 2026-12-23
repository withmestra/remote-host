# The notice on a Linux screen: the decision (17 Dec 2026)

The design asked whether the host can put the "someone is connected" band above the Player by mapping a small surface of its own under
cage, or whether cage needs a patch. **It needs a patch.** The deciding fact is the keyboard, not the stacking, and it comes from cage's
source (v0.2.0, the version Debian trixie ships), read in `view.c`, `xdg_shell.c` and `seat.c`:

* `view_map` ends with `seat_set_focus(server->seat, view)`: **the window mapped last takes the keyboard.** The remote keys come from the
  host's virtual keyboard, which cage attaches to its seat, so they go to whichever window has the keyboard. A band mapped as a window would
  take every remote key from the Player, for as long as it was the newest window, and it would have to be mapped again whenever something
  covered it (each map takes the keyboard again).
* `xdg_shell.c` `is_primary` is "has no parent": **every such window is sent `set_size(output)` and `set_maximized(true)`.** A band-sized
  buffer may be attached anyway, but the window is configured as a full-screen one, and the only non-maximised kind, a child window, is
  centred (`view_center`) and needs a parent of the same program, which the host does not have (cage has no xdg-foreign).
* cage has no layer shell, no overlay and no way to put a surface above windows that does not also make it one.

What was not found by reading: that is all of it. Nothing says a second window is *not* given the keyboard; `tests/cage.rs` step 3 checks
the claim on a real cage (a second window, the Player loses the keyboard, the second window gets a key meant for the Player), so a cage that
behaves differently is found by that test.

## What is built

`cage/overlay-layer-v0.2.0.patch` (about 200 lines, `patch -p1` against cage 0.2.0 and wlroots 0.18; it builds, and `tests/cage.rs` runs against it). It adds wlroots' `wlr_layer_shell_v1`, serves
only the overlay layer, puts its surfaces in a scene tree that is raised above every window whenever a window maps (`overlay_raise` in
`view_map`), never gives them the keyboard (cage only focuses views), shows the global to one user only (`CAGE_OVERLAY_UID`, so no other client of cage can cover the Player with an overlay), and changes one `assert` in `desktop_view_at` to a `return NULL` so a
surface that is not a window can never crash the compositor.

The host's `wl::overlay` is the client: a `zwlr_layer_surface_v1` on the overlay layer, anchored top, left and right, exclusive zone -1,
keyboard interactivity none, **empty input region**. On a cage without the patch there is no layer shell, `show` says no, and a session that
needs the notice is refused (`tests/cage.rs` step 4), never run unannounced.

## The check is the captured picture

The host draws the band itself into a plain pixel buffer (`band.rs`), so it knows what the screen should show at that place. The picture it
captures with screencopy is the composed output, the same pixels the screen shows. `launcher.rs` compares a grid of points of the latest
picture with the band, nine in ten must match, in `BannerLauncher::look`; the rest (when to raise it, when to put it back, when to end the
session after `BACK_WITHIN`, the refusal when it never appears) is `mestra_host::notice::BannerSink`, the code the Windows host runs. A
session starts only when the band is in a captured picture (`launch` waits up to 3 seconds); one whose band leaves the picture is ended
two seconds later. This is stronger than on Windows, where the notice is read from window state.

## What is different from Windows, on purpose

* **No "End now" button.** cage routes pointer and touch only to windows, and the patch keeps it that way (an overlay with an input region
  would need `desktop_view_at` to hand out a surface with no view). The band is the notice-only one, and a click or touch on it goes to the
  Player under it. A screen with a pointer or touch that should be able to end a session needs the patch extended: that is a decision for
  another change.
* The letters are an 8x8 bitmap font, Basic Latin and Latin-1; other letters show as `?`.
* The band says how long the session has left at the most, not a time of day: the screen's clock and time zone may be wrong.
* Only the first output is captured and covered. cage lays outputs in a row; a second output needs a band of its own.
