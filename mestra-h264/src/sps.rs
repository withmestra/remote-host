// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Makes the SPS say what the encoder left out: which colours these are, and, where that is certain, that frames come out in the order they went in (`max_num_reorder_frames = 0`), where that is certain.
//! Without it a decoder may hold frames back in case an earlier one is still to come: Chrome was measured to hold about two.
//! Field names and order are those of ITU-T H.264, 7.3.2.1.1, E.1.1 and E.1.2.

use std::ops::Range;

/// `colour_primaries` BT.709, `transfer_characteristics` sRGB (a desktop), `matrix_coefficients` BT.601 (`convert.rs`, and libyuv in
/// the host). Without them a decoder guesses the matrix from the picture's size, and takes HD for BT.709.
const COLOURS: [u8; 3] = [1, 13, 6];

/// The SPS (one NAL, no start code) with what it left out. `None` means send it as it is: nothing is missing, or it is not
/// understood in full.
pub fn complete(nal: &[u8]) -> Option<Vec<u8>> {
    let ordered = no_reorder(nal);
    with_colours(ordered.as_deref().unwrap_or(nal)).or(ordered)
}

/// What the encoder does say about colours stays.
fn with_colours(nal: &[u8]) -> Option<Vec<u8>> {
    let mut bits = unpack(nal);
    let sps = parse(&bits)?;
    let mut colours = vec![true]; // colour_description_present_flag
    COLOURS.iter().for_each(|c| colours.extend((0..8).rev().map(|i| c >> i & 1 == 1)));
    // video_signal_type_present_flag, video_format unspecified, video_full_range_flag 0: 16-235
    let signal = [&[true, true, false, true, false][..], &colours].concat();
    bits.truncate(sps.end);
    match sps.signal {
        None => {
            bits.truncate(sps.vui);
            bits.extend([true, false, false]); // a VUI, no aspect ratio, no overscan
            bits.extend(signal);
            bits.extend([false; 6]); // no chroma location, timing, NAL HRD, VCL HRD, pic_struct or restriction
        }
        Some(Signal::Absent(at)) => {
            bits.splice(at..at + 1, signal);
        }
        Some(Signal::NoColours(at)) => {
            bits.splice(at..at + 1, colours);
        }
        Some(Signal::Colours) => return None,
    }
    Some(pack(nal[0], bits))
}

/// With the promise of order added. `None` if it already promises, or its profile and picture order type leave reordering possible.
fn no_reorder(nal: &[u8]) -> Option<Vec<u8>> {
    let mut bits = unpack(nal);
    let sps = parse(&bits)?;
    // Baseline has no B slices; with type 2, output order is decoding order by definition. What was asked of the encoder proves
    // nothing: drivers ignore settings.
    if sps.profile != 66 && sps.poc_type != 2 {
        return None;
    }
    match (sps.reorder, sps.restriction, sps.vui) {
        (Some((_, 0)), ..) => return None,
        (Some((at, _)), ..) => {
            bits.truncate(sps.end);
            bits.splice(at, [true]); // ue(0)
        }
        // `bitstream_restriction_flag` is the VUI's last field when it is 0, and the VUI is the SPS's.
        (None, Some(flag), _) => {
            bits.truncate(flag);
            push_restriction(&mut bits, sps.refs);
        }
        (None, None, flag) => {
            bits.truncate(flag);
            bits.push(true);
            // No aspect ratio, overscan, video signal, chroma location, timing, NAL HRD, VCL HRD or pic_struct.
            bits.extend([false; 8]);
            push_restriction(&mut bits, sps.refs);
        }
    }
    Some(pack(nal[0], bits))
}

/// Whether this SPS promises that nothing is reordered.
pub fn promises_order(nal: &[u8]) -> bool {
    matches!(parse(&unpack(nal)), Some(Sps { reorder: Some((_, 0)), .. }))
}

/// `bitstream_restriction_flag` and what follows it. All but the last two are the values a decoder assumes without them.
fn push_restriction(bits: &mut Vec<bool>, refs: u32) {
    bits.push(true);
    bits.push(true); // motion_vectors_over_pic_boundaries_flag
    push_ue(bits, 0); // max_bytes_per_pic_denom: no limit
    push_ue(bits, 0); // max_bits_per_mb_denom: no limit
    push_ue(bits, 15); // log2_max_mv_length_horizontal
    push_ue(bits, 15); // log2_max_mv_length_vertical
    push_ue(bits, 0); // max_num_reorder_frames
    push_ue(bits, refs); // max_dec_frame_buffering
}

fn push_ue(bits: &mut Vec<bool>, v: u32) {
    let v = v as u64 + 1;
    let len = 64 - v.leading_zeros();
    bits.extend((1..len).map(|_| false));
    bits.extend((0..len).rev().map(|i| v >> i & 1 == 1));
}

/// The bits after the NAL header, without emulation prevention bytes.
fn unpack(nal: &[u8]) -> Vec<bool> {
    let (mut bits, mut zeros) = (Vec::with_capacity(nal.len() * 8), 0);
    for &b in nal.iter().skip(1) {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        bits.extend((0..8).rev().map(|i| b >> i & 1 == 1));
    }
    bits
}

/// Adds the trailing bits and the emulation prevention bytes.
fn pack(header: u8, mut bits: Vec<bool>) -> Vec<u8> {
    bits.push(true);
    let (mut nal, mut zeros) = (vec![header], 0);
    for byte in bits.chunks(8) {
        let b = byte.iter().enumerate().fold(0u8, |b, (i, &bit)| b | (bit as u8) << (7 - i));
        if zeros >= 2 && b <= 3 {
            nal.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        nal.push(b);
    }
    nal
}

/// What the VUI says about the video signal, and where the flag is that says it does not.
enum Signal {
    Absent(usize),
    NoColours(usize),
    Colours,
}

struct Sps {
    profile: u32,
    poc_type: u32,
    /// `max_num_ref_frames`
    refs: u32,
    /// Where `vui_parameters_present_flag` is.
    vui: usize,
    signal: Option<Signal>,
    /// Where `bitstream_restriction_flag` is, if there is a VUI.
    restriction: Option<usize>,
    /// Where `max_num_reorder_frames` is, and its value.
    reorder: Option<(Range<usize>, u32)>,
    /// Where the trailing bits start.
    end: usize,
}

struct Reader<'a> {
    bits: &'a [bool],
    pos: usize,
}

impl Reader<'_> {
    fn flag(&mut self) -> Option<bool> {
        let bit = *self.bits.get(self.pos)?;
        self.pos += 1;
        Some(bit)
    }

    fn u(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |v, _| Some(v << 1 | self.flag()? as u32))
    }

    /// Also right for skipping a signed one.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.u(zeros)?)
    }

    fn se(&mut self) -> Option<i64> {
        let v = self.ue()? as i64;
        Some(if v % 2 == 1 { (v + 1) / 2 } else { -v / 2 })
    }

    fn scaling_list(&mut self, size: usize) -> Option<()> {
        let (mut last, mut next) = (8i64, 8i64);
        for _ in 0..size {
            if next != 0 {
                next = (last + self.se()?).rem_euclid(256);
            }
            if next != 0 {
                last = next;
            }
        }
        Some(())
    }

    fn hrd(&mut self) -> Option<()> {
        let count = self.ue()?;
        if count > 31 {
            return None;
        }
        self.u(8)?; // bit_rate_scale, cpb_size_scale
        for _ in 0..=count {
            self.ue()?;
            self.ue()?;
            self.flag()?;
        }
        self.u(20)?; // four 5-bit lengths
        Some(())
    }
}

fn parse(bits: &[bool]) -> Option<Sps> {
    let mut r = Reader { bits, pos: 0 };
    let profile = r.u(8)?;
    r.u(16)?; // constraint flags, level_idc
    r.ue()?; // seq_parameter_set_id
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        let chroma = r.ue()?;
        if chroma == 3 {
            r.flag()?;
        }
        r.ue()?; // bit depths
        r.ue()?;
        r.flag()?;
        if r.flag()? {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if r.flag()? {
                    r.scaling_list(if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    let poc_type = r.ue()?;
    match poc_type {
        0 => {
            r.ue()?;
        }
        1 => {
            r.flag()?;
            r.ue()?;
            r.ue()?;
            let n = r.ue()?;
            if n > 255 {
                return None;
            }
            for _ in 0..n {
                r.ue()?;
            }
        }
        2 => {}
        _ => return None,
    }
    let refs = r.ue()?;
    if refs > 16 {
        return None;
    }
    r.flag()?;
    r.ue()?; // width and height
    r.ue()?;
    if !r.flag()? {
        r.flag()?; // mb_adaptive_frame_field_flag, when not frame_mbs_only
    }
    r.flag()?;
    if r.flag()? {
        for _ in 0..4 {
            r.ue()?; // cropping
        }
    }
    let vui = r.pos;
    let (mut signal, mut restriction, mut reorder) = (None, None, None);
    if r.flag()? {
        if r.flag()? && r.u(8)? == 255 {
            r.u(32)?; // sar_width, sar_height
        }
        if r.flag()? {
            r.flag()?; // overscan_appropriate_flag
        }
        let at = r.pos;
        signal = Some(Signal::Absent(at));
        if r.flag()? {
            r.u(4)?; // video_format, video_full_range_flag
            signal = Some(Signal::NoColours(r.pos));
            if r.flag()? {
                r.u(24)?; // primaries, transfer, matrix
                signal = Some(Signal::Colours);
            }
        }
        if r.flag()? {
            r.ue()?; // chroma sample locations
            r.ue()?;
        }
        if r.flag()? {
            r.u(32)?; // timing
            r.u(32)?;
            r.flag()?;
        }
        let nal_hrd = r.flag()?;
        if nal_hrd {
            r.hrd()?;
        }
        let vcl_hrd = r.flag()?;
        if vcl_hrd {
            r.hrd()?;
        }
        if nal_hrd || vcl_hrd {
            r.flag()?; // low_delay_hrd_flag
        }
        r.flag()?; // pic_struct_present_flag
        restriction = Some(r.pos);
        if r.flag()? {
            r.flag()?;
            for _ in 0..4 {
                r.ue()?;
            }
            let at = r.pos;
            let v = r.ue()?;
            reorder = Some((at..r.pos, v));
            r.ue()?;
        }
    }
    let end = r.pos;
    // Anything else after the last field means one was misread.
    let tail = &bits[end..];
    if tail.first() != Some(&true) || tail[1..].contains(&true) {
        return None;
    }
    Some(Sps { profile, poc_type, refs, vui, signal, restriction, reorder, end })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bits as text, spaces ignored.
    fn b(s: &str) -> Vec<bool> {
        s.chars().filter(|c| *c != ' ').map(|c| c == '1').collect()
    }

    fn u(v: u64, n: u32) -> Vec<bool> {
        (0..n).rev().map(|i| v >> i & 1 == 1).collect()
    }

    fn ue(v: u32) -> Vec<bool> {
        let mut x = Vec::new();
        push_ue(&mut x, v);
        x
    }

    /// 1920x1080 (cropped from 1088) up to the VUI flag, one reference frame.
    fn head(profile: u64, poc: Vec<bool>) -> Vec<bool> {
        [u(profile, 8), u(0xC028, 16), ue(0), ue(4), poc, ue(1), b("0"), ue(119), ue(67), b("1 1 1"), ue(0), ue(0), ue(0), ue(4)].concat()
    }

    /// Picture order type 0, the one that allows reordering, with its one field.
    fn type_0() -> Vec<bool> {
        [ue(0), ue(2)].concat()
    }

    /// The restriction block for that head, `max_num_reorder_frames` as given.
    fn restriction(reorder: u32) -> Vec<bool> {
        [b("1 1"), ue(0), ue(0), ue(15), ue(15), ue(reorder), ue(1)].concat()
    }

    const PLAIN_VUI: &str = "1 0000 0 00 0"; // present, then each optional part absent

    fn nal(parts: &[Vec<bool>]) -> Vec<u8> {
        pack(0x67, parts.concat())
    }

    #[test]
    fn a_vui_is_added_where_there_is_none() {
        let h = || head(66, type_0());
        let out = no_reorder(&nal(&[h(), b("0")])).unwrap();
        assert_eq!(out, nal(&[h(), b(PLAIN_VUI), restriction(0)]));
        assert!(promises_order(&out) && !promises_order(&nal(&[h(), b("0")])));
        assert_eq!(no_reorder(&out), None, "twice must change nothing");
    }

    /// Every optional field there is, so a misread one shows.
    fn full_vui() -> Vec<bool> {
        let hrd = || [ue(1), u(0x12, 8), ue(999), ue(5), b("1"), ue(70_000), ue(6), b("0"), u(0xABCDE, 20)].concat();
        let aspect = [b("1 1"), u(255, 8), u(4, 16), u(3, 16)].concat();
        let signal = [b("1 0"), b("1 101 0 1"), u(0x060106, 24)].concat(); // with overscan before it
        let chroma = [b("1"), ue(2), ue(3)].concat();
        let timing = [b("1"), u(1, 32), u(60, 32), b("1")].concat();
        [aspect, signal, chroma, timing, b("1"), hrd(), b("1"), hrd(), b("0"), b("1")].concat()
    }

    #[test]
    fn an_existing_vui_keeps_every_field() {
        for vui in [b(PLAIN_VUI), full_vui()] {
            let h = || [head(66, type_0()), vui.clone()].concat();
            let want = nal(&[h(), restriction(0)]);
            assert_eq!(no_reorder(&nal(&[h(), b("0")])).as_ref(), Some(&want), "no restriction");
            assert_eq!(no_reorder(&nal(&[h(), restriction(2)])).as_ref(), Some(&want), "reorder 2");
            assert_eq!(no_reorder(&want), None, "already 0");
        }
    }

    #[test]
    fn one_hrd_alone_also_brings_its_low_delay_flag() {
        let h = || [head(66, type_0()), b("1 0000 0 0 1"), ue(0), u(0, 8), ue(9), ue(9), b("1"), u(0, 20), b("1 0")].concat();
        assert_eq!(no_reorder(&nal(&[h(), b("0")])), Some(nal(&[h(), restriction(0)])));
    }

    /// What Intel's Quick Sync MFT (driver 31.0.101.2145) wrote on the test PC, with timing, an HRD and emulation bytes.
    #[test]
    fn quick_sync_already_promises_and_is_left_alone() {
        let hex = "2742401f95a014016ec044000003000400000300f3a1000f420000f4246f7be0ed0e1950";
        let sps: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        assert!(promises_order(&sps), "not read");
        assert_eq!(no_reorder(&sps), None);
        // Had it allowed two, only that field would be changed, to the same bytes.
        let mut bits = unpack(&sps);
        let p = parse(&bits).unwrap();
        bits.truncate(p.end);
        bits.splice(p.reorder.unwrap().0, ue(2));
        assert_eq!(no_reorder(&pack(sps[0], bits)), Some(sps.clone()));
        // It says nothing of the colours; ffmpeg's trace_headers reads them back from this, and the rest as before.
        let out = complete(&sps).unwrap();
        assert!(promises_order(&out) && matches!(parse(&unpack(&out)).unwrap().signal, Some(Signal::Colours)));
        assert_eq!(parse(&unpack(&out)).unwrap().end, parse(&unpack(&sps)).unwrap().end + 29, "nothing else was added");
    }

    #[test]
    fn colours_are_added_where_the_encoder_says_nothing_of_them() {
        let colours = || [b("1 101 0 1"), u(0x010D06, 24)].concat();
        let h = || head(66, type_0());
        let full = [b("1 0 0"), colours(), b("0 0 00 0")].concat();
        let want = nal(&[h(), full, restriction(0)]);
        assert_eq!(complete(&nal(&[h(), b("0")])).as_ref(), Some(&want), "no VUI");
        assert_eq!(complete(&nal(&[h(), b(PLAIN_VUI), b("0")])).as_ref(), Some(&want), "no signal type");
        assert_eq!(complete(&nal(&[h(), b(PLAIN_VUI), restriction(0)])).as_ref(), Some(&want), "only colours missing");
        assert_eq!(complete(&want), None, "twice must change nothing");
        // A format without colours keeps its format and range; colours already there stay as they are.
        let partly = |c: Vec<bool>| nal(&[h(), b("1 0 0 1 010 1"), c, b("0 0 00 0"), restriction(0)]);
        assert_eq!(complete(&partly(b("0"))), Some(partly([b("1"), u(0x010D06, 24)].concat())));
        assert_eq!(complete(&partly([b("1"), u(0x060106, 24)].concat())), None);
        // Colours do not depend on the order of frames; that is still not promised here.
        let main = complete(&nal(&[head(77, type_0()), b("0")])).unwrap();
        assert_eq!(main, nal(&[head(77, type_0()), b("1 0 0"), colours(), b("0 0 00 0 0")]));
        assert!(!promises_order(&main));
    }

    #[test]
    fn only_streams_that_cannot_reorder_are_touched() {
        let none = |h: Vec<bool>| no_reorder(&nal(&[h, b("0")]));
        assert_eq!(none(head(77, type_0())), None, "Main with B frames possible");
        assert!(none(head(66, type_0())).is_some(), "Baseline");
        assert!(none(head(77, ue(2))).is_some(), "output order is decoding order");
        let type_1 = [ue(1), b("0"), ue(3), ue(4), ue(2), ue(5), ue(6)].concat();
        assert!(none(head(66, type_1)).is_some(), "the third picture order type");
    }

    #[test]
    fn high_profile_fields_are_read() {
        // 4:2:0, 8 bits, a scaling matrix: one list that ends early, one given in full, six absent.
        let format = [ue(1), ue(0), ue(0), b("0 1")].concat();
        let short = [b("1"), ue(16)].concat(); // delta -8: next becomes 0, the rest follow the last
        let long = [b("1"), vec![true; 16]].concat();
        let rest = [ue(4), ue(2), ue(1), b("0"), ue(119), ue(67), b("1 1 0")].concat();
        let h = [u(100, 8), u(0x0028, 16), ue(0), format, short, long, b("000000"), rest].concat();
        assert_eq!(no_reorder(&nal(&[h.clone(), b("0")])), Some(nal(&[h, b(PLAIN_VUI), restriction(0)])));
    }

    #[test]
    fn emulation_prevention_bytes_go_and_come_back() {
        // num_units_in_tick = 1 is three zero bytes and a one wherever it falls.
        let timing = [b("1 000 0 1"), u(1, 32), u(60, 32), b("1 00 0")].concat();
        let h = || [head(66, type_0()), timing.clone()].concat();
        let sps = nal(&[h(), b("0")]);
        let escaped = |n: &[u8]| n.windows(3).filter(|w| w == &[0, 0, 3]).count();
        assert!(escaped(&sps) > 0);
        let out = no_reorder(&sps).unwrap();
        assert_eq!(out, nal(&[h(), restriction(0)]));
        assert!(escaped(&out) > 0 && !out.windows(3).any(|w| w[..2] == [0, 0] && w[2] < 3));
    }

    #[test]
    fn what_is_not_understood_is_left_alone() {
        let sps = nal(&[head(66, type_0()), full_vui(), restriction(2)]);
        assert!(no_reorder(&sps).is_some());
        for n in 0..sps.len() {
            assert_eq!((no_reorder(&sps[..n]), complete(&sps[..n])), (None, None), "cut to {n} bytes");
        }
        assert_eq!(no_reorder(&[&sps[..], &[0x55]].concat()), None, "something after the end");
        assert!(no_reorder(&[&sps[..], &[0, 0]].concat()).is_some(), "padding is not something");
        assert_eq!(no_reorder(&[0x67; 40]), None);
        assert_eq!(no_reorder(&[0x67, 66, 0, 40, 0, 0, 0, 0, 0, 0, 0, 0, 0]), None);
    }
}
