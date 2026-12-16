//! The host's one decision about a `LoginRequest`. Stock RustDesk accepts a temporary password, a permanent password, a
//! remembered session, a trusted device or a click on the connection window; this accepts exactly one thing, a valid
//! unexpired single-use Mestra ticket for this screen. Every other outcome is a refusal, and every refusal looks the same
//! to the viewer ([`Refusal::client_message`]).
//!
//! Order: the cheap checks that cannot burn a ticket first (secure stream, screen id, session kind, password shape), then
//! [`mestra_ticket::Verifier::admit`], which burns the nonce only after everything else passed.

use crate::config::HostConfig;
use crate::notice::Notice;
use mestra_ticket::{AdmitError, Admitted, Flags, NonceStore, Perms, SessionKind, Verifier};

/// What the connection code knows about the request.
pub struct LoginInput<'a> {
    /// `LoginRequest.username`: the id the viewer dialled.
    pub username: &'a str,
    /// `LoginRequest.password`, raw.
    pub password: &'a [u8],
    pub kind: SessionKind,
    /// `Stream::is_secured()` after the key exchange. A ticket is a bearer value: never read it in the clear.
    pub stream_secured: bool,
    /// Judged time and skew from [`mestra_ticket::clock::judged_now`].
    pub now: i64,
    pub skew: i64,
}

#[derive(Debug)]
pub enum Refusal {
    Insecure,
    WrongId,
    /// Empty password: stock RustDesk hands this to the connection window for a click. Never here.
    EmptyPassword,
    /// The state folder was lost, or the kill switch is on (see [`crate::state`] and [`crate::control`]).
    Held,
    /// 32 bytes: a stock client's password hash (temporary, permanent or address book).
    StockCredential,
    Ticket(AdmitError),
}

impl Refusal {
    /// The only text the viewer ever gets.
    pub fn client_message(&self) -> &'static str {
        "Access refused"
    }
}

/// An admitted login: what to enforce and what to show.
#[derive(Debug)]
pub struct Admission {
    pub admitted: Admitted,
    pub notice: Option<Notice>,
    /// Host-local backstop: end the session after this many seconds even if Mestra cannot be reached.
    pub max_session_secs: u32,
    pub view_only: bool,
}

pub struct Gate<S: NonceStore> {
    cfg: HostConfig,
    /// Refuse every login before this time (state quarantine).
    state_until: i64,
    /// Refuse every login before this time (the Player's kill switch); 0 when off.
    hold_until: i64,
    verifier: Verifier<S>,
}

impl<S: NonceStore> Gate<S> {
    pub fn new(cfg: HostConfig, key: ed25519_dalek::VerifyingKey, store: S) -> Self {
        let verifier = Verifier::new(key, cfg.screen_id, store);
        Self {
            cfg,
            state_until: i64::MIN,
            hold_until: 0,
            verifier,
        }
    }

    pub fn quarantine_until(&mut self, t: i64) {
        self.state_until = self.state_until.max(t);
    }

    pub fn set_hold_until(&mut self, t: i64) {
        self.hold_until = t;
    }

    pub fn config(&self) -> &HostConfig {
        &self.cfg
    }

    pub fn login(&mut self, i: &LoginInput<'_>) -> Result<Admission, Refusal> {
        if i.now < self.state_until.max(self.hold_until) {
            return Err(Refusal::Held);
        }
        if !i.stream_secured {
            return Err(Refusal::Insecure);
        }
        if i.username != self.cfg.screen_id_text {
            return Err(Refusal::WrongId);
        }
        if i.password.is_empty() {
            return Err(Refusal::EmptyPassword);
        }
        if i.password.len() == 32 {
            return Err(Refusal::StockCredential);
        }
        let admitted = self
            .verifier
            .admit(i.password, i.kind, i.now, i.skew)
            .map_err(Refusal::Ticket)?;
        let view_only = !admitted.ticket.perms.has(Perms::CONTROL);
        // The config's mode decides by default; a version 2 ticket can ask for the notice on a screen whose mode is off.
        let asked = admitted.ticket.flags.has(Flags::NOTICE);
        let notice = match self.cfg.notice {
            crate::notice::NoticeMode::Off if !asked => None,
            mode => Some(Notice {
                mode: if mode == crate::notice::NoticeMode::Off {
                    crate::notice::NoticeMode::Always
                } else {
                    mode
                },
                controlling: !view_only,
                started: std::time::Instant::now(),
                lasts: self.cfg.max_session_secs,
                stays: self.cfg.max_session_secs.saturating_add(crate::notice::STAYS_BEYOND),
                who: Default::default(),
            }),
        };
        Ok(Admission {
            notice,
            max_session_secs: self.cfg.max_session_secs,
            view_only,
            admitted,
        })
    }
}
