// SPDX-License-Identifier: AGPL-3.0-only
//! What the host needs of the screen it runs on, as traits, so the same host runs on cage (`wl`) and against a stand-in (`fake`) on a
//! machine with no Wayland.

use crate::band::Band;
use crate::input::Event;
use std::sync::Arc;

/// Plays pointer and key events on the screen.
pub trait InputSink: Send + Sync {
    /// `width` and `height` are the output's size in pixels, for the absolute position.
    fn play(&self, e: Event, width: u32, height: u32);
    /// Takes the virtual devices away. The session has released what it held ([`crate::input::Keys::release_all`]).
    fn reset(&self);
}

/// Puts the notice band above everything else on the screen.
pub trait Overlay: Send + Sync {
    /// Shows `band` at the top-left. `None` when it can't be shown at all.
    fn show(&self, band: Arc<Band>) -> Option<u64>;
    /// Draws a new picture in the same place.
    fn update(&self, id: u64, band: Arc<Band>);
    /// Puts it above whatever has come to cover it.
    fn raise(&self, id: u64);
    fn hide(&self, id: u64);
    /// False once the compositor has taken it away, or the connection is gone.
    fn alive(&self, id: u64) -> bool;
    /// Someone pressed its button since this was last asked.
    fn pressed(&self, id: u64) -> bool;
}
