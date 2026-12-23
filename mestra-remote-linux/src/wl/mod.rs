// SPDX-License-Identifier: AGPL-3.0-only
//! The Wayland side, for the Player's compositor (cage): screencopy with `wl_shm` for the picture, the wlroots virtual pointer and the
//! virtual keyboard for input, and (on a cage that carries the overlay patch, see `docs/linux-notice.md`) a layer-shell surface for the
//! notice band. Each part has a connection of its own, so a stall in one never holds up another.
//!
//! None of this can run on a Mac: it is compiled for Linux, and its tests (`tests/cage.rs`) start a headless cage as the Player's own
//! tests do (`player/presentc/testwl.h`).

mod capture;
mod input;
mod overlay;
mod shm;

use crate::frame::Hub;
use crate::screen::{InputSink, Overlay};
use std::sync::Arc;
use wayland_client::{Connection, EventQueue};

pub use input::KEYMAP;

pub struct Opened {
    pub size: (u32, u32),
    pub input: Arc<dyn InputSink>,
    pub overlay: Arc<dyn Overlay>,
    pub stop: Box<dyn Fn() + Send>,
    /// The compositor can show the notice (it has the overlay layer).
    pub overlay_ok: bool,
}

pub fn open(hub: Arc<Hub>) -> Result<Opened, String> {
    let (stop, size) = capture::start(hub.clone())?;
    let input = input::WlInput::connect()?;
    let (overlay, overlay_ok) = overlay::WlOverlay::connect(hub.clone());
    Ok(Opened { size, input: Arc::new(input), overlay: Arc::new(overlay), stop, overlay_ok })
}

/// Waits up to `timeout` for the compositor to say something, and deals with what it said. `false` when the connection is gone.
pub(crate) fn pump<S>(conn: &Connection, queue: &mut EventQueue<S>, state: &mut S, timeout: std::time::Duration) -> bool {
    use rustix::event::{poll, PollFd, PollFlags};
    if queue.dispatch_pending(state).is_err() {
        return false;
    }
    if conn.flush().is_err() {
        return false;
    }
    let Some(guard) = queue.prepare_read() else {
        return queue.dispatch_pending(state).is_ok();
    };
    let ready = {
        let fd = guard.connection_fd();
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        let ms = i32::try_from(timeout.as_millis()).unwrap_or(i32::MAX);
        matches!(poll(&mut fds, ms), Ok(n) if n > 0)
    };
    if ready {
        // Another read may have taken what poll saw, or the data not be there yet: that is not a lost connection, only a connection that has nothing yet.
        match guard.read() {
            Ok(_) => {}
            Err(wayland_client::backend::WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return false,
        }
    }
    queue.dispatch_pending(state).is_ok()
}
