// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! A pure-Rust encoder that emits syntactically plausible Annex B (not decodable pictures).
//! For tests of everything around the encoder: keyframe scheduling, bitrate changes,
//! packetisation, the RustDesk glue. Packet size follows the bitrate so budget logic can be tested.

use crate::annexb::join_annexb;
use crate::config::EncoderConfig;
use crate::keyframe::KeyframeScheduler;
use crate::packetize::Packetizer;
use crate::{Encoder, Error, Frame, Packet};

pub struct FakeEncoder {
    cfg: EncoderConfig,
    sched: KeyframeScheduler,
    pk: Packetizer,
    n: u64,
    pub fail_next: bool,
    /// Its thread was lost in the driver (`worker.rs`).
    pub stuck: bool,
    /// Frames swallowed without output (`u32::MAX`: for good).
    pub mute: u32,
    /// After this many frames, swallow so many: rate control, or a driver that has gone silent.
    pub mute_after: Option<(u64, u32)>,
    /// A driver that takes no new bitrate while running.
    pub fixed_bitrate: bool,
    /// A driver that ignores the key-frame request.
    pub deaf: bool,
}

impl FakeEncoder {
    pub fn bitrate_kbps(&self) -> u32 {
        self.cfg.bitrate_kbps
    }
}

impl Encoder for FakeEncoder {
    fn new(cfg: EncoderConfig) -> Result<Self, Error> {
        cfg.validate()?;
        Ok(Self {
            sched: KeyframeScheduler::new(cfg.gop_frames, 0),
            pk: Packetizer::new(cfg.output),
            cfg,
            n: 0,
            fail_next: false,
            stuck: false,
            mute: 0,
            mute_after: None,
            fixed_bitrate: false,
            deaf: false,
        })
    }

    fn encode(&mut self, frame: &Frame) -> Result<Vec<Packet>, Error> {
        if self.stuck {
            return Err(Error::Stuck("encoding did not return".into()));
        }
        if std::mem::take(&mut self.fail_next) {
            return Err(Error::Encode("injected failure".into()));
        }
        if frame.data.len() < self.cfg.frame_len() {
            return Err(Error::Frame("short frame".into()));
        }
        if let Some((_, skips)) = self.mute_after.filter(|(n, _)| *n == self.n) {
            self.mute_after = None;
            self.mute = skips;
        }
        if self.mute > 0 {
            self.mute = self.mute.saturating_sub((self.mute != u32::MAX) as u32);
            return Ok(Vec::new());
        }
        let key = self.sched.next_is_key();
        let per_frame = (self.cfg.bitrate_kbps as usize * 125 / self.cfg.fps as usize).max(8);
        let size = if key { per_frame * 4 } else { per_frame };
        let body = vec![0xAB; size.min(1 << 20)];
        let mut idr = vec![if key { 0x65 } else { 0x41 }];
        idr.extend_from_slice(&body);
        let au = if key {
            // The fake only emits parameter sets on the first keyframe, like many MFTs, so
            // the packetiser's repetition is what makes later keyframes self-contained.
            if self.n == 0 {
                join_annexb([
                    &[0x67u8, 0x42, 0xE0, self.cfg.level_idc(), 0xDA][..],
                    &[0x68u8, 0xCE, 0x38][..],
                    &idr[..],
                ])
            } else {
                join_annexb([&idr[..]])
            }
        } else {
            join_annexb([&idr[..]])
        };
        let pts = frame.pts_us;
        self.n += 1;
        Ok(vec![self.pk.packetize(&au, pts)])
    }

    fn request_keyframe(&mut self) {
        if !self.deaf {
            self.sched.request();
        }
    }

    fn set_bitrate(&mut self, kbps: u32) -> Result<(), Error> {
        if self.fixed_bitrate {
            return Err(Error::Encode("bitrate refused".into()));
        }
        let mut c = self.cfg.clone();
        c.bitrate_kbps = kbps;
        c.validate()?;
        self.cfg = c;
        Ok(())
    }

    fn flush(&mut self) -> Result<Vec<Packet>, Error> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OutputFormat;

    fn frames(e: &mut FakeEncoder, n: usize, base_pts: i64) -> Vec<Packet> {
        let buf = vec![0u8; e.cfg.frame_len()];
        let mut out = Vec::new();
        for i in 0..n {
            let f = Frame { data: &buf, stride: 0, pts_us: base_pts + i as i64 * 33_333 };
            out.extend(e.encode(&f).unwrap());
        }
        out
    }

    #[test]
    fn gop_request_and_params() {
        let cfg = EncoderConfig { gop_frames: 5, ..Default::default() };
        let mut e = FakeEncoder::new(cfg).unwrap();
        let p = frames(&mut e, 6, 0);
        let keys: Vec<bool> = p.iter().map(|x| x.key).collect();
        assert_eq!(keys, [true, false, false, false, false, true]);
        // second keyframe carries SPS+PPS even though the "MFT" omitted them
        assert!(crate::annexb::ParamSets::from_annexb(&p[5].data).is_complete());
        e.request_keyframe();
        assert!(frames(&mut e, 1, 0)[0].key);
    }

    #[test]
    fn bitrate_changes_packet_size_and_is_validated() {
        let mut e = FakeEncoder::new(EncoderConfig::default()).unwrap();
        let a = frames(&mut e, 2, 0)[1].data.len();
        e.set_bitrate(8000).unwrap();
        let b = frames(&mut e, 1, 0)[0].data.len();
        assert!(b > a);
        assert!(e.set_bitrate(1).is_err());
        assert_eq!(e.bitrate_kbps(), 8000);
    }

    #[test]
    fn avcc_and_errors() {
        let cfg = EncoderConfig { output: OutputFormat::Avcc, ..Default::default() };
        let mut e = FakeEncoder::new(cfg).unwrap();
        let p = frames(&mut e, 1, 7);
        assert_eq!(p[0].pts_us, 7);
        assert!(crate::annexb::avcc_to_annexb(&p[0].data).is_ok());
        e.fail_next = true;
        let buf = vec![0u8; e.cfg.frame_len()];
        assert!(e.encode(&Frame { data: &buf, stride: 0, pts_us: 0 }).is_err());
        assert!(e.encode(&Frame { data: &buf[..10], stride: 0, pts_us: 0 }).is_err());
        assert!(FakeEncoder::new(EncoderConfig { fps: 0, ..Default::default() }).is_err());
    }
}
