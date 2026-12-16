//! The ticket wire format, versions 1 and 2. Mirrors `internal/remote/ticket.go` byte for byte.
//!
//! ```text
//! ticket    = base64url-nopad( payload || signature )          195 characters
//! payload   = 82 bytes: version(1) session(16) screen(16) org(16) perms(1) not_before(8) expires(8) nonce(16)
//! signature = Ed25519 over "mestra-remote-ticket-v1" 0x00 payload
//! ```
//! Version 2 (`docs/ticket-v2-wire-format.md`) is the same payload plus one flags byte (83 bytes, 147 with the signature, 196
//! characters), version byte 2, signed under "mestra-remote-ticket-v2" 0x00. Version 1 tickets keep verifying and carry no flags.
//! Times are big-endian i64 Unix seconds. The check order is the Go one: length, signature, version and perms, time;
//! the screen and nonce are checked by the caller (see [`crate::Verifier`]).

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use std::fmt;

pub const VERSION: u8 = 1;
pub const PAYLOAD_LEN: usize = 82;
pub const SIG_LEN: usize = 64;
pub const WIRE_LEN: usize = PAYLOAD_LEN + SIG_LEN;
/// Characters of the base64url text of a ticket (146 bytes, unpadded). The Go comment says 146 "characters": that is the byte count.
pub const WIRE_CHARS: usize = 195;
pub const DOMAIN: &[u8] = b"mestra-remote-ticket-v1\0";

pub const VERSION_2: u8 = 2;
pub const PAYLOAD_LEN_V2: usize = PAYLOAD_LEN + 1;
pub const WIRE_LEN_V2: usize = PAYLOAD_LEN_V2 + SIG_LEN;
pub const WIRE_CHARS_V2: usize = 196;
pub const DOMAIN_V2: &[u8] = b"mestra-remote-ticket-v2\0";

/// Permission bits. No other bit is ever set in a valid ticket.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Perms(pub u8);

impl Perms {
    pub const VIEW: u8 = 1;
    pub const CONTROL: u8 = 2;
    pub const SHELL: u8 = 4;
    const ALL: u8 = 7;
    pub fn has(self, bit: u8) -> bool {
        self.0 & bit == bit
    }
}

/// Version 2 flag bits (the byte after the nonce). Version 1 tickets have none set. Any other bit is malformed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Flags(pub u8);

impl Flags {
    /// Clipboard text in a desktop session. Needs the control permission.
    pub const CLIPBOARD: u8 = 1;
    /// File transfer (and file clipboard). Needs the control permission.
    pub const FILE: u8 = 2;
    /// Show the "being viewed" notice on the screen for this session.
    pub const NOTICE: u8 = 4;
    const ALL: u8 = 7;
    pub fn has(self, bit: u8) -> bool {
        self.0 & bit == bit
    }
}

/// What the server signed. Ids are the 16 bytes of the UUID.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ticket {
    pub session_id: [u8; 16],
    pub screen_id: [u8; 16],
    pub org_id: [u8; 16],
    pub perms: Perms,
    /// 1 or 2.
    pub version: u8,
    pub flags: Flags,
    pub not_before: i64,
    pub expires: i64,
    pub nonce: [u8; 16],
}

/// Why a ticket was refused. Only the kind is ever reported to the viewer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TicketError {
    Malformed,
    Signature,
    NotYet,
    Expired,
    Screen,
}

impl fmt::Display for TicketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "ticket is malformed",
            Self::Signature => "ticket signature is wrong",
            Self::NotYet => "ticket is not valid yet",
            Self::Expired => "ticket has expired",
            Self::Screen => "ticket is for another screen",
        })
    }
}
impl std::error::Error for TicketError {}

/// The ticket text inside `LoginRequest.password`. The password field is raw bytes: refuse anything that is not exactly
/// the 195 ASCII characters a ticket has, so a stock client's 32-byte hash can never reach the parser.
pub fn parse_password(password: &[u8]) -> Result<&str, TicketError> {
    if password.len() != WIRE_CHARS && password.len() != WIRE_CHARS_V2 {
        return Err(TicketError::Malformed);
    }
    std::str::from_utf8(password).map_err(|_| TicketError::Malformed)
}

/// Signature, shape and fields of `wire`; no clock. `Malformed` before `Signature`, as in Go.
pub fn verify_at(pub_key: &VerifyingKey, wire: &str) -> Result<Ticket, TicketError> {
    if wire.len() != WIRE_CHARS && wire.len() != WIRE_CHARS_V2 {
        return Err(TicketError::Malformed);
    }
    // The default engine rejects padding and non-zero trailing bits (Go's `Strict()`), so one ticket has one text.
    let raw = URL_SAFE_NO_PAD
        .decode(wire)
        .map_err(|_| TicketError::Malformed)?;
    let (plen, domain, want) = match raw.len() {
        WIRE_LEN => (PAYLOAD_LEN, DOMAIN, VERSION),
        WIRE_LEN_V2 => (PAYLOAD_LEN_V2, DOMAIN_V2, VERSION_2),
        _ => return Err(TicketError::Malformed),
    };
    let (p, sig) = raw.split_at(plen);
    let sig: [u8; SIG_LEN] = sig.try_into().map_err(|_| TicketError::Malformed)?;
    let mut msg = Vec::with_capacity(domain.len() + plen);
    msg.extend_from_slice(domain);
    msg.extend_from_slice(p);
    pub_key
        .verify_strict(&msg, &Signature::from_bytes(&sig))
        .map_err(|_| TicketError::Signature)?;
    // The signing domain was chosen by length, so a v1 body can never verify as v2 or back; the version byte must agree too.
    if p[0] != want {
        return Err(TicketError::Malformed);
    }
    let flags = if want == VERSION_2 { p[PAYLOAD_LEN] } else { 0 };
    if p[49] == 0 || p[49] & !Perms::ALL != 0 || flags & !Flags::ALL != 0 {
        return Err(TicketError::Malformed);
    }
    // Clipboard and files move data to and from the screen: only a controlling session may ask for them.
    if flags & (Flags::CLIPBOARD | Flags::FILE) != 0 && p[49] & Perms::CONTROL == 0 {
        return Err(TicketError::Malformed);
    }
    let id = |a: usize| -> [u8; 16] { p[a..a + 16].try_into().expect("16 bytes") };
    let t64 = |a: usize| i64::from_be_bytes(p[a..a + 8].try_into().expect("8 bytes"));
    Ok(Ticket {
        session_id: id(1),
        screen_id: id(17),
        org_id: id(33),
        perms: Perms(p[49]),
        version: want,
        flags: Flags(flags),
        not_before: t64(50),
        expires: t64(58),
        nonce: id(66),
    })
}

impl Ticket {
    /// `not_before - skew <= now < expires + skew`. With `skew` 0 this is exactly Go's `Verify` window.
    pub fn check_time(&self, now: i64, skew: i64) -> Result<(), TicketError> {
        if now.saturating_add(skew) < self.not_before {
            Err(TicketError::NotYet)
        } else if now >= self.expires.saturating_add(skew) {
            Err(TicketError::Expired)
        } else {
            Ok(())
        }
    }

    /// Nil when the ticket names `screen` (the 16 bytes of the device's UUID).
    pub fn check_screen(&self, screen: &[u8; 16]) -> Result<(), TicketError> {
        if &self.screen_id == screen {
            Ok(())
        } else {
            Err(TicketError::Screen)
        }
    }
}

/// Go's `Verify`: signature, shape and `not_before <= now < expires` at `now` (Unix seconds), no skew allowance.
pub fn verify(pub_key: &VerifyingKey, wire: &str, now: i64) -> Result<Ticket, TicketError> {
    let t = verify_at(pub_key, wire)?;
    t.check_time(now, 0)?;
    Ok(t)
}
