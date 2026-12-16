// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Encodes synthetic moving frames to a raw Annex B .h264 file. Windows only.
//! Run on the Windows build box, never on a screen: see README.md.
//!
//!   cargo run --release --example encode_demo -- [--out demo.h264] [--frames 300]
//!       [--width 1280] [--height 720] [--fps 30] [--kbps 4000] [--backend auto|hw|sw] [--list]

#[cfg(not(windows))]
fn main() {
    eprintln!("encode_demo needs Windows (Media Foundation)");
}

#[cfg(windows)]
fn main() {
    use mestra_h264::{mft::MfEncoder, Backend, Encoder, EncoderConfig, Frame};
    use std::io::Write;
    use std::time::Instant;

    let mut args = std::env::args().skip(1);
    let (mut out, mut frames, mut cfg) = ("demo.h264".to_string(), 300u32, EncoderConfig::default());
    while let Some(a) = args.next() {
        let mut v = || args.next().expect("missing value");
        match a.as_str() {
            "--list" => {
                println!("hardware H.264 encoders: {:?}", MfEncoder::list_hardware());
                return;
            }
            "--out" => out = v(),
            "--frames" => frames = v().parse().unwrap(),
            "--width" => cfg.width = v().parse().unwrap(),
            "--height" => cfg.height = v().parse().unwrap(),
            "--fps" => cfg.fps = v().parse().unwrap(),
            "--kbps" => cfg.bitrate_kbps = v().parse().unwrap(),
            "--backend" => {
                cfg.backend = match v().as_str() {
                    "hw" => Backend::HardwareOnly,
                    "sw" => Backend::SoftwareOnly,
                    _ => Backend::Auto,
                }
            }
            other => panic!("unknown argument {other}"),
        }
    }
    let mut enc = MfEncoder::new(cfg.clone()).expect("open encoder");
    println!("encoder: {:?}", enc.info());
    println!("expected codec string (the SPS is authoritative): {}", cfg.codec_string());
    let (w, h) = (cfg.width as usize, cfg.height as usize);
    let mut buf = vec![128u8; w * h * 3 / 2];
    let mut file = std::fs::File::create(&out).unwrap();
    let (mut bytes, mut keys, mut packets) = (0usize, 0, 0);
    let mut worst = std::time::Duration::ZERO;
    let t0 = Instant::now();
    for i in 0..frames as usize {
        // a moving gradient plus a bar, so the encoder has motion to chew on
        for y in 0..h {
            for x in 0..w {
                buf[y * w + x] = ((x + y + i * 4) & 0xFF) as u8;
            }
        }
        let bx = (i * 8) % (w - 64);
        for y in 0..64 {
            buf[y * w + bx..y * w + bx + 64].fill(235);
        }
        if i == 90 {
            enc.request_keyframe();
        }
        let t = Instant::now();
        let pkts = enc
            .encode(&Frame { data: &buf, stride: 0, pts_us: i as i64 * 1_000_000 / cfg.fps as i64 })
            .expect("encode");
        worst = worst.max(t.elapsed());
        for p in pkts {
            keys += p.key as u32;
            packets += 1;
            bytes += p.data.len();
            file.write_all(&p.data).unwrap();
        }
    }
    for p in enc.flush().expect("flush") {
        keys += p.key as u32;
        packets += 1;
        bytes += p.data.len();
        file.write_all(&p.data).unwrap();
    }
    let el = t0.elapsed();
    println!(
        "{packets} packets ({keys} key), {bytes} bytes, {:.0} kbps, {:.1} fps encode, worst call {:?}",
        bytes as f64 * 8.0 / 1000.0 / (frames as f64 / cfg.fps as f64),
        frames as f64 / el.as_secs_f64(),
        worst
    );
    println!("wrote {out}; check with: ffprobe -show_frames {out}  (or play with ffplay)");
}
