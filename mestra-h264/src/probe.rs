// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Does a hardware encoder really work here? Opens one, encodes a dozen frames and tries everything a session will ask of it.
//! The host runs it as `mestra-remote.exe --check-h264`, a child process, because a bad GPU driver can crash the process that
//! loads it; [`Report`] is the one line that crosses the pipe, and what a person reads when running it by hand.

use std::time::Instant;

use crate::annexb::ParamSets;
use crate::config::{Backend, EncoderConfig};
use crate::stream::BoxEncoder;
use crate::{Error, Frame};

const FRAMES: usize = 12;
const BITRATE_AT: usize = 4;
const KEY_AT: usize = 6;
/// Slower than this at 1280x720 cannot keep up with 30 frames a second; VP9 does better.
const MAX_FRAME_MS: u32 = 33;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub ok: bool,
    /// The encoder was opened with a D3D11 device manager.
    pub d3d: bool,
    /// It takes a new bitrate while running.
    pub bitrate: bool,
    /// Opening it, and encoding the first frame.
    pub first_ms: u32,
    /// A typical one of the other frames (the median).
    pub frame_ms: u32,
    /// The encoder's name, the SPS as a viewer gets it and whether that promises no reordering (`sps.rs`), or what went wrong.
    pub text: String,
}

impl Report {
    pub fn to_line(&self) -> String {
        let text: String = self.text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        format!(
            "h264 ok={} d3d={} bitrate={} first_ms={} frame_ms={} text={}",
            self.ok as u8, self.d3d as u8, self.bitrate as u8, self.first_ms, self.frame_ms, text
        )
    }

    /// Finds the report in a process's output; anything else in there is ignored.
    pub fn parse(output: &str) -> Option<Self> {
        let line = output.lines().rev().find_map(|l| l.trim().strip_prefix("h264 ok="))?;
        let (head, text) = line.split_once(" text=")?;
        let mut words = head.split(' ');
        let ok = words.next()? == "1";
        let mut r = Report { ok, text: text.to_string(), ..Default::default() };
        for w in words {
            let (k, v) = w.split_once('=')?;
            let v: u32 = v.parse().ok()?;
            match k {
                "d3d" => r.d3d = v == 1,
                "bitrate" => r.bitrate = v == 1,
                "first_ms" => r.first_ms = v,
                "frame_ms" => r.frame_ms = v,
                _ => {}
            }
        }
        Some(r)
    }
}

/// `open` returns the encoder and its name. Without a D3D11 device manager first: the host feeds system memory.
pub fn run(backend: Backend, open: impl Fn(EncoderConfig) -> Result<(BoxEncoder, String), Error>) -> Report {
    let mut why = Vec::new();
    for d3d in [false, true] {
        let cfg = EncoderConfig { backend, gop_frames: 0, d3d_manager: d3d, ..Default::default() };
        match attempt(cfg, &open) {
            Ok(r) => return Report { d3d, ..r },
            Err(e) => why.push(format!("{} D3D: {e}", if d3d { "with" } else { "without" })),
        }
    }
    Report { text: why.join("; "), ..Default::default() }
}

fn attempt(cfg: EncoderConfig, open: &impl Fn(EncoderConfig) -> Result<(BoxEncoder, String), Error>) -> Result<Report, Error> {
    let bad = |m: &str| Err(Error::Encode(m.to_string()));
    let (w, h, len, fps, kbps) = (cfg.width as usize, cfg.height as usize, cfg.frame_len(), cfg.fps as i64, cfg.bitrate_kbps);
    let mut t = Instant::now();
    let (mut enc, text) = open(cfg)?;
    let mut r = Report { ok: true, text, ..Default::default() };
    let mut pic = vec![128u8; len];
    let (mut packets, mut asked_key, mut times) = (0, false, Vec::new());
    for i in 0..FRAMES {
        // A gradient that moves, so there is something to encode.
        for (y, row) in pic[..w * h].chunks_mut(w).enumerate() {
            for (x, p) in row.iter_mut().enumerate() {
                *p = (x + y + i * 8) as u8;
            }
        }
        if i == BITRATE_AT {
            r.bitrate = enc.set_bitrate(kbps / 2).is_ok();
        }
        if i == KEY_AT {
            enc.request_keyframe();
        }
        if i > 0 {
            t = Instant::now();
        }
        let out = enc.encode(&Frame { data: &pic, stride: 0, pts_us: i as i64 * 1_000_000 / fps })?;
        let ms = t.elapsed().as_millis() as u32;
        if i == 0 {
            r.first_ms = ms;
        } else {
            times.push(ms);
        }
        for p in out {
            if packets == 0 {
                let params = ParamSets::from_annexb(&p.data);
                if !(p.key && params.is_complete()) {
                    return bad("the stream does not start with a complete key frame");
                }
                let order = if crate::sps::promises_order(&params.sps) { "promised" } else { "not promised, viewers may hold frames back" };
                r.text.push_str(&format!(" order={order} sps="));
                params.sps.iter().for_each(|b| r.text.push_str(&format!("{b:02x}")));
            }
            packets += 1;
            asked_key |= p.key && i >= KEY_AT;
        }
    }
    // It may hold two back at the end; more missing and frames are being lost.
    if packets + 2 < FRAMES {
        return bad(&format!("{packets} frames came out of {FRAMES}"));
    }
    if !asked_key {
        return bad("no key frame when asked for one");
    }
    r.frame_ms = typical(times);
    if r.frame_ms > MAX_FRAME_MS {
        return bad(&format!("too slow: {} ms a frame", r.frame_ms));
    }
    Ok(r)
}

fn typical(mut times: Vec<u32>) -> u32 {
    times.sort_unstable();
    times[times.len() / 2]
}

/// The real thing: hardware, or Microsoft's software encoder for measuring.
#[cfg(windows)]
pub fn run_windows(backend: Backend) -> Report {
    use crate::{mft::MfEncoder, Encoder};
    run(backend, |cfg| {
        let e = MfEncoder::new(cfg)?;
        let i = e.info();
        let text = format!("{} ({}, {})", i.name, if i.hardware { "hardware" } else { "software" }, if i.is_async { "async" } else { "sync" });
        Ok((Box::new(e) as BoxEncoder, text))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeEncoder;
    use crate::Encoder;

    fn probe(tweak: fn(&mut FakeEncoder, bool)) -> Report {
        run(Backend::HardwareOnly, |c| {
            let d3d = c.d3d_manager;
            let mut f = FakeEncoder::new(c)?;
            tweak(&mut f, d3d);
            Ok((Box::new(f), "Fake".into()))
        })
    }

    #[test]
    fn a_working_encoder_passes_without_d3d() {
        let r = probe(|_, _| {});
        assert!(r.ok && r.bitrate && !r.d3d);
        assert_eq!(r.text, "Fake order=not promised, viewers may hold frames back sps=6742e01fda");
    }

    #[test]
    fn d3d_is_tried_when_the_plain_way_fails() {
        let r = probe(|f, d3d| f.fail_next = !d3d);
        assert!(r.ok && r.d3d);
    }

    #[test]
    fn encoders_a_session_could_not_use_fail() {
        for (tweak, why) in [
            ((|f, _| f.fail_next = true) as fn(&mut FakeEncoder, bool), "injected failure"),
            (|f, _| f.mute = u32::MAX, "0 frames came out"),
            (|f, _| f.mute = 5, "7 frames came out"),
            (|f, _| f.deaf = true, "no key frame"),
        ] {
            let r = probe(tweak);
            assert!(!r.ok && r.text.contains(why), "{r:?}");
        }
        let r = run(Backend::HardwareOnly, |_| Err(Error::Unavailable("no hardware H.264 MFT enumerated".into())));
        assert!(!r.ok && r.text.contains("no hardware"));
    }

    #[test]
    fn one_slow_frame_does_not_make_a_slow_encoder() {
        assert_eq!(typical(vec![5, 6, 400, 7, 6]), 6);
        assert!(typical(vec![40, 45, 5, 41, 39]) > MAX_FRAME_MS);
    }

    #[test]
    fn a_fixed_bitrate_is_reported_not_refused() {
        let r = probe(|f, _| f.fixed_bitrate = true);
        assert!(r.ok && !r.bitrate);
    }

    #[test]
    fn report_crosses_the_pipe() {
        let r = Report { ok: true, d3d: true, bitrate: true, first_ms: 120, frame_ms: 6, text: "Quick Sync = fast text=x".into() };
        assert_eq!(Report::parse(&format!("driver noise\r\n{}\r\n", r.to_line())), Some(r));
        let e = Report { text: "a\nb".into(), ..Default::default() };
        assert_eq!(Report::parse(&e.to_line()).unwrap().text, "a b");
        assert_eq!(Report::parse("crashed"), None);
        assert_eq!(Report::parse(""), None);
    }
}
