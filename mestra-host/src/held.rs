//! What sessions have pressed and not yet let go: keys and mouse buttons. The input service records each press here and drops it on
//! the release, so when a session ends for any reason the host can let go of everything that session still holds at once, and not
//! after the six minutes a key was left to the timeout (a mouse button was never let go). The bookkeeping lives here, free of the
//! input library, so it is tested alone; `rustdesk/src/server/input_service.rs` does the releasing.
//!
//! There is one PC and one Ctrl. A key or button that two sessions hold is down until the last of them lets go or ends; a session that
//! ends lets go only of what no other session holds.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

/// The most distinct inputs one connection may hold down at once. A viewer can send a key-down for any character and never let go; past this
/// the one held longest is let go of.
pub const MAX_PER_CONN: usize = 64;

/// Inputs held down, each with the connections that pressed it and when.
pub struct Held<K> {
    down: HashMap<K, HashMap<i32, Instant>>,
}

impl<K> Default for Held<K> {
    fn default() -> Self {
        Self { down: HashMap::new() }
    }
}

impl<K: Hash + Eq + Copy> Held<K> {
    /// `conn` pressed `key`. Pressed again (a repeat), it keeps its first time, so the timeout still counts from the press. If that makes more
    /// than [`MAX_PER_CONN`] for the connection, the one it has held longest is dropped from the record and returned, for the caller to let go of.
    #[must_use]
    pub fn press(&mut self, conn: i32, key: K, now: Instant) -> Option<K> {
        self.down.entry(key).or_default().entry(conn).or_insert(now);
        let mine: Vec<(K, Instant)> = self.down.iter().filter_map(|(k, o)| o.get(&conn).map(|t| (*k, *t))).collect();
        if mine.len() <= MAX_PER_CONN {
            return None;
        }
        let (oldest, _) = mine.into_iter().filter(|(k, _)| *k != key).min_by_key(|(_, t)| *t)?;
        let sole = self.down.get(&oldest).is_some_and(|o| o.len() == 1);
        self.forget(conn, &oldest);
        sole.then_some(oldest)
    }

    /// `conn` let go of `key`: it holds it no more. The record of the key goes when nobody holds it.
    pub fn release(&mut self, conn: i32, key: &K) {
        self.forget(conn, key);
    }

    /// The connection ended. It holds nothing now: what others hold stays recorded, and what only it held is returned, still recorded as its
    /// own, for the caller to let go of and then [`Held::done`]. One that could not be let go of stays for the timeout ([`Held::older_than`]).
    pub fn end_conn(&mut self, conn: i32) -> Vec<K> {
        let mine: Vec<K> = self.down.iter().filter(|(_, o)| o.contains_key(&conn)).map(|(k, _)| *k).collect();
        let mut alone = vec![];
        for k in mine {
            if self.down.get(&k).is_some_and(|o| o.len() == 1) {
                alone.push(k);
            } else {
                self.forget(conn, &k);
            }
        }
        alone
    }

    /// `key`, of the connection that ended, has been let go of.
    pub fn done(&mut self, conn: i32, key: &K) {
        self.forget(conn, key);
    }

    fn forget(&mut self, conn: i32, key: &K) {
        if let Some(o) = self.down.get_mut(key) {
            o.remove(&conn);
            if o.is_empty() {
                self.down.remove(key);
            }
        }
    }

    /// Everything held by anyone, removed from the record.
    pub fn take_all(&mut self) -> Vec<K> {
        self.down.drain().map(|(k, _)| k).collect()
    }

    /// What has been held for `after` or longer (the stuck-input backstop), still recorded: the caller removes it as it lets go. A key that a
    /// session pressed lately is not stuck, whoever else pressed it long ago.
    pub fn older_than(&self, now: Instant, after: Duration) -> Vec<K> {
        let age = |o: &HashMap<i32, Instant>| o.values().map(|t| now.saturating_duration_since(*t)).min().unwrap_or_default();
        self.down.iter().filter(|(_, o)| age(o) >= after).map(|(k, _)| *k).collect()
    }

    /// Forgets `key` for everyone, as it is let go of.
    pub fn clear(&mut self, key: &K) {
        self.down.remove(key);
    }

    pub fn is_empty(&self) -> bool {
        self.down.is_empty()
    }
}
