//! The host's whole decision about one login, in the order the spec asks for: length and signature, version and perms,
//! lifetime, time, screen, what the session asks for, and last the nonce (burned only when everything else passed).

use crate::nonce::{NonceError, NonceStore, MAX_TICKET_LIFETIME};
use crate::policy::{control_permission_bits, policy_for, Denied, SessionKind, SessionPolicy};
use crate::ticket::{parse_password, verify_at, Ticket, TicketError};
use ed25519_dalek::VerifyingKey;
use std::fmt;

/// A login that may proceed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Admitted {
    pub ticket: Ticket,
    pub policy: SessionPolicy,
    /// `ControlPermissions.permissions` to set on the connection and in `CONTROL_PERMISSIONS_ARRAY`.
    pub control_permissions: u64,
}

#[derive(Debug)]
pub enum AdmitError {
    Ticket(TicketError),
    /// `expires - not_before` is longer than the host accepts.
    TooLong,
    Denied(Denied),
    Nonce(NonceError),
}

impl fmt::Display for AdmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ticket(e) => e.fmt(f),
            Self::TooLong => f.write_str("ticket lifetime is too long"),
            Self::Denied(Denied::NotPermitted) => f.write_str("ticket does not allow this session"),
            Self::Denied(Denied::KindDisabled) => {
                f.write_str("this kind of session is not offered")
            }
            Self::Nonce(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for AdmitError {}

pub struct Verifier<S: NonceStore> {
    key: VerifyingKey,
    screen_id: [u8; 16],
    max_lifetime: i64,
    store: S,
}

impl<S: NonceStore> Verifier<S> {
    /// `key` is the pinned Mestra ticket key, `screen_id` this device's UUID bytes.
    pub fn new(key: VerifyingKey, screen_id: [u8; 16], store: S) -> Self {
        Self {
            key,
            screen_id,
            max_lifetime: MAX_TICKET_LIFETIME,
            store,
        }
    }

    /// `password` is `LoginRequest.password`; `now` and `skew` come from [`crate::clock::judged_now`].
    pub fn admit(
        &mut self,
        password: &[u8],
        kind: SessionKind,
        now: i64,
        skew: i64,
    ) -> Result<Admitted, AdmitError> {
        let wire = parse_password(password).map_err(AdmitError::Ticket)?;
        let t = verify_at(&self.key, wire).map_err(AdmitError::Ticket)?;
        if t.expires.saturating_sub(t.not_before) > self.max_lifetime {
            return Err(AdmitError::TooLong);
        }
        t.check_time(now, skew).map_err(AdmitError::Ticket)?;
        t.check_screen(&self.screen_id)
            .map_err(AdmitError::Ticket)?;
        let policy = policy_for(t.perms, t.flags, kind).map_err(AdmitError::Denied)?;
        self.store
            .redeem(&t.nonce, t.expires, now)
            .map_err(AdmitError::Nonce)?;
        Ok(Admitted {
            control_permissions: control_permission_bits(&policy),
            policy,
            ticket: t,
        })
    }
}
