//! The Player's control channel (a SYSTEM-only local pipe, `\\.\pipe\mestra-remote-control`): End, End all, the kill switch and
//! the clock offset. This is the pure half: parsing and dispatch, tested here. The pipe transport lives in
//! `rustdesk/src/mestra/pipe.rs` and only feeds lines to [`answer`].
//!
//! One command per line, ASCII, at most [`MAX_LINE`] bytes. Any line answered `ok` is also the Player's sign of life ([`crate::watch`]):
//! ```text
//! END <session uuid> [reason]  end that session; the reason is one of `sessions::REASONS`, "ended" when left out
//! END_ALL                end every session: the Player can't reach Mestra, or is stopping (reason "lost")
//! HOLD <unix seconds>    kill switch: end every session (reason "stopped") and refuse new logins until then (at most 30 days ahead)
//! RELEASE                lift a HOLD
//! CLOCK <seconds>        server time less device time (|value| <= 24 h)
//! SESSION <session uuid> <seconds left> <idle seconds> <name> <organisation> <note>
//!                        what Mestra says of an open session: the seconds it may go unused (`sessions::Registry::idle`), and what the
//!                        on-screen notice says; each text as in `notice::Who::decode`
//! STATUS                 which sessions are open (reads only)
//! STATUS ended           the same, and an `ended <uuid> screen` line for each session someone at the screen ended since the last such
//!                        question, and an `ended <uuid> viewer` line for each the viewer closed itself (it sent its close reason: its End, or
//!                        the tab closing) and that has no connection left open. Any other code is for a later host: read the line, skip the code.
//!                        A Player from before it asks plain STATUS and is never sent a line it can't read; a host from before it
//!                        answers `err`, and the Player asks plain STATUS.
//! ```
//! The answer ([`answer`]) is `ok` or `err` on a line of its own; STATUS puts one `session <uuid>` line before it for each open
//! session, at most [`MAX_LISTED`]. `testdata/control_vectors.txt` pins both directions; the Player's Go client reads the same file.

use crate::notice::Who;
use crate::{sessions, uuid};

/// Room for a SESSION whose texts are all at their longest (500 characters of four bytes, as base64).
pub const MAX_LINE: usize = 3072;
pub const MAX_CLOCK_OFFSET: i64 = 24 * 3600;
/// The longest a session may have left, or may go unused, in seconds.
pub const MAX_LEFT: u32 = 24 * 3600;
pub const MAX_HOLD_AHEAD: i64 = 30 * 24 * 3600;
/// Sessions a STATUS answer lists: far more than one screen is ever asked for, and a bound for the reader.
pub const MAX_LISTED: usize = 64;

/// What Mestra says of a session.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Details {
    pub left: u32,
    pub idle: u32,
    pub who: Who,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Command {
    End([u8; 16], &'static str),
    EndAll,
    Hold(i64),
    Release,
    Clock(i64),
    Session([u8; 16], Details),
    /// True: with what was ended at the screen.
    Status(bool),
}

pub fn parse(line: &str, now: i64) -> Option<Command> {
    if line.len() > MAX_LINE || !line.is_ascii() {
        return None;
    }
    let line = line.trim_end_matches(['\r', '\n']);
    let (verb, arg) = match line.split_once(' ') {
        Some((v, a)) => (v, Some(a)),
        None => (line, None),
    };
    match (verb, arg) {
        ("END", Some(a)) => {
            let (id, why) = a.split_once(' ').unwrap_or((a, sessions::ENDED));
            Some(Command::End(uuid::parse(id)?, sessions::reason(why)?))
        }
        ("END_ALL", None) => Some(Command::EndAll),
        ("RELEASE", None) => Some(Command::Release),
        ("STATUS", None) => Some(Command::Status(false)),
        ("STATUS", Some("ended")) => Some(Command::Status(true)),
        ("HOLD", Some(a)) => {
            let t: i64 = a.parse().ok()?;
            (t > now && t <= now.saturating_add(MAX_HOLD_AHEAD)).then_some(Command::Hold(t))
        }
        ("CLOCK", Some(a)) => {
            let c: i64 = a.parse().ok()?;
            (c.abs() <= MAX_CLOCK_OFFSET).then_some(Command::Clock(c))
        }
        ("SESSION", Some(a)) => {
            let f: Vec<&str> = a.split(' ').collect();
            let [id, left, idle, name, org, note] = f[..] else {
                return None;
            };
            let (left, idle): (u32, u32) = (left.parse().ok()?, idle.parse().ok()?);
            if left > MAX_LEFT || !(1..=MAX_LEFT).contains(&idle) {
                return None;
            }
            let who = Who::decode([name, org, note])?;
            Some(Command::Session(uuid::parse(id)?, Details { left, idle, who }))
        }
        _ => None,
    }
}

/// What the host does with a command. Implemented over RustDesk's connections in `rustdesk/src/mestra/`.
pub trait Host {
    fn end_session(&self, session_id: &[u8; 16], why: &'static str);
    fn end_all(&self, why: &'static str);
    fn set_clock_offset(&self, secs: i64);
    /// Refuse new logins until `t` (0 lifts the hold).
    fn hold_until(&self, t: i64);
    /// Must not block: the Player is waiting for the answer.
    fn describe(&self, session_id: [u8; 16], d: Details);
    /// The sessions with a connection open now, and any that came and went since the last call.
    fn sessions(&self) -> Vec<[u8; 16]>;
    /// The sessions ended at the screen or by their viewer since the last call, each with its code (`sessions::SCREEN`, `sessions::VIEWER`).
    fn ended(&self) -> Vec<([u8; 16], &'static str)>;
}

/// Does what the line says and returns the whole answer to write back. A line that is not a command does nothing: `err`.
pub fn answer(line: &str, now: i64, host: &dyn Host) -> String {
    let Some(cmd) = parse(line, now) else {
        return "err\n".to_owned();
    };
    let mut out = String::new();
    match cmd {
        Command::End(id, why) => host.end_session(&id, why),
        Command::EndAll => host.end_all(sessions::LOST),
        Command::Hold(t) => {
            host.hold_until(t);
            host.end_all(sessions::STOPPED);
        }
        Command::Release => host.hold_until(0),
        Command::Clock(c) => host.set_clock_offset(c),
        Command::Session(id, d) => host.describe(id, d),
        Command::Status(ended) => {
            for id in host.sessions().iter().take(MAX_LISTED) {
                out.push_str(&format!("session {}\n", uuid::text(id)));
            }
            if ended {
                for (id, how) in host.ended().iter().take(MAX_LISTED) {
                    out.push_str(&format!("ended {} {}\n", uuid::text(id), how));
                }
            }
        }
    }
    out.push_str("ok\n");
    out
}
