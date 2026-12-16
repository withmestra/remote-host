// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Keyframe scheduling: periodic GOP plus on-demand requests, with a floor between keyframes
//! so a burst of viewer requests cannot turn into a stream of keyframes.

#[derive(Clone, Debug)]
pub struct KeyframeScheduler {
    gop: u32,
    min_gap: u32,
    since_key: u32,
    requested: bool,
    first: bool,
}

impl KeyframeScheduler {
    /// `gop` frames between keyframes (0 = never periodic); `min_gap` frames minimum between any two.
    pub fn new(gop: u32, min_gap: u32) -> Self {
        Self { gop, min_gap, since_key: 0, requested: false, first: true }
    }

    pub fn request(&mut self) {
        self.requested = true;
    }

    pub fn set_gop(&mut self, gop: u32) {
        self.gop = gop;
    }

    /// Call once per input frame; true means force a keyframe on this one.
    pub fn next_is_key(&mut self) -> bool {
        let key = if self.first {
            true
        } else if self.since_key < self.min_gap {
            false
        } else {
            self.requested || (self.gop > 0 && self.since_key >= self.gop)
        };
        if key {
            self.first = false;
            self.requested = false;
            self.since_key = 1;
        } else {
            self.since_key += 1;
        }
        key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &mut KeyframeScheduler, n: usize) -> Vec<bool> {
        (0..n).map(|_| s.next_is_key()).collect()
    }

    #[test]
    fn first_frame_and_gop() {
        let mut s = KeyframeScheduler::new(4, 0);
        assert_eq!(run(&mut s, 9), [true, false, false, false, true, false, false, false, true]);
    }

    #[test]
    fn on_demand_resets_gop() {
        let mut s = KeyframeScheduler::new(4, 0);
        run(&mut s, 2);
        s.request();
        assert_eq!(run(&mut s, 6), [true, false, false, false, true, false]);
    }

    #[test]
    fn min_gap_holds_back_requests() {
        let mut s = KeyframeScheduler::new(0, 3);
        assert!(s.next_is_key());
        s.request();
        // since_key is 1, then 2, then 3: honoured on the third frame after
        assert_eq!(run(&mut s, 4), [false, false, true, false]);
    }

    #[test]
    fn gop_zero_is_request_only() {
        let mut s = KeyframeScheduler::new(0, 0);
        assert_eq!(run(&mut s, 5), [true, false, false, false, false]);
    }
}
