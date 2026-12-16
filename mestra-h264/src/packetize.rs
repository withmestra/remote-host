// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Output packetisation shared by the real and fake encoders: normalise whatever the MFT
//! emitted to Annex B, complete the SPS (`sps.rs`), repeat SPS/PPS at keyframes, then convert to the configured format.

use crate::annexb::{self, ParamSets};
use crate::config::OutputFormat;
use crate::{sps, Packet};

pub struct Packetizer {
    format: OutputFormat,
    params: ParamSets,
}

impl Packetizer {
    pub fn new(format: OutputFormat) -> Self {
        Self { format, params: ParamSets::default() }
    }

    /// Seed with parameter sets the MFT reports out of band (its output type's sequence header).
    pub fn seed(&mut self, annexb_sps_pps: &[u8]) {
        let p = ParamSets::from_annexb(&complete_sps(annexb_sps_pps));
        if p.is_complete() {
            self.params = p;
        }
    }

    /// Parameter sets seen so far (for the `avcC` description).
    pub fn params(&self) -> &ParamSets {
        &self.params
    }

    /// `raw` is Annex B; AUDs are stripped in both output formats. `pts_us` is microseconds.
    pub fn packetize(&mut self, raw: &[u8], pts_us: i64) -> Packet {
        let clean = annexb::strip_aud(raw);
        let ab = annexb::repeat_params(&complete_sps(&clean), &mut self.params);
        let key = annexb::is_keyframe(&ab);
        let data = match self.format {
            OutputFormat::AnnexB => ab,
            OutputFormat::Avcc => annexb::annexb_to_avcc(&ab),
        };
        Packet { data, pts_us, key }
    }
}

fn complete_sps(annexb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(annexb.len() + 16);
    for nal in annexb::split_annexb(annexb) {
        let new = (annexb::nal_type(nal) == annexb::NAL_SPS).then(|| sps::complete(nal)).flatten();
        out.extend_from_slice(&annexb::START_CODE);
        out.extend_from_slice(new.as_deref().unwrap_or(nal));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annexb::join_annexb;

    #[test]
    fn avcc_output_and_repetition() {
        let sps = [0x67u8, 0x42, 0xE0, 0x1F];
        let pps = [0x68u8, 0xCE];
        let idr = [0x65u8, 1, 2];
        let mut p = Packetizer::new(OutputFormat::Avcc);
        let k1 = p.packetize(&join_annexb([&sps[..], &pps[..], &idr[..]]), 0);
        assert!(k1.key);
        let k2 = p.packetize(&join_annexb([&idr[..]]), 33_000);
        assert!(k2.key);
        assert_eq!(k1.data, k2.data); // params prepended
        assert_eq!(&k2.data[..4], &4u32.to_be_bytes());
        let d = p.packetize(&join_annexb([&[0x41u8, 9][..]]), 66_000);
        assert!(!d.key);
        assert_eq!(d.data, [0, 0, 0, 2, 0x41, 9]);
    }

    #[test]
    fn the_sps_promises_order_wherever_it_comes_from() {
        // 1280x720 Baseline without a VUI.
        let (sps, pps, idr) = ([0x67u8, 0x42, 0xC0, 0x1F, 0xF4, 0x02, 0x80, 0x2D, 0xC8], [0x68u8, 0xCE], [0x65u8, 1]);
        assert!(!sps::promises_order(&sps));
        let mut seeded = Packetizer::new(OutputFormat::AnnexB);
        seeded.seed(&join_annexb([&sps[..], &pps[..]]));
        let mut inband = Packetizer::new(OutputFormat::AnnexB);
        inband.packetize(&join_annexb([&sps[..], &pps[..], &idr[..]]), 0);
        for p in [&mut seeded, &mut inband] {
            assert!(sps::promises_order(&p.params().sps));
            let key = p.packetize(&join_annexb([&idr[..]]), 1);
            assert!(sps::promises_order(&ParamSets::from_annexb(&key.data).sps), "repeated");
        }
    }

    #[test]
    fn annexb_output_has_no_aud_and_params_lead() {
        let mut p = Packetizer::new(OutputFormat::AnnexB);
        let (sps, pps, idr) = ([0x67u8, 0x42, 0xE0, 0x1F], [0x68u8, 0xCE], [0x65u8, 1]);
        p.packetize(&join_annexb([&sps[..], &pps[..], &idr[..]]), 0);
        let k = p.packetize(&join_annexb([&[0x09u8, 0xF0][..], &idr[..]]), 1);
        assert_eq!(k.data, join_annexb([&sps[..], &pps[..], &idr[..]]));
    }
}
