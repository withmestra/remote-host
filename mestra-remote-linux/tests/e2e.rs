// SPDX-License-Identifier: AGPL-3.0-only
//! Runs `tests/e2e/run.mjs`: the host (a lab build, on a fake screen) against the real RustDesk relay servers, with the viewer's own
//! handshake code as the client. It needs three things on the machine, named by environment variables, and is skipped without them:
//!
//!   MESTRA_E2E=1 MESTRA_VIEWER_DIR=<the viewer repository> MESTRA_RELAY_BINS=<a folder with hbbs-v2 and hbbr-v2> \
//!     cargo test --features lab --test e2e
//!
//! Add `gst` and `MESTRA_E2E_VP9=1` to make the host send real VP9 and have the run decode it again with GStreamer.
#![cfg(feature = "lab")]

#[test]
fn the_host_against_the_real_relay_and_the_viewers_handshake() {
    if std::env::var("MESTRA_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: set MESTRA_E2E=1 (and MESTRA_VIEWER_DIR, MESTRA_RELAY_BINS)");
        return;
    }
    let status = std::process::Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/e2e/run.mjs"))
        .env("MESTRA_HOST_BIN", env!("CARGO_BIN_EXE_mestra-remote"))
        .status()
        .expect("node runs");
    assert!(status.success(), "the end-to-end run failed (its output is above)");
}
