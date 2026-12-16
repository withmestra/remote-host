// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Whether this machine offers H.264: only once a probe has shown that a hardware encoder works, and not for a while after one
//! has failed in a session. Time is passed in, so the rules can be tested.

use std::time::{Duration, Instant};

use crate::probe::Report;

/// Wait after the first failure before probing again; doubles with each further one.
pub const FIRST_RETRY: Duration = Duration::from_secs(5 * 60);
const MAX_DOUBLINGS: u32 = 6; // 5 min to 5 h 20
/// Encoders replaced in mid-session before H.264 is given up, however far apart they failed.
pub const MAX_REPLACED: u32 = 3;
/// Failures and replacements are forgotten after this long without either.
pub const FORGET: Duration = Duration::from_secs(24 * 3600);

/// After one more failure than `before`.
fn wait(before: u32) -> Duration {
    FIRST_RETRY * 2u32.pow(before.min(MAX_DOUBLINGS))
}

#[derive(Debug, Default)]
pub struct Gate {
    ready: Option<Report>,
    probing: bool,
    failures: u32,
    retry_at: Option<Instant>,
    replaced: u32,
    last_trouble: Option<Instant>,
    refused: Vec<Refused>,
    /// Sizes refused since an encoder last opened.
    in_a_row: u32,
}

/// A picture size the encoder did not open for.
#[derive(Debug)]
struct Refused {
    size: (u32, u32),
    times: u32,
    retry_at: Instant,
}

impl Gate {
    pub const fn new() -> Self {
        Self { ready: None, probing: false, failures: 0, retry_at: None, replaced: 0, last_trouble: None, refused: Vec::new(), in_a_row: 0 }
    }

    /// No probe for this long: the host has crashed before (`history.rs`).
    pub fn hold(&mut self, wait: Duration, now: Instant) {
        self.retry_at = Some(now + wait);
    }

    /// What the probe found, if H.264 may be offered now.
    pub fn ready(&self) -> Option<&Report> {
        self.ready.as_ref()
    }

    /// True if the caller must run a probe now and hand its result to [`Gate::probed`]. One runs at a time.
    pub fn claim_probe(&mut self, now: Instant) -> bool {
        if self.ready.is_some() || self.probing || self.retry_at.map_or(false, |t| now < t) {
            return false;
        }
        self.probing = true;
        true
    }

    pub fn probed(&mut self, report: Report, now: Instant) {
        self.probing = false;
        if report.ok {
            self.ready = Some(report);
        } else {
            self.failed(now);
        }
    }

    /// The encoder failed, in a probe or in a session. The sessions that were using it move to another codec.
    pub fn failed(&mut self, now: Instant) {
        self.trouble(now);
        self.ready = None;
        self.retry_at = Some(now + wait(self.failures));
        self.failures = self.failures.saturating_add(1);
    }

    /// No encoder opened for a display of this size. That is the size's fault, a limit of the encoder's, and the other displays
    /// keep H.264; unless a second size is refused before any encoder has opened, which is the driver's. True if it is, and
    /// H.264 is withdrawn.
    pub fn refused(&mut self, size: (u32, u32), now: Instant) -> bool {
        let again = self.refused.iter_mut().find(|r| r.size == size);
        let times = again.as_ref().map_or(0, |r| r.times);
        let retry_at = now + wait(times);
        match again {
            Some(r) => (r.times, r.retry_at) = (times + 1, retry_at),
            None => {
                self.in_a_row += 1;
                self.refused.push(Refused { size, times: 1, retry_at });
            }
        }
        if self.in_a_row < 2 {
            return false;
        }
        self.in_a_row = 0;
        self.refused.clear();
        self.failed(now);
        true
    }

    pub fn opened(&mut self, size: (u32, u32)) {
        self.in_a_row = 0;
        self.refused.retain(|r| r.size != size);
    }

    /// Whether an encoder of this size may be tried.
    pub fn takes(&self, size: (u32, u32), now: Instant) -> bool {
        !self.refused.iter().any(|r| r.size == size && now < r.retry_at)
    }

    /// An encoder failed in a session and a new one took over: a freeze of a second or so. True when that has happened too
    /// often and the session must move to another codec. Counted here and not per stream, as a stream lasts only until the next
    /// viewer joins.
    pub fn replaced(&mut self, now: Instant) -> bool {
        self.trouble(now);
        self.replaced = self.replaced.saturating_add(1);
        self.replaced > MAX_REPLACED
    }

    fn trouble(&mut self, now: Instant) {
        if self.last_trouble.map_or(false, |t| now.saturating_duration_since(t) >= FORGET) {
            (self.failures, self.replaced) = (0, 0);
        }
        self.last_trouble = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Report {
        Report { ok: true, ..Default::default() }
    }

    #[test]
    fn nothing_is_offered_before_a_probe_succeeds() {
        let (mut g, t) = (Gate::new(), Instant::now());
        assert!(g.ready().is_none());
        assert!(g.claim_probe(t));
        assert!(!g.claim_probe(t), "two probes at once");
        assert!(g.ready().is_none());
        g.probed(good(), t);
        assert!(g.ready().is_some());
        assert!(!g.claim_probe(t));
    }

    #[test]
    fn a_failed_probe_is_tried_again_later() {
        let (mut g, t) = (Gate::new(), Instant::now());
        assert!(g.claim_probe(t));
        g.probed(Report::default(), t);
        assert!(!g.claim_probe(t + FIRST_RETRY - Duration::from_secs(1)));
        assert!(g.claim_probe(t + FIRST_RETRY));
        g.probed(good(), t + FIRST_RETRY);
        assert!(g.ready().is_some());
    }

    /// One every 4 minutes or every 4 hours: both end.
    #[test]
    fn an_encoder_replaced_again_and_again_is_given_up_however_slowly_it_fails() {
        for apart in [Duration::from_secs(12), Duration::from_secs(4 * 60), Duration::from_secs(4 * 3600)] {
            let (mut g, t) = (Gate::new(), Instant::now());
            let ends: Vec<_> = (0..5).map(|i| g.replaced(t + apart * i)).collect();
            assert_eq!(ends, [false, false, false, true, true], "{apart:?}");
            // Offered again after a later probe, it has used up its chances until a day goes by without trouble.
            assert!(g.replaced(t + apart * 5));
            assert!(!g.replaced(t + apart * 5 + FORGET));
        }
    }

    #[test]
    fn a_size_that_does_not_open_costs_only_displays_of_that_size() {
        let (mut g, t) = (Gate::new(), Instant::now());
        g.claim_probe(t);
        g.probed(good(), t);
        let (wall, desk) = ((7680, 1080), (1920, 1080));
        g.opened(desk);
        assert!(!g.refused(wall, t));
        assert!(g.ready().is_some() && g.takes(desk, t) && !g.takes(wall, t));
        // Tried again later, and after twice as long when it fails again.
        assert!(g.takes(wall, t + FIRST_RETRY));
        assert!(!g.refused(wall, t + FIRST_RETRY));
        assert!(!g.takes(wall, t + FIRST_RETRY * 2) && g.takes(wall, t + FIRST_RETRY * 3));
        g.opened(wall);
        assert!(g.takes(wall, t));
        // Two sizes with none opened between them: it is the driver.
        assert!(!g.refused(wall, t));
        g.opened(desk);
        assert!(!g.refused((800, 600), t));
        assert!(g.refused(desk, t) && g.ready().is_none() && !g.claim_probe(t));
    }

    #[test]
    fn old_failures_are_forgotten() {
        let (mut g, t) = (Gate::new(), Instant::now());
        (0..6).for_each(|_| g.failed(t));
        g.failed(t + FORGET);
        assert!(g.claim_probe(t + FORGET + FIRST_RETRY));
    }

    #[test]
    fn a_crash_holds_the_first_probe_back() {
        let (mut g, t) = (Gate::new(), Instant::now());
        g.hold(FIRST_RETRY, t);
        assert!(!g.claim_probe(t) && g.claim_probe(t + FIRST_RETRY));
    }

    #[test]
    fn a_session_failure_withdraws_h264_for_longer_each_time() {
        let (mut g, mut t) = (Gate::new(), Instant::now());
        let mut waits = Vec::new();
        for _ in 0..9 {
            assert!(g.claim_probe(t));
            g.probed(good(), t);
            g.failed(t);
            assert!(g.ready().is_none());
            let mut wait = FIRST_RETRY;
            while !g.claim_probe(t + wait) {
                wait *= 2;
            }
            g.probing = false;
            waits.push((wait.as_secs() / FIRST_RETRY.as_secs()) as u32);
            t += wait;
        }
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 64, 64]);
    }
}
