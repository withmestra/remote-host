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
/// a new press is refused.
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
    /// `conn` pressed `key`. Pressed again (a repeat), it keeps its first time, so the timeout still counts from the press. False when the
    /// connection already holds [`MAX_PER_CONN`] other inputs: the press is refused and not recorded, and the caller must not make it, so that
    /// nothing is ever down that is not recorded.
    #[must_use]
    pub fn press(&mut self, conn: i32, key: K, now: Instant) -> bool {
        let mine = self.down.values().filter(|o| o.contains_key(&conn)).count();
        let new = !self.down.get(&key).is_some_and(|o| o.contains_key(&conn));
        if new && mine >= MAX_PER_CONN {
            return false;
        }
        self.down.entry(key).or_default().entry(conn).or_insert(now);
        true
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

/// How many times a release is looked at again while it is still seen down, and the wait between looks (ms). Windows has not taken an
/// injected up event yet when the call returns.
pub const SETTLE_CHECKS: usize = 10;
pub const SETTLE_WAIT_MS: u64 = 2;

/// Whether a key or button that has just been let go of is still down after it has had a chance to settle: looks at once, and while it is
/// still seen down, waits and looks again, up to `SETTLE_CHECKS` looks in all. Up at once costs no wait.
pub fn still_down_after_settle(mut is_down: impl FnMut() -> bool, mut wait: impl FnMut()) -> bool {
    for look in 0..SETTLE_CHECKS {
        if !is_down() {
            return false;
        }
        if look + 1 < SETTLE_CHECKS {
            wait();
        }
    }
    true
}

#[cfg(test)]
mod settle_tests {
    use super::*;

    #[test]
    fn up_at_once_is_up_with_no_wait() {
        let (mut looks, mut waits) = (0, 0);
        assert!(!still_down_after_settle(|| { looks += 1; false }, || waits += 1));
        assert_eq!((looks, waits), (1, 0));
    }

    #[test]
    fn down_then_up_after_k_looks_is_up() {
        for k in 1..SETTLE_CHECKS {
            let (mut looks, mut waits) = (0, 0);
            assert!(!still_down_after_settle(|| { looks += 1; looks <= k }, || waits += 1));
            assert_eq!((looks, waits), (k + 1, k));
        }
    }

    #[test]
    fn never_up_is_down_after_the_bound() {
        let (mut looks, mut waits) = (0, 0);
        assert!(still_down_after_settle(|| { looks += 1; true }, || waits += 1));
        assert_eq!((looks, waits), (SETTLE_CHECKS, SETTLE_CHECKS - 1));
    }
}
