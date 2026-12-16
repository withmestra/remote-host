// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! One display's H.264 stream: an encoder, and the decision of when it has failed for good.
//!
//! A failing encoder is replaced once by a fresh one (a GPU reset or a driver update kills every open encoder, and the next one
//! works). If the fresh one fails too, or the first is stuck inside the driver, [`Stream::encode`] returns the error and the host
//! moves the session to another codec. The host also counts the replacements ([`Stream::replaced`]): see `gate.rs`.

use crate::config::{EncoderConfig, MAX_BITRATE_KBPS, MIN_BITRATE_KBPS};
use crate::{Encoder, Error, Frame, Packet};

pub type BoxEncoder = Box<dyn Encoder + Send>;
pub type Opener = Box<dyn Fn(EncoderConfig) -> Result<BoxEncoder, Error> + Send>;

/// Encodes in a row with no output before a new encoder counts as dead. It must give its first picture.
pub const MAX_EMPTY: u32 = 3;
/// The same once it has given one: rate control may skip a few. Half a second at 30 frames a second.
pub const MAX_SKIPPED: u32 = 15;
/// Frames that may come out before a requested key frame does. The scheduler keeps 4 frames between two, and an encoder may hold one back.
pub const MAX_KEY_WAIT: u32 = 8;
/// Frames a replacement must encode before a later failure earns another replacement.
pub const PROVEN_AFTER: u32 = 300;

pub struct Stream {
    open: Opener,
    cfg: EncoderConfig,
    /// `None` after a replacement did not open.
    enc: Option<BoxEncoder>,
    last_pts_us: i64,
    empty: u32,
    /// This encoder has given a picture.
    started: bool,
    /// Encodes since a key frame was asked for, until it comes.
    key_wait: Option<u32>,
    /// Frames encoded since the last replacement; `None` before the first.
    since_reopen: Option<u32>,
    replaced: bool,
}

impl Stream {
    pub fn new(cfg: EncoderConfig, open: Opener) -> Result<Self, Error> {
        let enc = Some(open(cfg.clone())?);
        Ok(Self { open, cfg, enc, last_pts_us: -1, empty: 0, started: false, key_wait: None, since_reopen: None, replaced: false })
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.cfg
    }

    /// The packets that came out, usually one. None means the encoder still owes a frame, which is not a failure.
    /// An error means H.264 is over for this session.
    pub fn encode(&mut self, data: &[u8], pts_ms: i64) -> Result<Vec<Packet>, Error> {
        // Encoders need strictly rising times; a repeated frame can share its millisecond with the one before.
        let pts_us = (pts_ms * 1000).max(self.last_pts_us + 1);
        self.last_pts_us = pts_us;
        let frame = Frame { data, stride: 0, pts_us };
        let why = match self.attempt(&frame) {
            Ok(out) => return Ok(out),
            // The host's mistake, not the encoder's: a new encoder would refuse the same frame.
            Err(e @ Error::Frame(_)) => return Err(e),
            Err(e @ Error::Stuck(_)) => return Err(e),
            Err(e) => e,
        };
        if self.since_reopen.map_or(false, |n| n < PROVEN_AFTER) {
            return Err(why);
        }
        self.reopen().map_err(|e| Error::Encode(format!("{why}; and a new encoder did not open: {e}")))?;
        self.attempt(&frame).map_err(|e| Error::Encode(format!("{why}; and a new encoder failed: {e}")))
    }

    fn attempt(&mut self, frame: &Frame) -> Result<Vec<Packet>, Error> {
        let enc = self.enc.as_mut().ok_or_else(|| Error::Unavailable("it has been closed".into()))?;
        let out = enc.encode(frame)?;
        if let Some(n) = self.since_reopen.as_mut() {
            *n = n.saturating_add(1);
        }
        if out.is_empty() {
            self.empty += 1;
            let most = if self.started { MAX_SKIPPED } else { MAX_EMPTY };
            if self.empty >= most {
                return Err(Error::Encode(format!("no output for {most} frames")));
            }
            return Ok(out); // and no answer yet to a key-frame request
        }
        (self.empty, self.started) = (0, true);
        if out.iter().any(|p| p.key) {
            self.key_wait = None;
        } else if let Some(n) = self.key_wait.as_mut() {
            *n += 1;
            if *n >= MAX_KEY_WAIT {
                return Err(Error::Encode(format!("no key frame {MAX_KEY_WAIT} frames after it was asked for")));
            }
        }
        Ok(out)
    }

    fn reopen(&mut self) -> Result<(), Error> {
        self.enc = None; // closed first: some drivers have one session to give
        self.enc = Some((self.open)(self.cfg.clone())?);
        self.replaced = true;
        self.since_reopen = Some(0);
        (self.empty, self.started) = (0, false);
        self.key_wait = None; // a new encoder starts with one
        Ok(())
    }

    /// Whether the encoder has been replaced since this was last asked.
    pub fn replaced(&mut self) -> bool {
        std::mem::take(&mut self.replaced)
    }

    pub fn request_keyframe(&mut self) {
        if let Some(enc) = &mut self.enc {
            enc.request_keyframe();
        }
        self.key_wait.get_or_insert(0);
    }

    /// The encoder has something to send that only another `encode` will bring out: a frame it holds, or a key frame asked for.
    /// On a screen that has stopped changing the host feeds the last picture again while this is true.
    pub fn owes_output(&self) -> bool {
        self.key_wait.is_some() || self.empty > 0 || self.enc.as_ref().map_or(false, |e| e.pending() > 0)
    }

    /// The old rate stays if the encoder refuses.
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<(), Error> {
        if kbps == self.cfg.bitrate_kbps {
            return Ok(());
        }
        if let Some(enc) = &mut self.enc {
            enc.set_bitrate(kbps)?;
        }
        self.cfg.bitrate_kbps = kbps;
        Ok(())
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.cfg.bitrate_kbps
    }
}

/// RustDesk's H.264 bitrate for a quality ratio (`calc_bitrate` in its `hwcodec.rs`, desktop branch): twice the VP9 rate for
/// small pictures, falling towards the same rate for large ones. `base_kbps` is scrap's `base_bitrate(width, height)`.
pub fn bitrate_kbps(base_kbps: u32, ratio: f32) -> u32 {
    let base = base_kbps as f32 * ratio;
    let factor = if base > 2000.0 { 1.0 + 1.0 / (1.0 + (base - 2000.0) * 0.001) } else { 2.0 };
    ((base * factor) as u32).clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annexb::ParamSets;
    use crate::fake::FakeEncoder;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    fn cfg() -> EncoderConfig {
        EncoderConfig { width: 64, height: 64, gop_frames: 0, ..Default::default() }
    }

    /// Each open takes the next fake; `None`, or running out, is an encoder that does not open.
    fn stream(fakes: Vec<Option<fn(&mut FakeEncoder)>>) -> (Result<Stream, Error>, Arc<Mutex<Vec<EncoderConfig>>>) {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let log = opened.clone();
        let fakes = Mutex::new(VecDeque::from(fakes));
        let s = Stream::new(
            cfg(),
            Box::new(move |c| {
                log.lock().unwrap().push(c.clone());
                let tweak = fakes.lock().unwrap().pop_front().flatten().ok_or_else(|| Error::Unavailable("gone".into()))?;
                let mut f = FakeEncoder::new(c)?;
                tweak(&mut f);
                Ok(Box::new(f))
            }),
        );
        (s, opened)
    }

    fn pic() -> Vec<u8> {
        vec![0; cfg().frame_len()]
    }

    #[test]
    fn an_encoder_that_does_not_open_is_an_error() {
        assert!(stream(vec![None]).0.is_err());
    }

    #[test]
    fn starts_with_a_complete_key_frame_and_rising_times() {
        let mut s = stream(vec![Some(|_| {})]).0.unwrap();
        let a = s.encode(&pic(), 5).unwrap();
        assert!(a[0].key && ParamSets::from_annexb(&a[0].data).is_complete());
        assert!(a[0].data.starts_with(&[0, 0, 0, 1]));
        let b = s.encode(&pic(), 5).unwrap();
        assert!(!b[0].key && b[0].pts_us > a[0].pts_us);
        assert!(!s.owes_output());
    }

    #[test]
    fn one_failure_is_replaced_in_place_with_a_key_frame_at_the_current_bitrate() {
        let (s, opened) = stream(vec![Some(|f| f.fail_next = true), Some(|_| {})]);
        let mut s = s.unwrap();
        s.set_bitrate(900).unwrap();
        let out = s.encode(&pic(), 0).unwrap();
        assert!(out[0].key);
        let opened = opened.lock().unwrap();
        assert_eq!((opened.len(), opened[1].bitrate_kbps), (2, 900));
        assert!(s.replaced() && !s.replaced());
    }

    #[test]
    fn a_stuck_encoder_is_not_replaced() {
        let (s, opened) = stream(vec![Some(|f| f.stuck = true), Some(|_| {})]);
        assert!(matches!(s.unwrap().encode(&pic(), 0), Err(Error::Stuck(_))));
        assert_eq!(opened.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_old_encoder_is_closed_before_the_new_one_opens() {
        struct Only(FakeEncoder, Arc<Mutex<u32>>);
        impl Encoder for Only {
            fn new(_: EncoderConfig) -> Result<Self, Error> {
                unreachable!()
            }
            fn encode(&mut self, f: &Frame) -> Result<Vec<Packet>, Error> {
                self.0.encode(f)
            }
            fn request_keyframe(&mut self) {}
            fn set_bitrate(&mut self, _: u32) -> Result<(), Error> {
                Ok(())
            }
            fn flush(&mut self) -> Result<Vec<Packet>, Error> {
                Ok(Vec::new())
            }
        }
        impl Drop for Only {
            fn drop(&mut self) {
                *self.1.lock().unwrap() -= 1;
            }
        }
        // A driver with one session to give, whose first encoder fails.
        let (open, opened) = (Arc::new(Mutex::new(0)), Mutex::new(0));
        let mut s = Stream::new(
            cfg(),
            Box::new(move |c| {
                if *open.lock().unwrap() > 0 {
                    return Err(Error::Unavailable("busy".into()));
                }
                *open.lock().unwrap() += 1;
                *opened.lock().unwrap() += 1;
                let mut f = FakeEncoder::new(c)?;
                f.fail_next = *opened.lock().unwrap() == 1;
                Ok(Box::new(Only(f, open.clone())))
            }),
        )
        .unwrap();
        assert!(s.encode(&pic(), 0).unwrap()[0].key);
    }

    #[test]
    fn a_replacement_that_fails_ends_h264() {
        let fail: fn(&mut FakeEncoder) = |f| f.fail_next = true;
        assert!(stream(vec![Some(fail), Some(fail), Some(|_| {})]).0.unwrap().encode(&pic(), 0).is_err());
        assert!(stream(vec![Some(fail), None]).0.unwrap().encode(&pic(), 0).is_err());
    }

    #[test]
    fn a_second_failure_soon_after_is_final_and_a_late_one_is_not() {
        let deaf: fn(&mut FakeEncoder) = |f| f.deaf = true; // fails MAX_KEY_WAIT frames after a key request
        for (frames, survives) in [(10, false), (PROVEN_AFTER, true)] {
            let mut s = stream(vec![Some(|f| f.fail_next = true), Some(deaf), Some(|_| {})]).0.unwrap();
            for i in 0..frames {
                s.encode(&pic(), i as i64 * 33).unwrap();
            }
            s.request_keyframe();
            let r: Vec<_> = (0..MAX_KEY_WAIT).map(|i| s.encode(&pic(), 100_000 + i as i64 * 33)).collect();
            assert_eq!(r.iter().all(|r| r.is_ok()), survives);
            if survives {
                assert!(r.last().unwrap().as_ref().unwrap()[0].key);
            }
        }
    }

    #[test]
    fn a_slow_start_is_not_a_failure_but_a_silent_encoder_is() {
        let mut s = stream(vec![Some(|f| f.mute = MAX_EMPTY - 1)]).0.unwrap();
        for _ in 1..MAX_EMPTY {
            assert!(s.encode(&pic(), 0).unwrap().is_empty());
            assert!(s.owes_output()); // so the host feeds the picture again, even if the screen is still
        }
        assert!(s.encode(&pic(), 0).unwrap()[0].key);
        assert!(!s.owes_output());

        let mute: fn(&mut FakeEncoder) = |f| f.mute = u32::MAX;
        let mut s = stream(vec![Some(mute), Some(mute)]).0.unwrap();
        let n = (0..100).take_while(|_| s.encode(&pic(), 0).is_ok()).count();
        assert!(n < 2 * MAX_EMPTY as usize, "gave up after {n}");
    }

    #[test]
    fn frames_skipped_in_a_row_are_not_a_failure_but_going_silent_is() {
        // Three skips, as rate control makes them, or a few more, then well again; with a key frame asked for meanwhile.
        let few: fn(&mut FakeEncoder) = |f| f.mute_after = Some((1, MAX_EMPTY));
        let most: fn(&mut FakeEncoder) = |f| f.mute_after = Some((1, MAX_SKIPPED - 1));
        for (skips, skipped) in [(few, MAX_EMPTY), (most, MAX_SKIPPED - 1)] {
            let (s, opened) = stream(vec![Some(skips)]);
            let mut s = s.unwrap();
            s.encode(&pic(), 0).unwrap();
            s.request_keyframe();
            for _ in 0..skipped {
                assert!(s.encode(&pic(), 0).unwrap().is_empty());
            }
            assert!(s.encode(&pic(), 0).unwrap()[0].key);
            assert_eq!((opened.lock().unwrap().len(), s.replaced()), (1, false));
        }
        // For good: replaced, by one that gives the picture at once.
        let mut s = stream(vec![Some(|f| f.mute_after = Some((1, u32::MAX))), Some(|_| {})]).0.unwrap();
        s.encode(&pic(), 0).unwrap();
        let n = (1..100).find(|_| !s.encode(&pic(), 0).unwrap().is_empty());
        assert_eq!((n, s.replaced()), (Some(MAX_SKIPPED), true));
    }

    #[test]
    fn key_frame_on_request_is_owed_until_it_comes() {
        let mut s = stream(vec![Some(|_| {})]).0.unwrap();
        s.encode(&pic(), 0).unwrap();
        assert!(!s.encode(&pic(), 33).unwrap()[0].key);
        s.request_keyframe();
        assert!(s.owes_output());
        assert!(s.encode(&pic(), 66).unwrap()[0].key);
        assert!(!s.owes_output());
    }

    #[test]
    fn a_wrong_sized_frame_is_not_blamed_on_the_encoder() {
        let (s, opened) = stream(vec![Some(|_| {}), Some(|_| {})]);
        assert!(matches!(s.unwrap().encode(&[0; 10], 0), Err(Error::Frame(_))));
        assert_eq!(opened.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_refused_bitrate_leaves_the_old_one() {
        let mut s = stream(vec![Some(|f| f.fixed_bitrate = true)]).0.unwrap();
        let was = s.bitrate_kbps();
        assert!(s.set_bitrate(900).is_err());
        assert_eq!(s.bitrate_kbps(), was);
        assert!(s.set_bitrate(was).is_ok());
    }

    #[test]
    fn bitrate_follows_the_stock_curve_inside_the_encoders_range() {
        assert_eq!(bitrate_kbps(800, 0.5), 800); // 1024x768, speed
        assert_eq!(bitrate_kbps(2073, 1.5), 4583); // 1080p, best: past the knee
        assert_eq!(bitrate_kbps(400, 0.01), MIN_BITRATE_KBPS);
        assert_eq!(bitrate_kbps(12000, 40.0), MAX_BITRATE_KBPS);
    }
}
