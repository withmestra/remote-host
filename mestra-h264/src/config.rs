// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Encoder configuration and its validation.

use crate::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// Y plane then interleaved UV (what the MFT wants).
    Nv12,
    /// Y, U, V planes (RustDesk's scrap hands this over).
    I420,
    /// Packed B,G,R,A bytes (desktop duplication).
    Bgra,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// Constrained baseline: `avc1.42E0xx`. No CABAC, no B-frames; decodes everywhere.
    Baseline,
    /// Main: `avc1.4D00xx`.
    Main,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateControl {
    /// Constant bitrate: steadiest latency on a WAN link.
    Cbr,
    /// Peak-constrained VBR: better quality on static desktops, peak = 1.5 x mean.
    PeakConstrainedVbr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputFormat {
    /// Start-code framed NAL units (what RustDesk's `EncodedVideoFrame` carries for H.264).
    AnnexB,
    /// 4-byte length-prefixed NAL units; needs the `avcC` description for WebCodecs.
    Avcc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Hardware MFT first, Microsoft's software MFT otherwise.
    Auto,
    HardwareOnly,
    SoftwareOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Keyframe every N frames (0 = only on request; not recommended).
    pub gop_frames: u32,
    pub profile: Profile,
    pub rate_control: RateControl,
    pub output: OutputFormat,
    pub input: PixelFormat,
    pub backend: Backend,
    /// Give a hardware MFT a D3D11 device manager. Input is system memory, so none is needed; some drivers may insist.
    pub d3d_manager: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_kbps: 4000,
            gop_frames: 150,
            profile: Profile::Baseline,
            rate_control: RateControl::Cbr,
            output: OutputFormat::AnnexB,
            input: PixelFormat::Nv12,
            backend: Backend::Auto,
            d3d_manager: false,
        }
    }
}

pub const MIN_BITRATE_KBPS: u32 = 50;
pub const MAX_BITRATE_KBPS: u32 = 100_000;

impl EncoderConfig {
    pub fn validate(&self) -> Result<(), Error> {
        let bad = |m: &str| Err(Error::Config(m.to_string()));
        if self.width < 16 || self.height < 16 || self.width > 8192 || self.height > 8192 {
            return bad("width and height must be 16..=8192");
        }
        if self.width % 2 != 0 || self.height % 2 != 0 {
            return bad("width and height must be even (4:2:0)");
        }
        if !(1..=240).contains(&self.fps) {
            return bad("fps must be 1..=240");
        }
        if !(MIN_BITRATE_KBPS..=MAX_BITRATE_KBPS).contains(&self.bitrate_kbps) {
            return bad("bitrate_kbps must be 50..=100000");
        }
        if self.gop_frames == 1 && self.fps > 60 {
            return bad("all-intra above 60 fps is not supported");
        }
        Ok(())
    }

    /// H.264 level_idc (x10) needed for this size, frame rate and bitrate (Table A-1, Baseline and Main).
    pub fn level_idc(&self) -> u8 {
        let mbs = (self.width.div_ceil(16) * self.height.div_ceil(16)) as u64;
        let mbps = mbs * self.fps as u64;
        // (level_idc, max MB/s, max frame MBs, max kbps)
        const LEVELS: [(u8, u64, u64, u32); 10] = [
            (30, 40_500, 1_620, 10_000),
            (31, 108_000, 3_600, 14_000),
            (32, 216_000, 5_120, 20_000),
            (40, 245_760, 8_192, 20_000),
            (42, 522_240, 8_704, 50_000),
            (50, 589_824, 22_080, 135_000),
            (51, 983_040, 36_864, 240_000),
            (52, 2_073_600, 36_864, 240_000),
            (60, 4_177_920, 139_264, 240_000),
            (62, 16_711_680, 139_264, 800_000),
        ];
        for (l, mbps_max, mbs_max, kbps_max) in LEVELS {
            if mbps <= mbps_max && mbs <= mbs_max && self.bitrate_kbps <= kbps_max {
                return l;
            }
        }
        62
    }

    /// The *expected* WebCodecs codec string, e.g. `avc1.42E01F`. The encoder's real SPS may differ
    /// in constraint flags; prefer `ParamSets::codec_string()` from the first keyframe.
    pub fn codec_string(&self) -> String {
        let (p, c) = match self.profile {
            Profile::Baseline => (0x42, 0xE0),
            Profile::Main => (0x4D, 0x00),
        };
        format!("avc1.{:02X}{:02X}{:02X}", p, c, self.level_idc())
    }

    pub fn frame_len(&self) -> usize {
        let px = self.width as usize * self.height as usize;
        match self.input {
            PixelFormat::Nv12 | PixelFormat::I420 => px * 3 / 2,
            PixelFormat::Bgra => px * 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_valid() {
        EncoderConfig::default().validate().unwrap();
    }

    #[test]
    fn rejects_odd_and_tiny_and_rates() {
        let mut c = EncoderConfig { width: 1281, ..Default::default() };
        assert!(c.validate().is_err());
        c.width = 8;
        assert!(c.validate().is_err());
        c = EncoderConfig { fps: 0, ..Default::default() };
        assert!(c.validate().is_err());
        c = EncoderConfig { bitrate_kbps: 10, ..Default::default() };
        assert!(c.validate().is_err());
        c = EncoderConfig { gop_frames: 1, fps: 120, ..Default::default() };
        assert!(c.validate().is_err());
    }

    #[test]
    fn levels_and_codec_string() {
        let c = EncoderConfig::default(); // 720p30 -> level 3.1
        assert_eq!(c.level_idc(), 31);
        assert_eq!(c.codec_string(), "avc1.42E01F");
        let hd = EncoderConfig { width: 1920, height: 1080, ..Default::default() };
        assert_eq!(hd.level_idc(), 40);
        let m = EncoderConfig { profile: Profile::Main, width: 1920, height: 1080, ..Default::default() };
        assert_eq!(m.codec_string(), "avc1.4D0028");
        let k = EncoderConfig { width: 3840, height: 2160, ..Default::default() };
        assert_eq!(k.level_idc(), 51);
        // A viewer's "best" quality can ask for more than the size alone allows.
        let best = EncoderConfig { width: 1024, height: 768, bitrate_kbps: 33_000, ..Default::default() };
        assert_eq!(best.level_idc(), 42);
    }

    #[test]
    fn frame_len() {
        let c = EncoderConfig { width: 16, height: 16, ..Default::default() };
        assert_eq!(c.frame_len(), 384);
        let b = EncoderConfig { input: PixelFormat::Bgra, ..c };
        assert_eq!(b.frame_len(), 1024);
    }
}
