// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Annex B / AVCC handling, SPS/PPS extraction and repetition.

use crate::Error;

pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

pub const NAL_SLICE: u8 = 1;
pub const NAL_IDR: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1F)
}

/// Split an Annex B stream (3- or 4-byte start codes) into NAL units without start codes.
pub fn split_annexb(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (start code pos, payload pos)
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let sc = if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
            starts.push((sc, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &(_, p)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map_or(data.len(), |n| n.0);
        if end > p {
            out.push(&data[p..end]);
        }
    }
    out
}

pub fn join_annexb<'a>(nals: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nals {
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(n);
    }
    out
}

/// Annex B to 4-byte length-prefixed (AVCC). Parameter sets stay in; AUD is dropped.
pub fn annexb_to_avcc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for n in split_annexb(data) {
        if nal_type(n) == NAL_AUD {
            continue;
        }
        out.extend_from_slice(&(n.len() as u32).to_be_bytes());
        out.extend_from_slice(n);
    }
    out
}

pub fn avcc_to_annexb(data: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(data.len() + 16);
    let mut i = 0;
    while i < data.len() {
        if i + 4 > data.len() {
            return Err(Error::Bitstream("truncated length prefix".into()));
        }
        let n = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
        i += 4;
        if n == 0 || i + n > data.len() {
            return Err(Error::Bitstream("bad NAL length".into()));
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&data[i..i + n]);
        i += n;
    }
    Ok(out)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParamSets {
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

impl ParamSets {
    pub fn is_complete(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    /// Pick the first SPS and PPS out of an Annex B access unit.
    pub fn from_annexb(data: &[u8]) -> Self {
        let mut p = Self::default();
        for n in split_annexb(data) {
            match nal_type(n) {
                NAL_SPS if p.sps.is_empty() => p.sps = n.to_vec(),
                NAL_PPS if p.pps.is_empty() => p.pps = n.to_vec(),
                _ => {}
            }
        }
        p
    }

    pub fn to_annexb(&self) -> Vec<u8> {
        join_annexb([self.sps.as_slice(), self.pps.as_slice()])
    }

    /// The `avcC` AVCDecoderConfigurationRecord for WebCodecs `description` (4-byte lengths).
    pub fn avcc_record(&self) -> Option<Vec<u8>> {
        if !self.is_complete() || self.sps.len() < 4 {
            return None;
        }
        let mut r = vec![1, self.sps[1], self.sps[2], self.sps[3], 0xFF, 0xE1];
        r.extend_from_slice(&(self.sps.len() as u16).to_be_bytes());
        r.extend_from_slice(&self.sps);
        r.push(1);
        r.extend_from_slice(&(self.pps.len() as u16).to_be_bytes());
        r.extend_from_slice(&self.pps);
        Some(r)
    }

    /// `avc1.PPCCLL` from the SPS bytes.
    pub fn codec_string(&self) -> Option<String> {
        (self.sps.len() >= 4).then(|| format!("avc1.{:02X}{:02X}{:02X}", self.sps[1], self.sps[2], self.sps[3]))
    }
}

/// True if the Annex B access unit holds an IDR slice.
pub fn is_keyframe(annexb: &[u8]) -> bool {
    split_annexb(annexb).iter().any(|n| nal_type(n) == NAL_IDR)
}

/// Drop access unit delimiters (they must come first, so keeping one would put parameter sets
/// in front of it; WebCodecs does not need them).
pub fn strip_aud(annexb: &[u8]) -> Vec<u8> {
    join_annexb(split_annexb(annexb).into_iter().filter(|n| nal_type(n) != NAL_AUD))
}

/// Make sure every keyframe starts with SPS+PPS (placed before the first slice, after nothing
/// else; an AUD must already be stripped); remember the latest sets. Returns Annex B.
pub fn repeat_params(annexb: &[u8], cache: &mut ParamSets) -> Vec<u8> {
    let found = ParamSets::from_annexb(annexb);
    if !found.sps.is_empty() {
        cache.sps = found.sps.clone();
    }
    if !found.pps.is_empty() {
        cache.pps = found.pps.clone();
    }
    if !is_keyframe(annexb) || found.is_complete() || !cache.is_complete() {
        return annexb.to_vec();
    }
    let mut out = Vec::with_capacity(annexb.len() + cache.sps.len() + cache.pps.len() + 8);
    if found.sps.is_empty() {
        join_into(&mut out, &cache.sps);
    }
    if found.pps.is_empty() {
        join_into(&mut out, &cache.pps);
    }
    out.extend_from_slice(annexb);
    out
}

fn join_into(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&START_CODE);
    out.extend_from_slice(nal);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: [u8; 6] = [0x67, 0x42, 0xE0, 0x1F, 0xDA, 0x05];
    const PPS: [u8; 3] = [0x68, 0xCE, 0x38];
    const IDR: [u8; 4] = [0x65, 0x88, 0x84, 0x00];
    const P: [u8; 3] = [0x41, 0x9A, 0x02];

    fn au(parts: &[&[u8]]) -> Vec<u8> {
        join_annexb(parts.iter().copied())
    }

    #[test]
    fn split_mixed_start_codes() {
        let mut d = vec![0, 0, 1];
        d.extend_from_slice(&SPS);
        d.extend_from_slice(&[0, 0, 0, 1]);
        d.extend_from_slice(&PPS);
        let n = split_annexb(&d);
        assert_eq!(n, vec![&SPS[..], &PPS[..]]);
        assert!(split_annexb(&[1, 2, 3]).is_empty());
    }

    #[test]
    fn avcc_roundtrip_and_aud_dropped() {
        let a = au(&[&[0x09, 0xF0], &SPS, &PPS, &IDR]);
        let v = annexb_to_avcc(&a);
        assert_eq!(&v[..4], &(SPS.len() as u32).to_be_bytes());
        assert_eq!(avcc_to_annexb(&v).unwrap(), au(&[&SPS, &PPS, &IDR]));
    }

    #[test]
    fn avcc_rejects_bad_lengths() {
        assert!(avcc_to_annexb(&[0, 0, 0, 9, 1]).is_err());
        assert!(avcc_to_annexb(&[0, 0]).is_err());
        assert!(avcc_to_annexb(&[0, 0, 0, 0]).is_err());
    }

    #[test]
    fn param_sets_record_and_codec() {
        let p = ParamSets::from_annexb(&au(&[&SPS, &PPS, &IDR]));
        assert!(p.is_complete());
        assert_eq!(p.codec_string().unwrap(), "avc1.42E01F");
        let r = p.avcc_record().unwrap();
        assert_eq!(&r[..6], &[1, 0x42, 0xE0, 0x1F, 0xFF, 0xE1]);
        assert_eq!(r.len(), 6 + 2 + SPS.len() + 1 + 2 + PPS.len());
    }

    #[test]
    fn repetition_only_on_keyframes() {
        let mut cache = ParamSets::default();
        let first = au(&[&SPS, &PPS, &IDR]);
        assert_eq!(repeat_params(&first, &mut cache), first);
        assert!(cache.is_complete());
        // later IDR without sets gets them prepended
        let bare = au(&[&IDR]);
        assert_eq!(repeat_params(&bare, &mut cache), first);
        // P frames untouched
        let p = au(&[&P]);
        assert_eq!(repeat_params(&p, &mut cache), p);
        // no cache yet: untouched
        let mut empty = ParamSets::default();
        assert_eq!(repeat_params(&bare, &mut empty), bare);
    }

    #[test]
    fn aud_stripped_then_params_before_slice() {
        let mut cache = ParamSets::from_annexb(&au(&[&SPS, &PPS]));
        let raw = au(&[&[0x09, 0xF0], &IDR]);
        let clean = strip_aud(&raw);
        assert_eq!(repeat_params(&clean, &mut cache), au(&[&SPS, &PPS, &IDR]));
    }

    #[test]
    fn only_missing_sets_are_added() {
        let mut cache = ParamSets::from_annexb(&au(&[&SPS, &PPS]));
        // stream carries the SPS but not the PPS
        assert_eq!(repeat_params(&au(&[&SPS, &IDR]), &mut cache), au(&[&PPS, &SPS, &IDR]));
    }

    #[test]
    fn keyframe_detection() {
        assert!(is_keyframe(&au(&[&IDR])));
        assert!(!is_keyframe(&au(&[&P])));
    }
}
