//! Which Remote sessions have a connection open, and which connections were told to end and why. `rustdesk/src/mestra/signal.rs`
//! keeps one [`Registry`] for the process and does the sending.

use crate::control::MAX_LISTED;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// The reason codes a session can be ended with: on the control pipe (`END <uuid> <code>`) and, after [`CLOSED`], in the close
/// reason the viewer is sent. Fixed, so a viewer may show its own words for each; an unknown one is refused on the pipe.
/// `ended`: a person ended it in Mestra. `limit`: its maximum length. `idle`: a session that controls had no input ([`Registry::idle`]). `window`: the time Remote was
/// on for has passed. `off`: Remote or the mode was turned off. `stopped`: Mestra's kill switch. `moved`: the screen went to another
/// organisation. `lost`: the screen could not reach Mestra, so it ended the session itself, or could
/// not keep the notice up.
pub const REASONS: [&str; 8] = ["ended", "limit", "idle", "window", "off", "stopped", "moved", "lost"];
pub const ENDED: &str = REASONS[0];
pub const LIMIT: &str = REASONS[1];
pub const IDLE: &str = REASONS[2];
pub const STOPPED: &str = REASONS[5];
pub const LOST: &str = REASONS[7];

/// Someone at the screen pressed "End now". The viewer is told it as the others, and Mestra by `STATUS ended`; it is no reason the Player can
/// give, so it is not in [`REASONS`].
pub const SCREEN: &str = "screen";

/// The viewer closed the session itself (its End, or the tab closed), as against a link that dropped. Told to Mestra by
/// `STATUS ended`, like [`SCREEN`], and not a reason either: nothing is sent to the viewer.
pub const VIEWER: &str = "viewer";

/// What the viewer's close reason starts with; the code follows it.
pub const CLOSED: &str = "Closed by Mestra: ";

pub fn reason(code: &str) -> Option<&'static str> {
    REASONS.into_iter().find(|r| *r == code)
}

#[derive(Default)]
pub struct Registry {
    open: HashMap<[u8; 16], HashSet<i32>>,
    /// Sessions no STATUS has listed yet. One that opened and closed between two of them is still listed once, so Mestra learns it
    /// was joined and is over; otherwise it would count as open until its ticket ran out.
    unlisted: HashSet<[u8; 16]>,
    ended: HashMap<i32, &'static str>,
    /// Sessions ended at the screen that no `STATUS ended` has named yet.
    at_screen: HashSet<[u8; 16]>,
    /// Sessions whose viewer closed them (it sent its close reason) that no `STATUS ended` has named yet.
    by_viewer: HashSet<[u8; 16]>,
    /// The connections that carry the session's screen (a desktop session), as against a file or other one beside it.
    main: HashSet<i32>,
    used: HashMap<[u8; 16], Used>,
}

struct Used {
    last: Instant,
    /// It may control the screen. Only such a session can go idle here: one that only views sends no input, so the page it is viewed in
    /// applies the idle limit, and the host its longest length alone.
    controls: bool,
    /// Mestra's idle limit for the session, once the Player has said it.
    limit: Option<Duration>,
}

impl Registry {
    /// A session can have more than one connection (desktop and files).
    pub fn register(&mut self, session: [u8; 16], conn: i32, now: Instant) {
        self.used.entry(session).or_insert(Used { last: now, controls: false, limit: None }).last = now;
        if self.open.entry(session).or_default().insert(conn) && self.unlisted.len() < MAX_LISTED {
            self.unlisted.insert(session);
        }
    }

    /// The connection carries the session's screen. Only the viewer closing that one is the viewer ending the session.
    pub fn is_main(&mut self, conn: i32) {
        if self.open.values().any(|c| c.contains(&conn)) {
            self.main.insert(conn);
        }
    }

    /// The connection is gone.
    pub fn unregister(&mut self, session: &[u8; 16], conn: i32) {
        self.ended.remove(&conn);
        self.main.remove(&conn);
        if let Some(conns) = self.open.get_mut(session) {
            conns.remove(&conn);
            if conns.is_empty() {
                self.open.remove(session);
                self.used.remove(session);
            }
        }
    }

    /// For STATUS: the sessions open now, and those that came and went since the last one.
    pub fn list(&mut self) -> Vec<[u8; 16]> {
        let mut all: HashSet<[u8; 16]> = std::mem::take(&mut self.unlisted);
        all.extend(self.open.keys().copied());
        all.into_iter().collect()
    }

    /// The session may control the screen, from now.
    pub fn controls(&mut self, session: &[u8; 16], now: Instant) {
        if let Some(u) = self.used.get_mut(session) {
            (u.controls, u.last) = (true, now);
        }
    }

    /// The session was used: the viewer sent input, or a file.
    pub fn touch(&mut self, session: &[u8; 16], now: Instant) {
        if let Some(u) = self.used.get_mut(session) {
            u.last = now;
        }
    }

    /// How long the session may go unused. Nothing for one that is not open.
    pub fn set_idle(&mut self, session: &[u8; 16], limit: Duration) {
        if let Some(u) = self.used.get_mut(session) {
            u.limit = Some(limit);
        }
    }

    /// The sessions that may control the screen and have gone unused for their limit.
    pub fn idle(&self, now: Instant) -> Vec<[u8; 16]> {
        let out = |u: &Used| u.controls && u.limit.is_some_and(|l| now.saturating_duration_since(u.last) >= l);
        self.used.iter().filter(|(_, u)| out(u)).map(|(s, _)| *s).collect()
    }

    /// Marks every connection of the session and returns them. The first reason given stays.
    pub fn end(&mut self, session: &[u8; 16], why: &'static str) -> Vec<i32> {
        let conns: Vec<i32> = self.open.get(session).map(|c| c.iter().copied().collect()).unwrap_or_default();
        if why == SCREEN && conns.iter().any(|c| !self.ended.contains_key(c)) && self.at_screen.len() < MAX_LISTED {
            self.at_screen.insert(*session);
        }
        self.mark(conns, why)
    }

    /// The viewer sent its close reason on this connection: it ended the session, which is not a link that dropped. Nothing for a
    /// connection that is not open (not logged in), that is not the session's main one (a file connection closing is not the session
    /// ending), or that was already told to end (the viewer answering our own end is not its choice).
    pub fn viewer_closed(&mut self, conn: i32) {
        if !self.main.contains(&conn) || self.ended.contains_key(&conn) || self.by_viewer.len() >= MAX_LISTED {
            return;
        }
        if let Some(session) = self.open.iter().find(|(_, c)| c.contains(&conn)).map(|(s, _)| *s) {
            self.by_viewer.insert(session);
        }
    }

    /// For `STATUS ended`: the sessions ended at the screen or by their viewer since the last one, each with the code for it
    /// ([`SCREEN`] or [`VIEWER`]). One that was both is at the screen. A session with a connection still open is left for a later
    /// question: the viewer may have closed only one of its connections (a file one).
    pub fn take_ended(&mut self) -> Vec<([u8; 16], &'static str)> {
        let screen = std::mem::take(&mut self.at_screen);
        let mut out: Vec<([u8; 16], &'static str)> = screen.iter().map(|s| (*s, SCREEN)).collect();
        let open = &self.open;
        let (done, wait): (HashSet<_>, HashSet<_>) = std::mem::take(&mut self.by_viewer).into_iter().partition(|s| !open.contains_key(s));
        self.by_viewer = wait;
        out.extend(done.into_iter().filter(|s| !screen.contains(s)).map(|s| (s, VIEWER)));
        out
    }

    pub fn end_all(&mut self, why: &'static str) -> Vec<i32> {
        let conns = self.open.values().flatten().copied().collect();
        self.mark(conns, why)
    }

    /// Nothing for a connection that is gone: connection ids are not kept for ever.
    pub fn end_conn(&mut self, conn: i32, why: &'static str) -> Vec<i32> {
        let open = self.open.values().any(|c| c.contains(&conn));
        self.mark(if open { vec![conn] } else { vec![] }, why)
    }

    fn mark(&mut self, conns: Vec<i32>, why: &'static str) -> Vec<i32> {
        for c in &conns {
            self.ended.entry(*c).or_insert(why);
        }
        conns
    }

    /// Why the connection must close, if it must.
    pub fn why(&self, conn: i32) -> Option<&'static str> {
        self.ended.get(&conn).copied()
    }
}
