// SPDX-License-Identifier: AGPL-3.0-only
//! Video out. One encoder per session, behind a trait so the host is tried without GStreamer. [`mestra_h264::Frame`] and
//! [`mestra_h264::Packet`] are the pictures in and the access units out, shared with the Windows host; the codec here is VP9
//! (profile 0, 8-bit 4:2:0, which is what the viewer's `vp09.00.*.08` decoders take), each packet one whole VP9 frame.

pub use mestra_h264::{Frame, Packet};

#[derive(Debug)]
pub struct EncodeError(pub String);
impl std::fmt::Display for EncodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for EncodeError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Kilobits a second the stream aims at.
    pub kbps: u32,
}

/// What a bitrate for a picture size and a quality asked for by the viewer comes to: 0.05 bits a pixel for Low, 0.10 Balanced, 0.25
/// Best, at the frame rate, which suits screen content; a custom quality (the viewer's slider, 1..=100 in its upper bits) scales
/// the Balanced figure.
pub fn kbps_for(width: u32, height: u32, fps: u32, quality: Quality) -> u32 {
    let per_pixel = match quality {
        Quality::Low => 0.05,
        Quality::Balanced => 0.10,
        Quality::Best => 0.25,
        Quality::Custom(pct) => 0.10 * f64::from(pct.clamp(10, 100)) / 50.0,
    };
    ((f64::from(width) * f64::from(height) * f64::from(fps) * per_pixel) / 1000.0).round().max(200.0) as u32
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Quality {
    Low,
    Balanced,
    Best,
    Custom(u32),
}

pub trait Vp9Encoder: Send {
    /// Zero packets is normal at the start; the packets come in order. `key` forces this picture to be a key frame.
    fn encode(&mut self, frame: &Frame, key: bool) -> Result<Vec<Packet>, EncodeError>;
}

pub type Factory = dyn Fn(Settings) -> Result<Box<dyn Vp9Encoder>, EncodeError> + Send + Sync;

/// Stands in for an encoder where there is no GStreamer: the pictures are not VP9, only the right shape (a key frame first, then
/// every `key_every`th, and when asked). A viewer cannot show them; the host's protocol and pacing are the same.
pub struct Fake {
    n: u64,
    key_every: u64,
}

impl Fake {
    pub fn new(key_every: u64) -> Self {
        Self { n: 0, key_every: key_every.max(1) }
    }
}

impl Vp9Encoder for Fake {
    fn encode(&mut self, frame: &Frame, key: bool) -> Result<Vec<Packet>, EncodeError> {
        let key = key || self.n % self.key_every == 0;
        self.n += 1;
        // The first bytes of a VP9 frame: the frame marker 0b10, profile 0, show_existing 0, frame type (0 key) and show_frame 1.
        let mut data = vec![if key { 0x82 } else { 0x86 }, 0x49, 0x83, 0x42];
        data.extend_from_slice(&frame.pts_us.to_le_bytes());
        Ok(vec![Packet { data, pts_us: frame.pts_us, key }])
    }
}

#[cfg(feature = "gst")]
pub mod gst {
    //! VP9 through GStreamer's `vp9enc` (libvpx, in gst-plugins-good, which the image carries): realtime, no lag, one packet per picture.

    use super::*;
    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;
    use gstreamer_video as gst_video;
    use std::sync::Once;
    use std::time::Duration;

    static INIT: Once = Once::new();

    pub struct GstVp9 {
        pipeline: gst::Pipeline,
        src: gst_app::AppSrc,
        sink: gst_app::AppSink,
        enc: gst::Element,
        settings: Settings,
        width_stride: usize,
    }

    /// How long one picture may take to come back out before the encoder is called stuck.
    const OUT_WITHIN: Duration = Duration::from_millis(1500);

    impl GstVp9 {
        pub fn new(s: Settings) -> Result<Self, EncodeError> {
            INIT.call_once(|| {
                let _ = gst::init();
            });
            let e = |what: &str, err: &dyn std::fmt::Display| EncodeError(format!("{what}: {err}"));
            let make = |name: &str| gst::ElementFactory::make(name).build().map_err(|err| e(&format!("no GStreamer element {name}"), &err));
            let pipeline = gst::Pipeline::new();
            let src = gst_app::AppSrc::builder().is_live(true).format(gst::Format::Time).max_bytes(u64::from(s.width) * u64::from(s.height) * 4 * 4).build();
            let caps = gst_video::VideoInfo::builder(gst_video::VideoFormat::Bgrx, s.width, s.height)
                .fps(gst::Fraction::new(s.fps as i32, 1))
                .build()
                .map_err(|err| e("caps", &err))?
                .to_caps()
                .map_err(|err| e("caps", &err))?;
            src.set_caps(Some(&caps));
            let convert = make("videoconvert")?;
            let enc = make("vp9enc")?;
            // Realtime, no look-ahead, constant rate, threads and tiles for the cores a Pi has, a key frame about every ten seconds. Set from
            // text, which GStreamer parses to each property's own type, so a version that types one differently does not panic.
            let cpu_used = if s.width * s.height > 1_300_000 { 8 } else { 6 };
            let set = |k: &str, v: String| {
                // A property this GStreamer does not have is skipped (the Pi's build differs from Debian's), not a panic.
                if enc.find_property(k).is_some() {
                    enc.set_property_from_str(k, &v);
                } else {
                    eprintln!("mestra remote: vp9enc has no property {k}");
                }
            };
            set("deadline", "1".into());
            set("cpu-used", cpu_used.to_string());
            set("end-usage", "cbr".into());
            set("target-bitrate", (u64::from(s.kbps) * 1000).to_string());
            set("lag-in-frames", "0".into());
            set("keyframe-max-dist", (s.fps * 10).to_string());
            set("threads", "4".into());
            set("row-mt", "true".into());
            set("tile-columns", "2".into());
            set("static-threshold", "100".into()); // screen content: skip blocks that have not changed
            set("error-resilient", "default".into());
            let sink = gst_app::AppSink::builder().sync(false).max_buffers(4).drop(false).build();
            pipeline.add_many([src.upcast_ref(), &convert, &enc, sink.upcast_ref()]).map_err(|err| e("pipeline", &err))?;
            gst::Element::link_many([src.upcast_ref(), &convert, &enc, sink.upcast_ref()]).map_err(|err| e("link", &err))?;
            pipeline.set_state(gst::State::Playing).map_err(|err| e("start", &err))?;
            Ok(Self { pipeline, src, sink, enc, settings: s, width_stride: s.width as usize * 4 })
        }
    }

    impl Drop for GstVp9 {
        fn drop(&mut self) {
            let _ = self.pipeline.set_state(gst::State::Null);
        }
    }

    impl Vp9Encoder for GstVp9 {
        fn encode(&mut self, f: &Frame, key: bool) -> Result<Vec<Packet>, EncodeError> {
            let err = |what: &str, e: &dyn std::fmt::Display| EncodeError(format!("{what}: {e}"));
            if key {
                let ev = gst_video::UpstreamForceKeyUnitEvent::builder().all_headers(true).build();
                if let Some(pad) = self.enc.static_pad("src") {
                    pad.send_event(ev);
                }
            }
            // Rows are copied to the stride the caps say (tight), whatever the capture's stride was.
            let (w, h) = (self.settings.width as usize, self.settings.height as usize);
            let mut buf = gst::Buffer::with_size(w * h * 4).map_err(|e| err("buffer", &e))?;
            {
                let b = buf.get_mut().expect("a new buffer is not shared");
                b.set_pts(gst::ClockTime::from_useconds(f.pts_us.max(0) as u64));
                let mut m = b.map_writable().map_err(|e| err("map", &e))?;
                let out = m.as_mut_slice();
                for y in 0..h {
                    let from = y * f.stride;
                    out[y * self.width_stride..y * self.width_stride + w * 4].copy_from_slice(&f.data[from..from + w * 4]);
                }
            }
            self.src.push_buffer(buf).map_err(|e| err("push", &e))?;
            let mut out = Vec::new();
            // With no look-ahead one picture in is one out; wait for it, not for more.
            if let Some(sample) = self.sink.try_pull_sample(gst::ClockTime::from_nseconds(OUT_WITHIN.as_nanos() as u64)) {
                if let Some(b) = sample.buffer() {
                    let map = b.map_readable().map_err(|e| err("read", &e))?;
                    out.push(Packet { data: map.as_slice().to_vec(), pts_us: f.pts_us, key: !b.flags().contains(gst::BufferFlags::DELTA_UNIT) });
                }
            }
            while let Some(sample) = self.sink.try_pull_sample(gst::ClockTime::ZERO) {
                if let Some(b) = sample.buffer() {
                    let map = b.map_readable().map_err(|e| err("read", &e))?;
                    out.push(Packet { data: map.as_slice().to_vec(), pts_us: f.pts_us, key: !b.flags().contains(gst::BufferFlags::DELTA_UNIT) });
                }
            }
            Ok(out)
        }
    }

    pub fn factory() -> Box<Factory> {
        Box::new(|s| Ok(Box::new(GstVp9::new(s)?) as Box<dyn Vp9Encoder>))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrates_follow_size_rate_and_quality() {
        assert_eq!(kbps_for(1920, 1080, 30, Quality::Balanced), 6221);
        assert_eq!(kbps_for(1920, 1080, 30, Quality::Low), 3110);
        assert!(kbps_for(1920, 1080, 30, Quality::Best) > kbps_for(1920, 1080, 30, Quality::Balanced));
        assert_eq!(kbps_for(64, 48, 1, Quality::Low), 200, "never under the floor");
        assert_eq!(kbps_for(1280, 720, 30, Quality::Custom(50)), kbps_for(1280, 720, 30, Quality::Balanced));
    }

    #[test]
    fn the_fake_starts_with_a_key_frame_and_makes_one_when_asked() {
        let mut e = Fake::new(100);
        let f = Frame { data: &[0; 16], stride: 0, pts_us: 5 };
        assert!(e.encode(&f, false).unwrap()[0].key);
        assert!(!e.encode(&f, false).unwrap()[0].key);
        assert!(e.encode(&f, true).unwrap()[0].key);
    }
}
