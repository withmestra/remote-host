//! What a session has pressed and not yet let go: keys and mouse buttons. The input service records each press here and drops it on
//! the release, so when a session ends for any reason the host can let go of everything that session still holds at once, and not
//! after the six minutes a key was left to the timeout (a mouse button was never let go). The bookkeeping lives here, free of the
//! input library, so it is tested alone; `rustdesk/src/server/input_service.rs` does the releasing.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

/// Inputs held down, each with the connection that pressed it and when.
pub struct Held<K> {
    down: HashMap<K, (i32, Instant)>,
}

impl<K> Default for Held<K> {
    fn default() -> Self {
        Self { down: HashMap::new() }
    }
}

impl<K: Hash + Eq + Copy> Held<K> {
    /// `conn` pressed `key`. Pressed again (a repeat), it stays held and keeps its first time, so the timeout still counts from the press.
    pub fn press(&mut self, conn: i32, key: K, now: Instant) {
        let first = self.down.get(&key).map_or(now, |(_, t)| *t);
        self.down.insert(key, (conn, first));
    }

    /// `key` was let go, by whoever.
    pub fn release(&mut self, key: &K) {
        self.down.remove(key);
    }

    /// Everything `conn` still holds, removed from the record: the caller lets go of each. Other connections' inputs stay.
    pub fn take_conn(&mut self, conn: i32) -> Vec<K> {
        let mine: Vec<K> = self.down.iter().filter(|(_, (c, _))| *c == conn).map(|(k, _)| *k).collect();
        for k in &mine {
            self.down.remove(k);
        }
        mine
    }

    /// Everything held by anyone, removed from the record.
    pub fn take_all(&mut self) -> Vec<K> {
        self.down.drain().map(|(k, _)| k).collect()
    }

    /// What has been held for `after` or longer (the stuck-key backstop), still recorded: the caller removes it as it lets go.
    pub fn older_than(&self, now: Instant, after: Duration) -> Vec<K> {
        self.down.iter().filter(|(_, (_, t))| now.saturating_duration_since(*t) >= after).map(|(k, _)| *k).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.down.is_empty()
    }
}
