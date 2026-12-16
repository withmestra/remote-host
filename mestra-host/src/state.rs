//! Is the nonce record trustworthy? A ticket is single use only while the host remembers it, so a lost record has to close the
//! door for as long as any ticket issued before the loss could still be valid; otherwise "disable, enable" or a deleted file
//! reopens replay for a captured ticket.
//!
//! Facts come from the state folder (`%ProgramData%\Mestra\Remote`, SYSTEM only) and are judged here, with time as an argument:
//!
//! * `nonces` missing or empty, or `host.serial` missing: quarantine for [`WINDOW`] seconds from now, unless `install.ok` is
//!   there. The installer writes `install.ok` in the same step that creates the folder on a first install, and the host removes it
//!   after the first good start. A re-install after an uninstall gets `hold-until` instead (see the installer), which is
//!   the uninstall time plus [`WINDOW`], so a ticket captured before a disable cannot be used after a quick re-enable.
//! * The quarantine end is stored (`quarantine-until`), so a restart does not shorten or restart it.

use mestra_ticket::nonce::MAX_TICKET_LIFETIME;

/// The longest a ticket issued before the loss can still be accepted: lifetime cap, widest skew (120 s) on each side, and a margin.
pub const WINDOW: i64 = MAX_TICKET_LIFETIME + 120 + 120 + 60;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StateFacts {
    /// Size of `nonces`; `None` when the file is missing.
    pub nonces_len: Option<u64>,
    /// Content of `host.serial`; `None` when missing or unreadable.
    pub serial: Option<u64>,
    pub install_ok: bool,
    /// Unix seconds from `hold-until` (written by the installer after a re-install).
    pub hold_until: Option<i64>,
    /// Unix seconds from `quarantine-until` (written by the host).
    pub quarantine_until: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Serve. `consume_install_ok`: remove `install.ok` once the state is written.
    Ready { consume_install_ok: bool },
    /// Refuse every login until `until`. `persist`: write it to `quarantine-until`.
    Quarantine { until: i64, persist: bool },
}

pub fn judge(f: &StateFacts, now: i64) -> Verdict {
    let held = [f.hold_until, f.quarantine_until]
        .into_iter()
        .flatten()
        .filter(|&t| now < t)
        .max();
    if let Some(until) = held {
        return Verdict::Quarantine {
            until,
            persist: false,
        };
    }
    let lost = f.nonces_len.unwrap_or(0) == 0 || f.serial.is_none();
    if !lost {
        return Verdict::Ready {
            consume_install_ok: f.install_ok,
        };
    }
    if f.install_ok {
        return Verdict::Ready {
            consume_install_ok: true,
        };
    }
    Verdict::Quarantine {
        until: now.saturating_add(WINDOW),
        persist: true,
    }
}
