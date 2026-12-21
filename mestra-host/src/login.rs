//! The host's one decision about a `LoginRequest`. Stock RustDesk accepts a temporary password, a permanent password, a
//! remembered session, a trusted device or a click on the connection window; this accepts exactly one thing, a valid
//! unexpired single-use Mestra ticket for this screen. Every other outcome is a refusal, and the viewer is told one
//! word of why ([`Refusal::client_message`], [`why`]), never more than a stranger could use.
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

/// The text every refusal starts with. A host before reasons sent exactly this and nothing more.
pub const REFUSED: &str = "Access refused";

/// Why a login was refused, as the viewer is told: one lower-case word after `Access refused: `. The set is small and stable; a viewer shows
/// plain words for each and a catch-all for a word it does not know, and an old host sends none. Only reasons that say nothing a stranger
/// could use are given: a ticket that is not Mestra's, the wrong shape or the wrong kind is always `invalid`.
pub mod why {
    /// The ticket was valid and has been used already (each opens one session).
    pub const USED: &str = "used";
    /// The ticket's time is over.
    pub const EXPIRED: &str = "expired";
    /// The ticket is not valid yet: this PC's clock is behind, or the link was made ahead of time.
    pub const CLOCK: &str = "clock";
    /// The ticket (or the id dialled) is for another screen.
    pub const SCREEN: &str = "screen";
    /// Not a ticket this host accepts: wrong shape, signature or kind, a stock password, an unsecured stream.
    pub const INVALID: &str = "invalid";
    /// The screen is on hold (Mestra's kill switch), has no record yet, or is waiting out a lost record.
    pub const HOLD: &str = "hold";
    /// Too many tickets are waiting to be used on this screen.
    pub const BUSY: &str = "busy";
    /// Nobody is signed in at the PC, so there is no desktop to show and no Player to run the session.
    pub const NOUSER: &str = "nouser";
    /// Someone is signed in but the Mestra Player is not answering, so the session could not be ended or watched.
    pub const NOPLAYER: &str = "noplayer";
    /// The on-screen notice that must show for the session could not be shown.
    pub const NONOTICE: &str = "nonotice";
    /// The session was ended while it was starting.
    pub const ENDED: &str = "ended";

    pub const ALL: [&str; 11] = [USED, EXPIRED, CLOCK, SCREEN, INVALID, HOLD, BUSY, NOUSER, NOPLAYER, NONOTICE, ENDED];
}

/// The text sent to the viewer for `reason`: `Access refused: <reason>`.
pub fn refusal_text(reason: &str) -> String {
    format!("{REFUSED}: {reason}")
}

/// A refusal with the words for the log and the reason for the viewer.
#[derive(Debug)]
pub struct Declined {
    pub log: String,
    pub reason: &'static str,
}

impl Declined {
    pub fn new(reason: &'static str, log: impl Into<String>) -> Self {
        Self { log: log.into(), reason }
    }

    pub fn client_message(&self) -> String {
        refusal_text(self.reason)
    }
}

impl Refusal {
    /// The reason the viewer is told (see [`why`]).
    pub fn reason(&self) -> &'static str {
        use mestra_ticket::{NonceError, TicketError};
        match self {
            Self::Held => why::HOLD,
            Self::WrongId => why::SCREEN,
            Self::Insecure | Self::EmptyPassword | Self::StockCredential => why::INVALID,
            Self::Ticket(AdmitError::Ticket(TicketError::Expired)) => why::EXPIRED,
            Self::Ticket(AdmitError::Ticket(TicketError::NotYet)) => why::CLOCK,
            Self::Ticket(AdmitError::Ticket(TicketError::Screen)) => why::SCREEN,
            Self::Ticket(AdmitError::Ticket(_)) | Self::Ticket(AdmitError::TooLong) | Self::Ticket(AdmitError::Denied(_)) => why::INVALID,
            Self::Ticket(AdmitError::Nonce(NonceError::Replayed)) => why::USED,
            Self::Ticket(AdmitError::Nonce(NonceError::Full)) => why::BUSY,
            Self::Ticket(AdmitError::Nonce(NonceError::Quarantined)) => why::HOLD,
            Self::Ticket(AdmitError::Nonce(NonceError::Io(_))) => why::HOLD,
        }
    }

    /// What the viewer gets: `Access refused: <reason>`.
    pub fn client_message(&self) -> String {
        refusal_text(self.reason())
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
