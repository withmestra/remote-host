// SPDX-License-Identifier: AGPL-3.0-only
//! The VP9 the host makes is VP9: encoded here, decoded again with GStreamer's own libvpx decoder, and compared with what went in.
//! Needs the GStreamer plugins (`--features gst`); skipped with a message where `vp9enc` is not installed.
#![cfg(feature = "gst")]

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use mestra_remote_linux::encode::{gst::GstVp9, Frame, Packet, Settings, Vp9Encoder};
use std::time::Instant;

fn have_vp9() -> bool {
    gst::init().is_ok() && gst::ElementFactory::find("vp9enc").is_some() && gst::ElementFactory::find("vp9dec").is_some()
}

fn picture(w: usize, h: usize, n: usize) -> Vec<u8> {
    // Left half one colour, right half another, a bar that moves: bgrx.
    let mut d = vec![255u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let o = (y * w + x) * 4;
            let (b, g, r) = if x < w / 2 { (200, 40, 40) } else { (40, 200, 40) };
            let bar = x >= (n * 8) % w && x < (n * 8) % w + 16;
            let c = if bar { [255, 255, 255] } else { [b, g, r] };
            d[o..o + 3].copy_from_slice(&c);
        }
    }
    d
}

fn decode(packets: &[Packet], w: u32, h: u32) -> Vec<Vec<u8>> {
    let p = gst::parse::launch(&format!(
        "appsrc name=in format=time caps=video/x-vp9 ! vp9dec ! videoconvert ! video/x-raw,format=BGRx,width={w},height={h} ! appsink name=out sync=false"
    ))
    .unwrap()
    .downcast::<gst::Pipeline>()
    .unwrap();
    let src = p.by_name("in").unwrap().downcast::<gst_app::AppSrc>().unwrap();
    let sink = p.by_name("out").unwrap().downcast::<gst_app::AppSink>().unwrap();
    p.set_state(gst::State::Playing).unwrap();
    for (i, pk) in packets.iter().enumerate() {
        let mut b = gst::Buffer::from_slice(pk.data.clone());
        {
            let m = b.get_mut().unwrap();
            m.set_pts(gst::ClockTime::from_mseconds(i as u64 * 33));
            if !pk.key {
                m.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
        }
        src.push_buffer(b).unwrap();
    }
    src.end_of_stream().unwrap();
    let mut out = Vec::new();
    while let Some(s) = sink.try_pull_sample(gst::ClockTime::from_seconds(5)) {
        out.push(s.buffer().unwrap().map_readable().unwrap().as_slice().to_vec());
    }
    p.set_state(gst::State::Null).unwrap();
    out
}

#[test]
fn what_the_encoder_makes_decodes_to_what_went_in() {
    if !have_vp9() {
        eprintln!("skipped: no vp9enc or vp9dec in this GStreamer");
        return;
    }
    let (w, h) = (640u32, 360u32);
    let mut e = GstVp9::new(Settings { width: w, height: h, fps: 30, kbps: 2000 }).unwrap();
    let mut packets = Vec::new();
    for n in 0..30usize {
        let d = picture(w as usize, h as usize, n);
        packets.extend(e.encode(&Frame { data: &d, stride: w as usize * 4, pts_us: n as i64 * 33_333 }, false).unwrap());
    }
    assert_eq!(packets.len(), 30, "no look-ahead: one packet for each picture");
    assert!(packets[0].key, "the first picture is a key frame");
    assert!(packets[1..10].iter().all(|p| !p.key));
    // Profile 0, 8 bit: the first byte of every VP9 frame is the frame marker (10), profile bits (0, 0) and so on.
    assert_eq!(packets[0].data[0] >> 6, 0b10);
    let out = decode(&packets, w, h);
    assert_eq!(out.len(), 30);
    let px = |f: &Vec<u8>, x: usize, y: usize| [f[(y * w as usize + x) * 4], f[(y * w as usize + x) * 4 + 1], f[(y * w as usize + x) * 4 + 2]];
    let last = &out[29];
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) < 40);
    assert!(near(px(last, 20, 200), [200, 40, 40]), "left half: {:?}", px(last, 20, 200));
    assert!(near(px(last, 620, 340), [40, 200, 40]), "right half: {:?}", px(last, 620, 340));
}

#[test]
fn a_key_frame_comes_when_asked_and_is_the_picture_alone() {
    if !have_vp9() {
        return;
    }
    let (w, h) = (320u32, 180u32);
    let mut e = GstVp9::new(Settings { width: w, height: h, fps: 30, kbps: 1000 }).unwrap();
    let mut all = Vec::new();
    for n in 0..12usize {
        let d = picture(w as usize, h as usize, n);
        all.extend(e.encode(&Frame { data: &d, stride: w as usize * 4, pts_us: n as i64 * 33_333 }, n == 8).unwrap());
    }
    assert_eq!(all.iter().filter(|p| p.key).count(), 2, "the first and the asked-for one: {:?}", all.iter().map(|p| p.key).collect::<Vec<_>>());
    assert!(all[8].key);
    // A viewer that joins at the second key frame can decode from there.
    assert_eq!(decode(&all[8..], w, h).len(), 4);
}

/// Not a pass or fail: what 1080p costs on the machine this runs on, printed with `--nocapture`.
#[test]
fn how_long_one_1080p_picture_takes() {
    if !have_vp9() {
        return;
    }
    let (w, h) = (1920u32, 1080u32);
    let kbps = mestra_remote_linux::encode::kbps_for(w, h, 30, mestra_remote_linux::encode::Quality::Balanced);
    let mut e = GstVp9::new(Settings { width: w, height: h, fps: 30, kbps }).unwrap();
    // Busy content, like video on a signage screen: a third of the 16 by 16 blocks take a new colour each picture.
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut base = picture(w as usize, h as usize, 0);
    let frames: Vec<Vec<u8>> = (0..8)
        .map(|_| {
            for by in 0..(h as usize / 16) {
                for bx in 0..(w as usize / 16) {
                    let r = next();
                    if r % 3 != 0 {
                        continue;
                    }
                    let c = [(r >> 8) as u8, (r >> 16) as u8, (r >> 24) as u8];
                    for y in by * 16..by * 16 + 16 {
                        for x in bx * 16..bx * 16 + 16 {
                            let o = (y * w as usize + x) * 4;
                            base[o..o + 3].copy_from_slice(&c);
                        }
                    }
                }
            }
            base.clone()
        })
        .collect();
    let cpu = |_: ()| unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        u.ru_utime.tv_sec as f64 + u.ru_utime.tv_usec as f64 / 1e6 + u.ru_stime.tv_sec as f64 + u.ru_stime.tv_usec as f64 / 1e6
    };
    for n in 0..8 {
        e.encode(&Frame { data: &frames[n % 8], stride: w as usize * 4, pts_us: n as i64 * 33_333 }, false).unwrap();
    }
    let (t0, c0) = (Instant::now(), cpu(()));
    let n = 60;
    let mut bytes = 0;
    for i in 0..n {
        let p = e.encode(&Frame { data: &frames[i % 8], stride: w as usize * 4, pts_us: (8 + i) as i64 * 33_333 }, false).unwrap();
        bytes += p.iter().map(|p| p.data.len()).sum::<usize>();
    }
    let (wall, cpu_s) = (t0.elapsed().as_secs_f64(), cpu(()) - c0);
    eprintln!("1080p VP9 ({kbps} kbps): {:.1} pictures/s, {:.1} ms each, {:.2} cores of CPU, {} KB/picture", n as f64 / wall, wall * 1000.0 / n as f64, cpu_s / wall, bytes / n / 1024);
}
