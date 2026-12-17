//! Everything the Mestra Remote host adds around RustDesk's connection code, kept free of RustDesk types so it builds and
//! tests alone. `rustdesk/src/mestra/` re-exports it and `connection.rs` calls [`login::Gate::login`].
//!
//! * [`config`]: the signed host configuration (screen id, relay, notice mode, session cap), verified against a key pinned at build time.
//! * [`login`]: the one decision for a login request. No password, no address book, no token: a valid Mestra ticket or nothing.
//! * [`notice`]: the "being viewed" hook. No window lives here.
//! * [`hostkey`]: the public key file the Player reads after an install.
//! * [`held`]: the keys and mouse buttons a session has down, let go of when it ends.
//! * [`pids`]: the banner processes the host started, for the standby to tell from any other.
//! * [`sessions`]: the open sessions and why each was ended.
//! * [`watch`]: sessions end when the Player has gone quiet.
#![forbid(unsafe_code)]

pub mod config;
pub mod control;
pub mod held;
pub mod hostkey;
pub mod login;
pub mod notice;
pub mod commit;
pub mod pacing;
pub mod pids;
pub mod sessions;
pub mod state;
pub mod uuid;
pub mod watch;

#[cfg(test)]
mod tests;

/// The calls in `rustdesk/` that no test here can run (it needs Windows and the whole tree) are pinned by reading its source: taking one out fails.
#[cfg(test)]
mod wiring;
