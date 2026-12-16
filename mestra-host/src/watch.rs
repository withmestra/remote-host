//! Whether the Player is there. It asks for STATUS every two seconds while it runs, so any line the host takes from the SYSTEM-only
//! control pipe is a sign of it; a line it refuses is not. With no Player nobody could end a session or tell the host of the kill switch,
//! so after [`SILENCE`] every session ends, and none begins unless the Player was heard within [`FRESH`]. A Player that restarts or is
//! updated is back well inside [`SILENCE`] (it stops in seconds and Windows starts it again after five), so a session outlives that.

use std::time::{Duration, Instant};

pub const SILENCE: Duration = Duration::from_secs(60);
pub const FRESH: Duration = Duration::from_secs(15);
/// With no Player for this long the host turns itself off: the Player was deleted by hand, or put back to one from before Remote, and nobody
/// else would take the host off the relay.
pub const ALONE: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long the host has run with no Player. Only time it was running counts, and never the clock: a PC that was off for a month, asleep,
/// or that starts with the wrong date has not been without its Player.
#[derive(Default)]
pub struct Alone {
    ran: Duration,
    at: Option<Instant>,
}

impl Alone {
    /// `ran` is what an earlier run of the host had kept. A host that has just started, perhaps put back to work by an install, has ten
    /// minutes at least to hear its Player.
    pub fn new(ran: Duration) -> Self {
        Self { ran: ran.min(ALONE - Duration::from_secs(600)), at: None }
    }

    /// Call it often. `listening` is whether the host has its control pipe: while another program holds the pipe's name the Player can't be
    /// heard however well it is, so that time says nothing and is not counted. True once the host must turn itself off.
    pub fn tick(&mut self, heard: bool, listening: bool, now: Instant) -> bool {
        let since = self.at.replace(now).map_or(Duration::ZERO, |a| now.saturating_duration_since(a));
        if heard {
            self.ran = Duration::ZERO;
        } else if listening {
            self.ran += since.min(Duration::from_secs(5)); // more is sleep
        }
        self.ran >= ALONE
    }

    pub fn ran(&self) -> Duration {
        self.ran
    }
}

#[derive(Clone, Copy, Default)]
pub struct Watch {
    /// `None` until the Player has spoken to this process.
    heard: Option<Instant>,
}

impl Watch {
    pub const fn new() -> Self {
        Self { heard: None }
    }

    /// `answer` is what the host said to a line from the pipe.
    pub fn answered(&mut self, answer: &str, now: Instant) {
        if answer.ends_with("ok\n") {
            self.heard = Some(now);
        }
    }

    /// Every session must end.
    pub fn silent(&self, now: Instant) -> bool {
        self.quiet_for(now).map_or(true, |d| d >= SILENCE)
    }

    /// A session may begin.
    pub fn fresh(&self, now: Instant) -> bool {
        self.quiet_for(now).is_some_and(|d| d < FRESH)
    }

    fn quiet_for(&self, now: Instant) -> Option<Duration> {
        self.heard.map(|h| now.saturating_duration_since(h))
    }
}
