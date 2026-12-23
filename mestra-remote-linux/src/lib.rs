// SPDX-License-Identifier: AGPL-3.0-only
//! Mestra Remote for the Linux Player: a host of our own (not the RustDesk tree), small enough to review once. Decisions about who
//! may log in, what the notice says and how long a session lasts are the `mestra-host` and `mestra-ticket` crates', shared with the
//! Windows host; this crate is the Linux halves of the rest.
#![forbid(unsafe_op_in_unsafe_fn)]

pub mod band;
pub mod ctl;
pub mod encode;
#[cfg(any(test, feature = "lab"))]
pub mod fake;
pub mod frame;
pub mod launcher;
pub mod input;
pub mod kx;
pub mod net;
pub mod rendezvous;
pub mod screen;
pub mod session;
#[cfg(target_os = "linux")]
pub mod wl;
pub mod host;
pub mod wire;
