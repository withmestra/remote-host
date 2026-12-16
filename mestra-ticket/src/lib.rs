//! Mestra Remote ticket check for the host.
//!
//! The Mestra server signs one ticket per session (`internal/remote/ticket.go`, wire format version 1). The host pins the
//! server's Ed25519 verifying key, and this crate is everything it needs to decide, from the bytes of
//! `LoginRequest.password`, whether to let a session in and with what permissions:
//!
//! * [`ticket`]: parse and verify the wire format (byte for byte the Go spec).
//! * [`policy`]: what a ticket's permissions allow, as RustDesk `ControlPermissions` bits.
//! * [`nonce`]: single-use record of ticket nonces, bounded and persistent.
//! * [`verifier`]: the whole decision in the order the spec asks for.
//! * [`clock`]: Mestra-corrected time.
//!
//! Nothing here reads the clock or the disk on its own: time is always an argument.
#![forbid(unsafe_code)]

pub mod clock;
pub mod nonce;
pub mod policy;
pub mod ticket;
pub mod verifier;

pub use nonce::{FileNonceStore, MemNonceStore, NonceError, NonceStore};
pub use policy::{control_permission_bits, policy_for, Denied, SessionKind, SessionPolicy};
pub use ticket::{parse_password, verify, verify_at, Flags, Perms, Ticket, TicketError};
pub use verifier::{AdmitError, Admitted, Verifier};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_v2;
