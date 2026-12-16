// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Repeats on a screen that has stopped changing. The viewer does not need them to keep going: it paints each frame as it
//! decodes, and its stall check counts any message, not only video. What it does need is a sharp last picture. At a constant
//! bitrate the frame that ends a movement is coarse, and nothing improves it once capture goes quiet, so the host feeds it again
//! a few times, slowly, until the encoder has nothing left to add; then it sends nothing until the screen changes.
//!
//! A clock or a ticker would start that again for ever, so only a large change does ([`Changes`]).

use std::time::{Duration, Instant};

/// Ten a second, against the thirty of the stock host.
pub const INTERVAL: Duration = Duration::from_millis(100);
/// Four seconds at most.
pub const MAX_REPEATS: usize = 40;
/// Small repeats in a row that mean the picture is finished.
const QUIET_REPEATS: u32 = 3;
/// Repeats after a small change, and one more for each frame the encoder still has to save on ([`Still::owed`]). They also bring out what the encoder holds back: never more than two frames
/// (`flow::MAX_IN_FLIGHT`).
pub const SMALL_REPEATS: usize = 3;
/// A change is large from a sixteenth of the picture on. The encoder's budget per frame is the same whatever changed, so a change of that
/// size has had more bits per pixel after its frame and three repeats than a whole picture has after its frame and all forty: 4 frames on
/// 1/16 against 41 on 1. The encoder's own frame sizes would not do: while it sharpens, a frame in which only a clock moved is as large as
/// any.
const LARGE: usize = 16;
/// A part that changed less than this long ago is not new when it changes again: a clock, a ticker, a small video.
const AGAIN: Duration = Duration::from_secs(2);
/// Width and height of the blocks the picture is compared in, in pixels.
pub const BLOCK: usize = 16;

#[derive(Debug, Default)]
pub struct Still {
    quiet: u32,
    /// Bits sent beyond the bitrate. After a large frame the encoder saves until they are made up for: its frames are tiny then because it
    /// may not spend, not because the picture is finished. At most [`MAX_REPEATS`] frames' worth, or long movement that went over would make
    /// every later change use all the repeats.
    over: usize,
}

impl Still {
    /// The picture has changed or must be sent again: what was finished no longer is.
    pub fn again(&mut self) {
        self.quiet = 0;
    }

    /// Note the size of any frame sent. `kbps` is for 30 fps, so each frame makes up for a thirtieth of it.
    pub fn sent(&mut self, bytes: usize, kbps: u32) {
        let share = kbps as usize * 1000 / 30;
        self.over = (self.over + bytes * 8).saturating_sub(share).min(MAX_REPEATS * share);
    }

    /// How many frames the encoder still has to save on.
    pub fn owed(&self, kbps: u32) -> usize {
        self.over.div_ceil((kbps as usize * 1000 / 30).max(1))
    }

    /// Note a repeat's size; true when no more are worth sending. Small is under an eighth of a frame's share of the bitrate
    /// at 30 fps: about 500 bytes at 1 Mbps.
    pub fn finished(&mut self, bytes: usize, kbps: u32) -> bool {
        self.sent(bytes, kbps);
        self.quiet = if self.over == 0 && bytes * 8 < kbps as usize * 125 / 30 { self.quiet + 1 } else { 0 };
        self.quiet >= QUIET_REPEATS
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The same picture, pixel for pixel.
    None,
    Small,
    /// The picture must be sharpened from the start.
    Large,
}

/// One plane of a picture: where it starts, its bytes per row, and how many bytes and rows of it belong to one block.
#[derive(Clone, Copy, Debug)]
pub struct Plane {
    pub offset: usize,
    pub stride: usize,
    pub wide: usize,
    pub high: usize,
}

/// How much of the screen changed, from the pictures themselves. One picture at a time may be small and yet the first of many, as when a
/// slide is wiped in, so new parts add up until there have been none for [`AGAIN`].
#[derive(Debug, Default)]
pub struct Changes {
    last: Vec<u8>,
    /// When each block last changed.
    at: Vec<Option<Instant>>,
    /// Blocks that changed in this picture.
    hit: Vec<bool>,
    new: usize,
    new_at: Option<Instant>,
}

impl Changes {
    /// `width` and `height` in pixels. The first picture, and one of another size, is a large change.
    pub fn look(&mut self, picture: &[u8], planes: &[Plane], width: usize, height: usize, now: Instant) -> Change {
        let (across, down) = (width.div_ceil(BLOCK), height.div_ceil(BLOCK));
        if self.last.len() != picture.len() || self.at.len() != across * down {
            *self = Self { last: picture.to_vec(), at: vec![None; across * down], ..Default::default() };
            return Change::Large;
        }
        self.hit.clear();
        self.hit.resize(across * down, false);
        for p in planes {
            let rows = self.last[p.offset..].chunks(p.stride).zip(picture[p.offset..].chunks(p.stride));
            for (row, (a, b)) in rows.take((height * p.high).div_ceil(BLOCK)).enumerate() {
                let y = row / p.high;
                if a == b {
                    continue;
                }
                let blocks = a.chunks(p.wide).zip(b.chunks(p.wide));
                for (hit, (a, b)) in self.hit[y * across..(y + 1) * across].iter_mut().zip(blocks) {
                    *hit = *hit || a != b;
                }
            }
        }
        self.last.copy_from_slice(picture);

        if self.new_at.is_some_and(|t| now.saturating_duration_since(t) >= AGAIN) {
            (self.new, self.new_at) = (0, None);
        }
        let mut changed = 0;
        for (at, _) in self.at.iter_mut().zip(&self.hit).filter(|(_, hit)| **hit) {
            changed += 1;
            if at.map_or(true, |t| now.saturating_duration_since(t) >= AGAIN) {
                self.new += 1;
                self.new_at = Some(now);
            }
            *at = Some(now);
        }
        if changed == 0 {
            Change::None
        } else if changed.max(self.new) * LARGE >= self.at.len() {
            (self.new, self.new_at) = (0, None);
            Change::Large
        } else {
            Change::Small
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_once_three_in_a_row_add_almost_nothing() {
        let mut s = Still::default();
        let sizes = [4000, 2000, 300, 900, 300, 200, 60, 60];
        assert_eq!(sizes.iter().position(|&b| s.finished(b, 1000)), Some(6));
    }

    #[test]
    fn keeps_going_while_the_picture_improves() {
        let mut s = Still::default();
        assert!((0..MAX_REPEATS).all(|_| !s.finished(3000, 1000)));
    }

    #[test]
    fn an_encoder_that_is_saving_is_not_finished() {
        let mut s = Still::default();
        s.sent(42_000, 1000); // about ten frames' worth
        s.again();
        let sizes = [150; 12];
        assert_eq!(sizes.iter().position(|&b| s.finished(b, 1000)), Some(11));
        // Nothing is left of it after that.
        s.again();
        assert_eq!(sizes.iter().position(|&b| s.finished(b, 1000)), Some(2));
    }

    #[test]
    fn what_an_encoder_has_to_save_has_a_limit() {
        let mut s = Still::default();
        s.sent(42_000, 1000);
        assert_eq!(s.owed(1000), 10);
        for _ in 0..10_000 {
            s.sent(42_000, 1000);
        }
        assert_eq!(s.owed(1000), MAX_REPEATS);
        for left in (0..MAX_REPEATS).rev() {
            s.sent(0, 1000);
            assert_eq!(s.owed(1000), left);
        }
        assert_eq!(Still::default().owed(0), 0);
    }

    const W: usize = 640;
    const H: usize = 480; // 40 by 30 blocks: 75 are a sixteenth
    const NV12: [Plane; 2] =
        [Plane { offset: 0, stride: W, wide: 16, high: 16 }, Plane { offset: W * H, stride: W, wide: 16, high: 8 }];

    struct Screen {
        changes: Changes,
        picture: Vec<u8>,
        now: Instant,
        shade: u8,
    }

    impl Screen {
        fn new() -> Self {
            let mut s = Self { changes: Changes::default(), picture: vec![0; W * H * 3 / 2], now: Instant::now(), shade: 0 };
            assert_eq!(s.look(), Change::Large, "the first picture");
            s
        }
        fn look(&mut self) -> Change {
            self.changes.look(&self.picture, &NV12, W, H, self.now)
        }
        /// So many blocks across and down, from this one on, get a new shade after `ms`.
        fn draw(&mut self, ms: u64, x: usize, y: usize, across: usize, down: usize) -> Change {
            self.now += Duration::from_millis(ms);
            self.shade = self.shade % 250 + 1;
            for row in y * BLOCK..(y + down) * BLOCK {
                self.picture[row * W + x * BLOCK..][..across * BLOCK].fill(self.shade);
            }
            self.look()
        }
    }

    #[test]
    fn the_line_is_at_a_sixteenth_of_the_picture() {
        let mut s = Screen::new();
        assert_eq!(s.draw(10_000, 0, 0, 37, 2), Change::Small); // 74 blocks
        assert_eq!(s.draw(10_000, 0, 0, 25, 3), Change::Large); // 75
        assert_eq!(s.draw(10_000, 0, 0, 40, 30), Change::Large); // a new slide
        s.now += Duration::from_secs(10);
        assert_eq!(s.look(), Change::None);
    }

    #[test]
    fn one_pixel_or_one_colour_is_a_small_change() {
        let mut s = Screen::new();
        *s.picture.last_mut().unwrap() = 9; // only a colour, in the last block
        assert_eq!((s.look(), s.look()), (Change::Small, Change::None));
        s.picture[0] = 9;
        assert_eq!((s.look(), s.look()), (Change::Small, Change::None));
    }

    #[test]
    fn a_clock_and_a_ticker_never_add_up_to_a_large_change() {
        // Each second for an hour, and thirty times a second for ten minutes. Together they are 45 blocks, and 90 would be large.
        for (ms, times) in [(1000, 3600), (33, 18_000)] {
            let mut s = Screen::new();
            for _ in 0..times {
                assert_eq!(s.draw(ms, 0, 29, 40, 1), Change::Small);
                assert_eq!(s.draw(0, 35, 0, 5, 1), Change::Small);
            }
            // And a new slide behind them still counts.
            assert_eq!(s.draw(ms, 0, 1, 40, 28), Change::Large);
        }
    }

    #[test]
    fn a_clock_of_minutes_does_not_add_up_either() {
        let mut s = Screen::new();
        assert!((0..600).all(|_| s.draw(60_000, 35, 0, 5, 1) == Change::Small));
    }

    #[test]
    fn a_slide_that_comes_in_bit_by_bit_is_a_large_change_every_time() {
        let mut s = Screen::new();
        for _ in 0..5 {
            s.now += Duration::from_secs(4);
            // One column of 30 blocks at a time, in 1.3 s: large at every third, and the last column is at most two after one.
            let large: Vec<usize> = (0..40).filter(|x| s.draw(33, *x, 0, 1, 30) == Change::Large).collect();
            assert_eq!((large.len(), large.last()), (13, Some(&38)));
        }
    }

    #[test]
    fn another_size_is_a_large_change() {
        let mut s = Screen::new();
        s.now += Duration::from_secs(1);
        let half = vec![0; W * H * 3 / 4];
        let planes = [Plane { offset: 0, stride: W, wide: 16, high: 16 }, Plane { offset: W * H / 2, stride: W, wide: 16, high: 8 }];
        assert_eq!(s.changes.look(&half, &planes, W, H / 2, s.now), Change::Large);
        assert_eq!(s.changes.look(&half, &planes, W, H / 2, s.now), Change::None);
    }

    #[test]
    fn an_odd_size_with_padded_rows_is_covered_to_its_last_pixel() {
        // 17 by 17 pixels, I420, rows of 32 and 16 bytes.
        let planes = [(0, 32, 16, 16), (32 * 17, 16, 8, 8), (32 * 17 + 16 * 9, 16, 8, 8)].map(|(offset, stride, wide, high)| Plane { offset, stride, wide, high });
        let mut picture = vec![0; 32 * 17 + 2 * 16 * 9];
        let (mut c, now) = (Changes::default(), Instant::now());
        c.look(&picture, &planes, 17, 17, now);
        for at in [32 * 16 + 16, 32 * 17 + 16 * 8 + 8, 32 * 17 + 16 * 17 + 8] {
            picture[at] = 1;
            assert_eq!(c.look(&picture, &planes, 17, 17, now), Change::Large); // one block of four
            assert_eq!(c.hit, [false, false, false, true]);
        }
    }
}
