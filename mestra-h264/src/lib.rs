// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! `mestra-h264`: H.264 encoding for the Mestra Remote host through Windows Media Foundation.
//!
//! The [`Encoder`] trait is the seam; [`fake::FakeEncoder`] runs anywhere, `mft::MfEncoder`
//! (Windows only) drives a hardware or software MFT. See `docs/design.md`.

pub mod annexb;
pub mod child;
pub mod config;
pub mod convert;
pub mod fake;
pub mod flow;
pub mod gate;
pub mod history;
pub mod keyframe;
pub mod packetize;
pub mod probe;
pub mod sps;
pub mod still;
pub mod stream;
pub mod worker;

#[cfg(windows)]
mod mfplat;
#[cfg(windows)]
pub mod mft;

pub use config::{Backend, EncoderConfig, OutputFormat, PixelFormat, Profile, RateControl};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid config: {0}")]
    Config(String),
    #[error("bad frame: {0}")]
    Frame(String),
    #[error("bad bitstream: {0}")]
    Bitstream(String),
    #[error("encode failed: {0}")]
    Encode(String),
    #[error("no usable H.264 encoder: {0}")]
    Unavailable(String),
    /// A call into the driver did not return in time. Another encoder would fare no better.
    #[error("the encoder is stuck: {0}")]
    Stuck(String),
}

/// One input picture in the configured [`PixelFormat`], tightly packed
/// (`stride` 0) or with a row stride in bytes (BGRA only).
pub struct Frame<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub pts_us: i64,
}

/// One encoded access unit in the configured [`OutputFormat`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    pub pts_us: i64,
    pub key: bool,
}

pub trait Encoder {
    fn new(cfg: EncoderConfig) -> Result<Self, Error>
    where
        Self: Sized;
    /// Zero packets is normal (the MFT may hold a frame); more than one is possible after a stall.
    fn encode(&mut self, frame: &Frame) -> Result<Vec<Packet>, Error>;
    /// The next frame fed in becomes an IDR (subject to a short minimum gap).
    fn request_keyframe(&mut self);
    fn set_bitrate(&mut self, kbps: u32) -> Result<(), Error>;
    /// Frames fed in whose output has not come back yet.
    fn pending(&self) -> u32 {
        0
    }
    /// Drain what the encoder still holds.
    fn flush(&mut self) -> Result<Vec<Packet>, Error>;
}
