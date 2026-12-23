// SPDX-License-Identifier: AGPL-3.0-only
//! A captured picture, and the one place the capture thread leaves the latest one for the sessions and the notice check.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The time pictures are stamped with and aged by: the system's, or a test's own, so a rule that is about how old a picture is can be
/// tested without waiting.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// One picture of the whole output: 4 bytes a pixel in memory order blue, green, red, unused (what `wl_shm` calls XRGB8888 on a
/// little-endian machine). The capture turns any other format into this one.
pub struct Frame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub data: Vec<u8>,
    pub at: Instant,
}

impl Frame {
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let o = y as usize * self.stride + x as usize * 4;
        [self.data[o + 2], self.data[o + 1], self.data[o]] // r, g, b
    }
}

#[derive(Default)]
struct Inner {
    latest: Option<Arc<Frame>>,
    seq: u64,
    /// The capture has ended; waiters give up.
    closed: bool,
    /// How many sessions (and notices being put up) want pictures now. With none, the capture parks: a screen nobody is watching is
    /// not read back and copied, whatever it is playing.
    wanted: usize,
    /// Someone needs a picture now, not at the next change of the screen (a band that is not in the last one).
    fresh: bool,
}

/// What the capture thread publishes to. Sessions wait on it for a picture newer than the last they sent.
pub struct Hub {
    inner: Mutex<Inner>,
    cv: Condvar,
    clock: Arc<dyn Clock>,
}

impl Default for Hub {
    fn default() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }
}

/// A claim on the capture: while one is held, pictures are taken.
pub struct Want {
    hub: Arc<Hub>,
}

impl Drop for Want {
    fn drop(&mut self) {
        self.hub.inner.lock().unwrap().wanted -= 1;
    }
}

impl Hub {
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self { inner: Mutex::default(), cv: Condvar::new(), clock }
    }

    /// The hub's time: what a picture's age is read against.
    pub fn now(&self) -> Instant {
        self.clock.now()
    }

    /// Pictures are wanted until the returned claim is dropped. Pictures taken before this call are not what the claimant wants:
    /// it waits for a number above [`seq`](Self::seq) as it stood when it asked.
    pub fn want(self: &Arc<Self>) -> Want {
        self.inner.lock().unwrap().wanted += 1;
        self.cv.notify_all();
        Want { hub: self.clone() }
    }

    /// Asks the capture for a picture now, whether or not the screen has changed.
    pub fn ask_fresh(&self) {
        self.inner.lock().unwrap().fresh = true;
    }

    /// For the capture: whether a picture was asked for, and the asking is over.
    pub fn take_fresh(&self) -> bool {
        std::mem::take(&mut self.inner.lock().unwrap().fresh)
    }

    pub fn wanted(&self) -> usize {
        self.inner.lock().unwrap().wanted
    }

    /// The number of the latest picture, 0 before the first.
    pub fn seq(&self) -> u64 {
        self.inner.lock().unwrap().seq
    }

    /// For the capture: waits until pictures are wanted, or `timeout` passes, or the hub is closed. True when they are.
    pub fn wait_wanted(&self, timeout: Duration) -> bool {
        let g = self.inner.lock().unwrap();
        let (g, _) = self.cv.wait_timeout_while(g, timeout, |i| !i.closed && i.wanted == 0).unwrap();
        g.wanted > 0
    }

    pub fn publish(&self, width: u32, height: u32, stride: usize, data: Vec<u8>) -> u64 {
        let mut g = self.inner.lock().unwrap();
        g.seq += 1;
        let seq = g.seq;
        g.latest = Some(Arc::new(Frame { seq, width, height, stride, data, at: self.clock.now() }));
        self.cv.notify_all();
        seq
    }

    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.inner.lock().unwrap().latest.clone()
    }

    pub fn close(&self) {
        self.inner.lock().unwrap().closed = true;
        self.cv.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.inner.lock().unwrap().closed
    }

    /// The latest picture, once it is newer than `after`; `None` when `timeout` passes first, or the capture has ended.
    pub fn wait_newer(&self, after: u64, timeout: Duration) -> Option<Arc<Frame>> {
        let g = self.inner.lock().unwrap();
        let (g, _) = self.cv.wait_timeout_while(g, timeout, |i| !i.closed && i.latest.as_ref().is_none_or(|f| f.seq <= after)).unwrap();
        g.latest.clone().filter(|f| f.seq > after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_capture_is_wanted_while_a_claim_is_held_and_not_after() {
        let hub = Arc::new(Hub::default());
        assert_eq!(hub.wanted(), 0);
        assert!(!hub.wait_wanted(Duration::from_millis(1)), "nobody wants pictures: the capture parks");
        let a = hub.want();
        let b = hub.want();
        assert_eq!(hub.wanted(), 2);
        assert!(hub.wait_wanted(Duration::from_millis(1)));
        drop(a);
        assert_eq!(hub.wanted(), 1);
        drop(b);
        assert_eq!(hub.wanted(), 0);
    }

    #[test]
    fn a_claimant_waits_for_a_picture_taken_after_it_asked() {
        let hub = Arc::new(Hub::default());
        hub.publish(2, 2, 8, vec![0; 16]); // taken long ago, while nobody watched
        let _w = hub.want();
        let from = hub.seq();
        assert!(hub.wait_newer(from, Duration::from_millis(1)).is_none(), "the old picture is not what was asked for");
        hub.publish(2, 2, 8, vec![1; 16]);
        assert_eq!(hub.wait_newer(from, Duration::from_millis(1)).unwrap().data[0], 1);
    }
}
