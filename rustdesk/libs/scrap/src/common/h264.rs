// Mestra Remote: hardware H.264 through Windows Media Foundation (the mestra-h264 crate). This file is the seam between that
// crate and RustDesk's encoder API; when to offer H.264 and when to give up on it are decided, and tested, in the crate.
use crate::{
    codec::{base_bitrate, enable_hwcodec_option, Encoder, EncoderApi, EncoderCfg, EncodingUpdate, ENCODE_NEED_SWITCH},
    CodecFormat, EncodeInput, EncodeYuvFormat, Pixfmt,
};
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use hbb_common::{
    anyhow::{anyhow, bail},
    bytes::Bytes,
    log, ResultType,
};
pub use mestra_h264::{child, still};
use mestra_h264::{
    gate::Gate,
    history::{self, History},
    probe::Report,
    stream::{bitrate_kbps, Opener, Stream},
    worker::{self, Worker},
    Backend, EncoderConfig, Error,
};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

static GATE: Mutex<Gate> = Mutex::new(Gate::new());
static HISTORY: Mutex<History> = Mutex::new(History::new());

/// In the host's SYSTEM-only state folder.
fn history_file(state_dir: &Path) -> PathBuf {
    state_dir.join("h264-history")
}

/// The host starts: recall earlier crashes, then probe, now or when their wait is over.
pub fn start(state_dir: &Path) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    #[cfg(windows)]
    log::info!("error boxes are {}", if child::dialogs_are_off() { "off" } else { "ON" });
    match HISTORY.lock().unwrap().load(history_file(state_dir), now) {
        Ok((_, wait)) if wait.is_zero() => {}
        Ok((crashes, wait)) => {
            log::warn!("{crashes} host crashes with an h264 encoder open; no h264 for {} s", wait.as_secs());
            GATE.lock().unwrap().hold(wait, Instant::now());
        }
        Err(e) => noted(Err(e)),
    }
    usable();
}

/// The host was told to end and is about to. Does not return if a driver would hang the usual way out.
pub fn stopping() {
    noted(HISTORY.lock().unwrap().stop());
    #[cfg(windows)]
    if worker::stuck() {
        child::end(u32::MAX);
    }
}

/// For the service: its host process ended by itself with this exit code.
pub fn host_ended(state_dir: &Path, exit_code: u32) {
    noted(mestra_h264::history::ended(&history_file(state_dir), exit_code));
}

#[derive(Debug, Clone)]
pub struct H264Config {
    pub width: usize,
    pub height: usize,
    pub quality: f32,
    pub keyframe_interval: Option<usize>,
}

impl H264Config {
    fn encoder(&self, report: &Report) -> EncoderConfig {
        EncoderConfig {
            width: self.width as _,
            height: self.height as _,
            // The stock host's constant too: the capture loop sets the real pace, and each frame carries its time.
            fps: 30,
            bitrate_kbps: self.kbps(self.quality),
            gop_frames: self.keyframe_interval.unwrap_or(0) as _,
            backend: Backend::HardwareOnly,
            d3d_manager: report.d3d,
            // Baseline, Annex B, NV12, constant bitrate.
            ..Default::default()
        }
    }

    fn size(&self) -> (u32, u32) {
        (self.width as _, self.height as _)
    }

    fn kbps(&self, ratio: f32) -> u32 {
        bitrate_kbps(base_bitrate(self.width as _, self.height as _), ratio)
    }
}

/// May H.264 be offered now? Never waits: if a probe is due it runs in the background, and H.264 joins when it succeeds.
pub fn usable() -> bool {
    if !cfg!(windows) && !cfg!(test) || !enable_hwcodec_option() {
        return false;
    }
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut gate = GATE.lock().unwrap();
    if gate.ready().is_some() {
        return true;
    }
    if worker::stuck() {
        return false;
    }
    #[cfg(windows)]
    if gate.claim_probe(Instant::now()) {
        std::thread::spawn(|| {
            let report = noted_probe(|| child::probe(&[]));
            log::info!("h264 probe: {}", report.to_line());
            GATE.lock().unwrap().probed(report, Instant::now());
            // Sessions already open move to H.264 if their viewers can take it.
            Encoder::update(EncodingUpdate::Check);
        });
    }
    false
}

/// Notes the probe in the history before it runs: the driver may take Windows down with it, and the host probes at every start.
/// Without the note there is no probe. A probe that fails or is killed is no crash, so the note goes again.
#[cfg(any(windows, test))]
fn noted_probe(probe: impl FnOnce() -> Report) -> Report {
    match Open::new(history::Open::Probe) {
        Ok(_open) => probe(),
        Err(e) => Report { text: e.to_string(), ..Default::default() },
    }
}

/// What to encode this display with, or `None` when H.264 cannot be used for it.
pub fn config_for(width: usize, height: usize, quality: f32, keyframe_interval: Option<usize>) -> Option<H264Config> {
    let gate = GATE.lock().unwrap();
    let config = H264Config { width, height, quality, keyframe_interval };
    // An odd or tiny display: not the encoder's fault, so the gate stays open for the others.
    config.encoder(gate.ready()?).validate().ok()?;
    gate.takes(config.size(), Instant::now()).then_some(config)
}

/// What a display encodes with, as chosen. Unlike [`Encoder::set_fallback`] alone, this leaves the others with H.264 if it is only
/// this display's size that H.264 cannot do.
pub fn settle(cfg: &EncoderCfg, width: usize, height: usize) -> CodecFormat {
    let only_this = matches!(cfg, EncoderCfg::VPX(_))
        && Encoder::negotiated_codec() == CodecFormat::H264
        && GATE.lock().unwrap().ready().is_some()
        && config_for(width, height, 1.0, None).is_none();
    if only_this {
        return CodecFormat::VP9;
    }
    Encoder::set_fallback(cfg);
    Encoder::negotiated_codec()
}

/// The encoder failed: stop offering H.264 for a while and pick another codec for the sessions using it. The video service then
/// sees the codec change and restarts itself with the new one; the connections stay up.
fn failed() {
    GATE.lock().unwrap().failed(Instant::now());
    Encoder::update(EncodingUpdate::Check);
}

pub struct H264Encoder {
    stream: Stream,
    config: H264Config,
    dynamic_bitrate: bool,
}

/// Goes to the encoder's thread and is dropped there after the encoder, however long that takes (`worker.rs`).
struct Open(history::Open);

impl Open {
    fn new(what: history::Open) -> Result<Self, Error> {
        match HISTORY.lock().unwrap().opened(what) {
            Ok(()) => Ok(Self(what)),
            Err(e) => Err(Error::Unavailable(format!("a crash could not be remembered: {e}"))),
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        noted(HISTORY.lock().unwrap().closed(self.0));
    }
}

fn noted(written: std::io::Result<()>) {
    if let Err(e) = written {
        log::warn!("cannot write the h264 crash history: {e}");
    }
}

impl H264Encoder {
    fn open(config: H264Config, report: &Report, opener: Opener) -> Result<Self, Error> {
        let stream = Stream::new(config.encoder(report), opener)?;
        Ok(Self { stream, config, dynamic_bitrate: report.bitrate })
    }
}

impl EncoderApi for H264Encoder {
    fn new(cfg: EncoderCfg, _i444: bool) -> ResultType<Self> {
        let EncoderCfg::H264(config) = cfg else {
            bail!("encoder type mismatch");
        };
        let report = GATE.lock().unwrap().ready().cloned();
        let Some(report) = report else {
            // By another display, just now: that failure is counted, so only follow it.
            Encoder::update(EncodingUpdate::Check);
            bail!("h264 was withdrawn");
        };
        let size = config.size();
        match Self::open(config, &report, opener()) {
            Ok(encoder) => {
                GATE.lock().unwrap().opened(size);
                Ok(encoder)
            }
            Err(e) => {
                log::error!("h264 encoder did not open for {size:?}: {e}");
                if matches!(e, Error::Stuck(_)) {
                    failed();
                } else {
                    let withdrawn = GATE.lock().unwrap().refused(size, Instant::now());
                    if withdrawn {
                        Encoder::update(EncodingUpdate::Check);
                    }
                }
                Err(anyhow!(e))
            }
        }
    }

    /// A frame with nothing in it (`union` unset) means the encoder has the picture and will give it with the next one.
    fn encode_to_message(&mut self, input: EncodeInput, ms: i64) -> ResultType<VideoFrame> {
        let packets = self.stream.encode(input.yuv()?, ms).map_err(|e| {
            log::error!("h264 encoder failed for good: {e}");
            anyhow!(ENCODE_NEED_SWITCH)
        })?;
        if self.stream.replaced() {
            log::warn!("h264 encoder replaced");
            if GATE.lock().unwrap().replaced(Instant::now()) {
                log::error!("h264 encoder replaced too often");
                bail!(ENCODE_NEED_SWITCH);
            }
        }
        let mut vf = VideoFrame::new();
        if !packets.is_empty() {
            vf.set_h264s(EncodedVideoFrames {
                frames: packets
                    .into_iter()
                    .map(|p| EncodedVideoFrame {
                        data: Bytes::from(p.data),
                        key: p.key,
                        pts: p.pts_us / 1000,
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            });
        }
        Ok(vf)
    }

    fn yuvfmt(&self) -> EncodeYuvFormat {
        let (w, h) = (self.config.width, self.config.height);
        EncodeYuvFormat { pixfmt: Pixfmt::NV12, w, h, stride: vec![w, w], u: w * h, v: 0 }
    }

    #[cfg(feature = "vram")]
    fn input_texture(&self) -> bool {
        false
    }

    fn set_quality(&mut self, ratio: f32) -> ResultType<()> {
        self.stream.set_bitrate(self.config.kbps(ratio))?;
        self.config.quality = ratio;
        Ok(())
    }

    fn bitrate(&self) -> u32 {
        self.stream.bitrate_kbps()
    }

    fn support_changing_quality(&self) -> bool {
        self.dynamic_bitrate
    }

    /// While this is false the capture loop feeds the last picture again on a still screen.
    fn latency_free(&self) -> bool {
        !self.stream.owes_output()
    }

    fn is_hardware(&self) -> bool {
        true
    }

    fn disable(&self) {
        failed();
    }

    fn request_keyframe(&mut self) -> bool {
        self.stream.request_keyframe();
        true
    }
}

#[cfg(windows)]
fn opener() -> Opener {
    use mestra_h264::{mft::MfEncoder, Encoder as _};
    Box::new(|cfg| {
        let encoder = Worker::open(Open::new(history::Open::Session)?, move || {
            let encoder = MfEncoder::new(cfg)?;
            log::info!("h264 encoder: {:?}", encoder.info());
            Ok(encoder)
        })?;
        Ok(Box::new(encoder))
    })
}

#[cfg(all(not(windows), not(test)))]
fn opener() -> Opener {
    Box::new(|_| Err(Error::Unavailable("Windows only".into())))
}

#[cfg(test)]
use tests::opener;

#[cfg(test)]
mod tests;
