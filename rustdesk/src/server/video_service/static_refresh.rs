use super::{GenericService, VideoFrameController, VideoSource};
use base::message_proto::{video_frame, Message, VideoFrame};
use hbb_common::{bail, ResultType};
use scrap::{
    codec::{Encoder, EncoderCfg, BR_BALANCED, BR_BEST, BR_SPEED},
    h264::still::{self, Change, Changes, Plane},
    record::Recorder,
    CodecFormat, EncodeInput, EncodeYuvFormat, Pixfmt,
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const INITIAL_REPEAT_INTERVAL: Duration = Duration::from_millis(100);
const MAX_REPEAT_FPS: u32 = 30;
const MAX_REPEAT_FAILURES: usize = 3;
const MAX_REPEAT_NO_OUTPUTS: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HardwareBackend {
    Nvenc,
    Qsv,
    Amf,
    Vaapi,
    VideoToolbox,
    MediaCodec,
    MediaFoundation,
    Other,
}

fn max_repeat_frames(codec: CodecFormat, quality: f32, backend: HardwareBackend) -> usize {
    use HardwareBackend::*;
    // Measured entries sample quality 0.1, BR_SPEED, BR_BALANCED, and BR_BEST.
    // For measured entries, Original values come from AI-run tests. Active values
    // were adjusted by comparing 1080p screenshots captured every 10 repeat outputs.
    let (low, low_to_balanced, balanced_to_best, best) = match (codec, backend) {
        (CodecFormat::VP8, _) => (20, 20, 20, 30), // Original: (20, 20, 20, 30)
        (CodecFormat::VP9, _) => (40, 20, 20, 20), // Original: (40, 20, 20, 20)
        (CodecFormat::H264, Nvenc) => (80, 50, 60, 30), // Original: (270, 50, 60, 30)
        (CodecFormat::H264, Qsv) => (80, 70, 130, 110), // Original: (80, 70, 130, 110)
        (CodecFormat::H264, Amf) => (150, 150, 170, 110), // Original: (560, 150, 170, 110)
        (CodecFormat::H264, Vaapi) => (150, 100, 90, 60), // Original: (330, 100, 90, 60)
        (CodecFormat::H265, Nvenc) => (160, 90, 60, 30), // Original: (160, 90, 60, 30)
        (CodecFormat::H265, Qsv) => (150, 30, 30, 30), // Original: (150, 30, 30, 30)
        (CodecFormat::H265, Amf) => (200, 200, 200, 120), // Original: (580, 200, 200, 120)
        // The capture loop already repeats ten frames to drain VideoToolbox latency.
        (CodecFormat::H265, VideoToolbox) => (90, 90, 50, 90), // Original: (230, 90, 50, 90)
        (CodecFormat::H264, MediaCodec) => (50, 20, 20, 10),
        // An upper bound: `still` usually ends them sooner.
        (CodecFormat::H264, MediaFoundation) => return scrap::h264::still::MAX_REPEATS,
        (CodecFormat::H265, MediaCodec) => (90, 20, 20, 20),
        (CodecFormat::H264, _) => (90, 60, 60, 30),
        (CodecFormat::H265, _) => (90, 60, 60, 30),
        (CodecFormat::AV1 | CodecFormat::Unknown, _) => return 0,
    };
    if quality >= BR_BEST {
        best
    } else if quality >= BR_BALANCED {
        balanced_to_best
    } else if quality >= BR_SPEED {
        low_to_balanced
    } else {
        low
    }
}

/// How much of the screen this frame changes. A texture can't be looked into, so it counts as a large change.
pub(super) fn look(changes: &mut Changes, frame: &EncodeInput, f: &EncodeYuvFormat) -> Change {
    let EncodeInput::YUV(picture) = frame else {
        return Change::Large;
    };
    // A block's bytes across and rows down. Both colours of NV12 are in one plane, so a row of them is as wide as the brightness's.
    let plane = |offset, i: usize, wide, high| Plane { offset, stride: f.stride[i], wide, high };
    let (b, half) = (still::BLOCK, still::BLOCK / 2);
    let planes = match f.pixfmt {
        Pixfmt::NV12 => vec![plane(0, 0, b, b), plane(f.u, 1, b, half)],
        Pixfmt::I420 => vec![plane(0, 0, b, b), plane(f.u, 1, half, half), plane(f.v, 2, half, half)],
        Pixfmt::I444 => vec![plane(0, 0, b, b), plane(f.u, 1, b, b), plane(f.v, 2, b, b)],
        _ => return Change::Large,
    };
    changes.look(picture, &planes, f.w, f.h, Instant::now())
}

#[derive(Debug)]
pub(super) struct FrameEncodeResult {
    pub(super) send_conn_ids: HashSet<i32>,
    pub(super) vpx_no_output: bool,
    /// Of H.264 only.
    pub(super) bytes: usize,
}

pub(super) fn h264_bytes(vf: &VideoFrame) -> usize {
    match &vf.union {
        Some(video_frame::Union::H264s(v)) => v.frames.iter().map(|f| f.data.len()).sum(),
        _ => 0,
    }
}

pub(super) struct StaticRefresh<'a> {
    source: VideoSource,
    codec_format: CodecFormat,
    hardware_backend: HardwareBackend,
    sp: &'a GenericService,
    recorder: &'a Arc<Mutex<Option<Recorder>>>,
    display_idx: usize,
    width: usize,
    height: usize,
    last_encode: Instant,
    #[cfg(test)]
    elapsed_since_encode: Duration,
    repeat_output_counter: usize,
    repeat_output_limit: usize,
    repeat_no_outputs: usize,
    repeat_failures: usize,
    source_ready: bool,
    /// Only small changes since the sharpening last started from the beginning.
    small: bool,
    still: scrap::h264::still::Still,
    /// A small change whose own frame has not been sent yet.
    just_small: bool,
    #[cfg(all(windows, feature = "vram"))]
    has_texture: bool,
}

impl<'a> StaticRefresh<'a> {
    pub(super) fn new(
        source: VideoSource,
        codec_format: CodecFormat,
        encoder_config: &EncoderCfg,
        sp: &'a GenericService,
        recorder: &'a Arc<Mutex<Option<Recorder>>>,
        display_idx: usize,
        width: usize,
        height: usize,
    ) -> Self {
        let hardware_backend = match encoder_config {
            EncoderCfg::H264(_) => HardwareBackend::MediaFoundation,
            #[cfg(feature = "hwcodec")]
            EncoderCfg::HWRAM(config) => match config.name.as_str() {
                "h264_nvenc" | "hevc_nvenc" => HardwareBackend::Nvenc,
                "h264_qsv" | "hevc_qsv" => HardwareBackend::Qsv,
                "h264_amf" | "hevc_amf" => HardwareBackend::Amf,
                "h264_vaapi" => HardwareBackend::Vaapi,
                "hevc_videotoolbox" => HardwareBackend::VideoToolbox,
                "h264_mediacodec" | "hevc_mediacodec" => HardwareBackend::MediaCodec,
                _ => HardwareBackend::Other,
            },
            #[cfg(feature = "vram")]
            // The FFMPEG VRAM driver selects the encoder from the adapter vendor.
            EncoderCfg::VRAM(config) => match config.feature.vendor {
                scrap::vram::Driver::NV => HardwareBackend::Nvenc,
                scrap::vram::Driver::MFX => HardwareBackend::Qsv,
                scrap::vram::Driver::AMF => HardwareBackend::Amf,
                _ => HardwareBackend::Other,
            },
            _ => HardwareBackend::Other,
        };
        Self {
            source,
            codec_format,
            hardware_backend,
            sp,
            recorder,
            display_idx,
            width,
            height,
            last_encode: Instant::now(),
            #[cfg(test)]
            elapsed_since_encode: Duration::ZERO,
            repeat_output_counter: 0,
            repeat_output_limit: 0,
            repeat_no_outputs: 0,
            repeat_failures: 0,
            source_ready: false,
            small: false,
            still: Default::default(),
            just_small: false,
            #[cfg(all(windows, feature = "vram"))]
            has_texture: false,
        }
    }

    /// The picture must be sent and sharpened again although the screen has not changed.
    pub(super) fn restart(&mut self) {
        self.repeat_output_counter = 0;
        self.repeat_output_limit = 0;
        self.repeat_no_outputs = 0;
        self.small = false;
        self.just_small = false;
        self.still.again();
    }

    /// The sharpening goes on where it was, with a few more repeats if it was over: a clock must not start it again every second.
    fn small_change(&mut self) {
        self.small = true;
        self.just_small = true;
        self.leave_at_least(still::SMALL_REPEATS);
        self.repeat_no_outputs = 0;
        self.still.again();
    }

    fn leave_at_least(&mut self, repeats: usize) {
        self.repeat_output_counter = self.repeat_output_counter.min(self.repeat_output_limit.saturating_sub(repeats));
    }

    /// Whether the capture loop may feed the last picture again for what the encoder still owes. After a small change those repeats are of
    /// the same few.
    pub(super) fn may_resend(&self) -> bool {
        !self.small || self.repeat_output_limit == 0 || self.repeat_output_counter < self.repeat_output_limit
    }

    /// The capture loop did.
    pub(super) fn on_resent(&mut self, result: &FrameEncodeResult, kbps: u32) {
        self.on_encoded(!result.send_conn_ids.is_empty());
        self.still.sent(result.bytes, kbps);
        if self.small && !result.send_conn_ids.is_empty() {
            self.repeat_output_counter += 1;
        }
    }

    pub(super) fn on_frame(&mut self, _frame: &EncodeInput, change: Change) {
        match change {
            Change::Large => self.restart(),
            Change::Small => self.small_change(),
            Change::None => {}
        }
        self.source_ready = false;
        #[cfg(all(windows, feature = "vram"))]
        {
            self.has_texture =
                matches!(_frame, EncodeInput::Texture((texture, 0)) if !texture.is_null());
        }
    }

    pub(super) fn on_frame_encoded(&mut self, result: &FrameEncodeResult, kbps: u32) {
        self.still.sent(result.bytes, kbps);
        // Now that its own frame counts too: the few repeats must come after the encoder has made up for what it spent.
        if std::mem::take(&mut self.just_small) {
            self.leave_at_least((still::SMALL_REPEATS + self.still.owed(kbps)).min(still::MAX_REPEATS));
        }
        // VP8/VP9 rate control may drop a frame without an encoding error.
        // The latest input is still cached, so allow repeats even without output;
        // otherwise the final update may never be sent once capture becomes idle.
        self.on_encoded(
            !result.send_conn_ids.is_empty()
                || (matches!(self.codec_format, CodecFormat::VP8 | CodecFormat::VP9)
                    && result.vpx_no_output),
        );
    }

    pub(super) fn on_encoded(&mut self, success: bool) {
        self.last_encode = Instant::now();
        #[cfg(test)]
        {
            self.elapsed_since_encode = Duration::ZERO;
        }
        if success {
            self.source_ready = true;
            self.repeat_failures = 0;
        }
    }

    pub(super) fn try_encode(
        &mut self,
        yuv: &[u8],
        spf: Duration,
        quality: f32,
        now: Instant,
        ms: i64,
        encoder: &mut Encoder,
        frame_controller: &mut VideoFrameController,
    ) -> ResultType<()> {
        let spf = spf.max(Duration::from_secs(1) / MAX_REPEAT_FPS);
        self.repeat_output_limit = self.repeat_output_limit.max(max_repeat_frames(
            self.codec_format,
            quality,
            self.hardware_backend,
        ));
        if !self.source.is_monitor()
            || self.codec_format == CodecFormat::AV1
            || !self.source_ready
            || (self.repeat_failures >= MAX_REPEAT_FAILURES
                && !matches!(
                    self.codec_format,
                    CodecFormat::VP8 | CodecFormat::VP9 | CodecFormat::AV1
                ))
            || self.repeat_no_outputs >= MAX_REPEAT_NO_OUTPUTS
            || self.repeat_output_counter >= self.repeat_output_limit
            || {
                #[cfg(not(test))]
                let elapsed = self.last_encode.elapsed();
                #[cfg(test)]
                let elapsed = self.elapsed_since_encode;
                let interval = if self.hardware_backend == HardwareBackend::MediaFoundation {
                    scrap::h264::still::INTERVAL.max(spf)
                } else if matches!(self.codec_format, CodecFormat::VP8 | CodecFormat::VP9)
                    || (self.repeat_output_counter == 0 && self.repeat_no_outputs == 0)
                {
                    INITIAL_REPEAT_INTERVAL.max(spf)
                } else {
                    spf
                };
                elapsed < interval
            }
        {
            return Ok(());
        }
        let frame = if yuv.is_empty() {
            None
        } else {
            Some(EncodeInput::YUV(yuv))
        };
        #[cfg(all(windows, feature = "vram"))]
        let frame = frame.or_else(|| self.has_texture.then_some(EncodeInput::Repeat));
        if let Some(frame) = frame {
            self.sp.snapshot(|sps| {
                if sps.has_subscribes() {
                    bail!("SWITCH");
                }
                Ok(())
            })?;

            let result = encoder.encode_to_message(frame, ms);
            self.last_encode = if matches!(self.codec_format, CodecFormat::VP8 | CodecFormat::VP9) {
                Instant::now()
            } else {
                // Align with the capture loop so encoding time does not skip the next tick.
                now
            };
            #[cfg(test)]
            {
                self.elapsed_since_encode = Duration::ZERO;
            }
            let mut vf = match result {
                Ok(vf) if vf.union.is_none() => {
                    self.repeat_no_outputs += 1;
                    return Ok(());
                }
                Ok(vf) => vf,
                Err(error) => {
                    if error.to_string() == scrap::codec::ENCODE_NEED_SWITCH {
                        // For good: as the capture loop does, or the picture stays soft until something moves.
                        encoder.disable();
                        hbb_common::log::error!("switch due to encoder need switch on a still screen");
                        bail!("SWITCH");
                    }
                    self.repeat_no_outputs += 1;
                    self.repeat_failures += 1;
                    if error.is::<scrap::VpxNoOutput>() {
                        hbb_common::throttled_log!(
                            Duration::from_secs(60),
                            trace,
                            "static refresh produced no output: {error:?}"
                        );
                    } else {
                        hbb_common::throttled_log!(
                            Duration::from_secs(60),
                            debug,
                            "static refresh failed ({}): {error:?}",
                            self.repeat_failures
                        );
                    }
                    return Ok(());
                }
            };
            self.repeat_output_counter += 1;
            self.repeat_failures = 0;
            if self.hardware_backend == HardwareBackend::MediaFoundation {
                if self.still.finished(h264_bytes(&vf), encoder.bitrate()) {
                    self.repeat_output_counter = self.repeat_output_limit;
                }
            }
            vf.display = self.display_idx as _;
            let mut msg = Message::new();
            msg.set_video_frame(vf);
            self.recorder
                .lock()
                .unwrap()
                .as_mut()
                .map(|r| r.write_message(&msg, self.width, self.height));
            let send_conn_ids = self.sp.send_video_frame(msg);
            frame_controller.set_send(now, send_conn_ids);
            // Static refinement must not count as motion for adaptive bitrate.
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{connection::ConnInner, service::Service};
    use hbb_common::tokio::sync::mpsc;
    use scrap::{
        codec::{EncoderApi, EncoderCfg, BR_BALANCED},
        vpxcodec::{VpxEncoderConfig, VpxVideoCodecId},
        EncodeYuvFormat,
    };
    use std::{cell::Cell, rc::Rc};

    pub(super) fn new_refresh<'a>(
        source: VideoSource,
        codec_format: CodecFormat,
        sp: &'a GenericService,
        recorder: &'a Arc<Mutex<Option<Recorder>>>,
        display_idx: usize,
        width: usize,
        height: usize,
    ) -> StaticRefresh<'a> {
        // The mock encoders simulate each format without a hardware backend.
        let config = EncoderCfg::VPX(VpxEncoderConfig {
            width: width as _,
            height: height as _,
            quality: BR_BALANCED,
            codec: VpxVideoCodecId::VP9,
            keyframe_interval: None,
        });
        StaticRefresh::new(
            source,
            codec_format,
            &config,
            sp,
            recorder,
            display_idx,
            width,
            height,
        )
    }

    struct CountingEncoder(Rc<Cell<usize>>);

    impl EncoderApi for CountingEncoder {
        fn new(_: EncoderCfg, _: bool) -> ResultType<Self> {
            unreachable!()
        }

        fn encode_to_message(&mut self, frame: EncodeInput, _: i64) -> ResultType<VideoFrame> {
            match frame {
                EncodeInput::YUV(yuv) => assert_eq!(yuv, &[1]),
                #[cfg(all(windows, feature = "vram"))]
                EncodeInput::Repeat => {}
                _ => panic!("unexpected encoder input"),
            }
            self.0.set(self.0.get() + 1);
            let mut vf = VideoFrame::new();
            vf.set_h264s(Default::default());
            Ok(vf)
        }

        fn yuvfmt(&self) -> EncodeYuvFormat {
            unreachable!()
        }

        #[cfg(feature = "vram")]
        fn input_texture(&self) -> bool {
            false
        }

        fn set_quality(&mut self, _: f32) -> ResultType<()> {
            unreachable!()
        }

        fn bitrate(&self) -> u32 {
            1000
        }

        fn support_changing_quality(&self) -> bool {
            false
        }

        fn latency_free(&self) -> bool {
            true
        }

        fn is_hardware(&self) -> bool {
            false
        }

        fn disable(&self) {
            unreachable!()
        }
    }

    fn attempt(
        refresh: &mut StaticRefresh<'_>,
        calls: &Rc<Cell<usize>>,
        yuv: &[u8],
        spf: Duration,
    ) {
        let mut encoder = Encoder {
            codec: Box::new(CountingEncoder(Rc::clone(calls))),
        };
        refresh
            .try_encode(
                yuv,
                spf,
                BR_BALANCED,
                Instant::now(),
                0,
                &mut encoder,
                &mut VideoFrameController::new(0),
            )
            .unwrap();
    }

    #[test]
    fn long_network_waits_preserve_budget_and_new_frames_restart_it() {
        let sp = GenericService::new("static-refresh-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::VP9,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let calls = Rc::new(Cell::new(0));
        let spf = Duration::from_millis(100);
        refresh.on_frame(&EncodeInput::YUV(&[1]), Change::Large);
        refresh.on_encoded(true);
        let limit = max_repeat_frames(CodecFormat::VP9, BR_BALANCED, HardwareBackend::Other);
        for _ in 0..limit {
            refresh.elapsed_since_encode = Duration::from_secs(60);
            attempt(&mut refresh, &calls, &[1], spf);
        }
        assert_eq!(calls.get(), limit);

        refresh.elapsed_since_encode = Duration::from_secs(600);
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(calls.get(), limit);

        refresh.on_frame(&EncodeInput::YUV(&[1]), Change::Large);
        refresh.on_encoded(true);
        refresh.elapsed_since_encode = Duration::from_secs(1);
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(calls.get(), limit + 1);
    }

    #[test]
    fn media_foundation_repeats_slowly_and_stops_when_nothing_is_added() {
        let sp = GenericService::new("static-refresh-mf-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        refresh.hardware_backend = HardwareBackend::MediaFoundation;
        let calls = Rc::new(Cell::new(0));
        let spf = Duration::from_millis(10);
        refresh.on_frame(&EncodeInput::YUV(&[1]), Change::Large);
        refresh.on_encoded(true);
        for (elapsed_ms, expected) in [(99, 0), (100, 1), (99, 1), (100, 2), (100, 3), (60_000, 3)] {
            refresh.elapsed_since_encode = Duration::from_millis(elapsed_ms);
            attempt(&mut refresh, &calls, &[1], spf);
            assert_eq!(calls.get(), expected);
        }
        // A key frame for a viewer that lost its picture is sharpened again.
        refresh.restart();
        refresh.elapsed_since_encode = Duration::from_millis(100);
        attempt(&mut refresh, &calls, &[1], spf);
        assert_eq!(calls.get(), 4);
        // After a large frame the encoder saves, and its small frames say nothing yet: ten frames' worth to make up for, then three.
        refresh.on_frame(&EncodeInput::YUV(&[1]), Change::Large);
        refresh.on_frame_encoded(&FrameEncodeResult { send_conn_ids: HashSet::from([1]), vpx_no_output: false, bytes: 42_000 }, 1000);
        assert_eq!(repeats(&mut refresh), 12);
    }

    /// How often the picture is fed again until that stops.
    fn repeats(refresh: &mut StaticRefresh<'_>) -> usize {
        let calls = Rc::new(Cell::new(0));
        for _ in 0..1000 {
            refresh.elapsed_since_encode = Duration::from_secs(1);
            attempt(refresh, &calls, &[1], Duration::from_millis(33));
        }
        calls.get()
    }

    #[test]
    fn a_small_change_never_restarts_the_sharpening() {
        let sp = GenericService::new("static-refresh-small-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let change = |refresh: &mut StaticRefresh<'_>, change| {
            refresh.on_frame(&EncodeInput::YUV(&[1]), change);
            refresh.on_encoded(true);
        };
        let limit = max_repeat_frames(CodecFormat::H264, BR_BALANCED, HardwareBackend::Other);
        let calls = Rc::new(Cell::new(0));
        // A clock ticks all through the first run, which goes on where it was.
        change(&mut refresh, Change::Large);
        for n in 1..=limit - 10 {
            refresh.elapsed_since_encode = Duration::from_secs(1);
            attempt(&mut refresh, &calls, &[1], Duration::from_millis(33));
            assert_eq!(calls.get(), n);
            if n % 7 == 0 {
                change(&mut refresh, Change::Small);
            }
        }
        assert_eq!(repeats(&mut refresh), 10);
        // From then on each tick gets three, and the same picture again gets none.
        for _ in 0..100 {
            change(&mut refresh, Change::Small);
            assert_eq!(repeats(&mut refresh), 3);
            change(&mut refresh, Change::None);
            assert_eq!(repeats(&mut refresh), 0);
        }
        // An encoder that still has to save first gets that many more, whether it spent on what came before or on the change itself.
        let sent = |refresh: &mut StaticRefresh<'_>, change, bytes| {
            refresh.on_frame(&EncodeInput::YUV(&[1]), change);
            refresh.on_frame_encoded(&FrameEncodeResult { send_conn_ids: HashSet::from([1]), vpx_no_output: false, bytes }, 1000);
        };
        sent(&mut refresh, Change::Small, 42_000);
        assert_eq!(repeats(&mut refresh), 3 + 10);
        refresh.still = Default::default();
        sent(&mut refresh, Change::None, 42_000);
        assert_eq!(repeats(&mut refresh), 0, "the same picture again gets none whatever it cost");
        refresh.still = Default::default();
        sent(&mut refresh, Change::None, 42_000);
        sent(&mut refresh, Change::Small, 0);
        assert_eq!(repeats(&mut refresh), 3 + 9);
        // Forty at most.
        for _ in 0..100 {
            sent(&mut refresh, Change::None, 42_000);
        }
        sent(&mut refresh, Change::Small, 0);
        assert_eq!(repeats(&mut refresh), 40);
        refresh.still = Default::default();
        // What the capture loop feeds again for the encoder is of the same three.
        change(&mut refresh, Change::Small);
        for _ in 0..3 {
            assert!(refresh.may_resend());
            refresh.on_resent(&FrameEncodeResult { send_conn_ids: HashSet::from([1]), vpx_no_output: false, bytes: 0 }, 1000);
        }
        assert!(!refresh.may_resend());
        assert_eq!(repeats(&mut refresh), 0);
        // A large change, and a viewer that lost its picture, get all of it again.
        change(&mut refresh, Change::Large);
        assert!(refresh.may_resend());
        assert_eq!(repeats(&mut refresh), limit);
        assert!(refresh.may_resend());
        change(&mut refresh, Change::Small);
        refresh.restart();
        assert_eq!(repeats(&mut refresh), limit);
    }

    #[test]
    fn a_frame_is_compared_in_every_format_an_encoder_takes() {
        let (w, h) = (128, 128); // 64 blocks: four are large
        for (pixfmt, stride, u, v, len) in [
            (Pixfmt::NV12, vec![w, w], w * h, 0, w * h * 3 / 2),
            (Pixfmt::I420, vec![w, w / 2, w / 2], w * h, w * h * 5 / 4, w * h * 3 / 2),
            (Pixfmt::I444, vec![w, w, w], w * h, w * h * 2, w * h * 3),
        ] {
            let f = EncodeYuvFormat { pixfmt, w, h, stride, u, v };
            let mut picture = vec![0; len];
            let mut changes = Changes::default();
            let mut seen = |p: &[u8]| look(&mut changes, &EncodeInput::YUV(p), &f);
            assert_eq!((seen(&picture), seen(&picture)), (Change::Large, Change::None));
            picture[len - 1] = 1;
            assert_eq!(seen(&picture), Change::Small);
            picture[..w * 64].fill(1);
            assert_eq!(seen(&picture), Change::Large);
            let texture = EncodeInput::Texture((std::ptr::null_mut(), 0));
            assert_eq!(look(&mut changes, &texture, &f), Change::Large);
        }
    }

    #[test]
    fn initial_delay_repeat_interval_and_qos_limit_refresh_rate() {
        let sp = GenericService::new("static-refresh-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let calls = Rc::new(Cell::new(0));
        refresh.on_frame(&EncodeInput::YUV(&[1]), Change::Large);
        refresh.on_encoded(true);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 0);

        refresh.elapsed_since_encode = Duration::from_millis(50);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 0);

        refresh.elapsed_since_encode = Duration::from_millis(100);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 1);

        refresh.elapsed_since_encode = Duration::from_millis(33);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 1);

        refresh.elapsed_since_encode = Duration::from_secs(1) / 30;
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 2);

        refresh.elapsed_since_encode = Duration::from_millis(49);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(50));
        assert_eq!(calls.get(), 2);
        refresh.elapsed_since_encode = Duration::from_millis(50);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(50));
        assert_eq!(calls.get(), 3);

        refresh.on_frame(&EncodeInput::YUV(&[1]), Change::Large);
        refresh.on_encoded(true);
        refresh.elapsed_since_encode = Duration::from_millis(50);
        attempt(&mut refresh, &calls, &[1], Duration::from_millis(10));
        assert_eq!(calls.get(), 3);

        refresh.elapsed_since_encode = Duration::from_secs(1);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 3);

        refresh.elapsed_since_encode = Duration::from_secs(3);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 4);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 4);
        refresh.elapsed_since_encode = Duration::from_millis(1999);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 4);
        refresh.elapsed_since_encode = Duration::from_millis(2000);
        attempt(&mut refresh, &calls, &[1], Duration::from_secs(2));
        assert_eq!(calls.get(), 5);
    }

    #[test]
    #[cfg(all(windows, feature = "vram"))]
    fn texture_frames_request_repeats_without_accessing_capture_resources() {
        let sp = GenericService::new("static-refresh-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        let calls = Rc::new(Cell::new(0));
        // Deliberately not a D3D resource: neither hook may dereference it.
        let texture = std::ptr::NonNull::<u8>::dangling().as_ptr() as _;
        for _ in 0..60 {
            refresh.on_frame(&EncodeInput::Texture((texture, 0)), Change::Large);
        }
        refresh.on_encoded(true);
        refresh.elapsed_since_encode = Duration::from_secs(1);
        attempt(&mut refresh, &calls, &[], Duration::from_millis(16));
        assert_eq!(calls.get(), 1);

        for frame in [
            EncodeInput::YUV(&[1]),
            EncodeInput::Texture((texture, 90)),
            EncodeInput::Texture((std::ptr::null_mut(), 0)),
        ] {
            refresh.on_frame(&frame, Change::Large);
            refresh.on_encoded(true);
            refresh.elapsed_since_encode = Duration::from_secs(1);
            attempt(&mut refresh, &calls, &[], Duration::from_millis(16));
            assert_eq!(calls.get(), 1);
        }
    }

    #[test]
    fn cameras_av1_and_missing_frames_are_not_refreshed() {
        let sp = GenericService::new("static-refresh-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let calls = Rc::new(Cell::new(0));
        for (source, codec_format, yuv) in [
            (VideoSource::Camera, CodecFormat::VP9, &[1][..]),
            (VideoSource::Monitor, CodecFormat::AV1, &[1][..]),
            (VideoSource::Monitor, CodecFormat::VP9, &[][..]),
        ] {
            let mut refresh = new_refresh(source, codec_format, &sp, &recorder, 0, 1, 1);
            refresh.on_frame(&EncodeInput::YUV(yuv), Change::Large);
            refresh.on_encoded(true);
            refresh.elapsed_since_encode = Duration::from_secs(60);
            attempt(&mut refresh, &calls, yuv, Duration::from_millis(100));
        }
        assert_eq!(calls.get(), 0);
    }

    fn assert_output_budget(
        refresh: &mut StaticRefresh<'_>,
        sp: &GenericService,
        quality: f32,
        expected: usize,
    ) {
        let (tx, rx) = mpsc::unbounded_channel();
        sp.on_subscribe(ConnInner::new(1, None, Some(tx)));
        let mut encoder = Encoder {
            codec: Box::new(CountingEncoder(Rc::new(Cell::new(0)))),
        };
        refresh.on_frame(&EncodeInput::YUV(&[1]), Change::Large);
        refresh.on_encoded(true);
        for _ in 0..=expected {
            refresh.elapsed_since_encode = Duration::from_secs(1);
            refresh
                .try_encode(
                    &[1],
                    Duration::from_millis(33),
                    quality,
                    Instant::now(),
                    0,
                    &mut encoder,
                    &mut VideoFrameController::new(0),
                )
                .unwrap();
        }
        assert_eq!(rx.len(), expected);
        sp.on_unsubscribe(1);
    }

    #[test]
    fn quality_changes_preserve_the_largest_budget_until_a_new_frame() {
        let sp = GenericService::new("repeat-quality-change-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        let mut refresh = new_refresh(
            VideoSource::Monitor,
            CodecFormat::H264,
            &sp,
            &recorder,
            0,
            1,
            1,
        );
        refresh.hardware_backend = HardwareBackend::MediaCodec;
        let (tx, rx) = mpsc::unbounded_channel();
        sp.on_subscribe(ConnInner::new(1, None, Some(tx)));
        let mut encoder = Encoder {
            codec: Box::new(CountingEncoder(Rc::new(Cell::new(0)))),
        };
        for (new_frame, quality, attempts, expected) in [
            (true, BR_BALANCED, 11, 11),
            (false, BR_BEST, 20, 20),
            (false, 0.1, 50, 50),
            (false, BR_BEST, 50, 50),
            (false, 0.1, 50, 50),
            (true, BR_BEST, 20, 60),
        ] {
            if new_frame {
                refresh.on_frame(&EncodeInput::YUV(&[1]), Change::Large);
                refresh.on_encoded(true);
            }
            for _ in 0..attempts {
                refresh.elapsed_since_encode = Duration::from_secs(1);
                refresh
                    .try_encode(
                        &[1],
                        Duration::from_millis(33),
                        quality,
                        Instant::now(),
                        0,
                        &mut encoder,
                        &mut VideoFrameController::new(0),
                    )
                    .unwrap();
            }
            assert_eq!(rx.len(), expected);
        }
        sp.on_unsubscribe(1);
    }

    #[test]
    fn quality_bands_stop_each_backend_at_its_output_budget() {
        let sp = GenericService::new("repeat-quality-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        assert_eq!(
            [0.1, BR_SPEED, BR_BALANCED, BR_BEST]
                .map(|q| { max_repeat_frames(CodecFormat::H264, q, HardwareBackend::Vaapi) }),
            [150, 100, 90, 60]
        );
        assert_eq!(
            [0.1, BR_SPEED, BR_BALANCED, BR_BEST]
                .map(|q| { max_repeat_frames(CodecFormat::H264, q, HardwareBackend::MediaCodec) }),
            [50, 20, 20, 10]
        );
        assert_eq!(
            [0.1, BR_SPEED, BR_BALANCED, BR_BEST]
                .map(|q| { max_repeat_frames(CodecFormat::H265, q, HardwareBackend::MediaCodec) }),
            [90, 20, 20, 20]
        );
        for codec in [
            CodecFormat::VP8,
            CodecFormat::VP9,
            CodecFormat::H264,
            CodecFormat::H265,
        ] {
            for backend in [
                HardwareBackend::Nvenc,
                HardwareBackend::Qsv,
                HardwareBackend::Amf,
                HardwareBackend::Vaapi,
                HardwareBackend::VideoToolbox,
                HardwareBackend::MediaCodec,
                HardwareBackend::Other,
            ] {
                let mut refresh = new_refresh(VideoSource::Monitor, codec, &sp, &recorder, 0, 1, 1);
                refresh.hardware_backend = backend;
                for quality in [
                    0.1,
                    BR_BEST,
                    BR_SPEED,
                    BR_BALANCED,
                    BR_SPEED + 0.01,
                    BR_BEST + 0.1,
                ] {
                    let limit = max_repeat_frames(codec, quality, backend);
                    assert_output_budget(&mut refresh, &sp, quality, limit);
                }
            }
        }
    }

    #[test]
    fn speed_boundary_uses_the_speed_preset_for_all_backends() {
        for codec in [
            CodecFormat::VP8,
            CodecFormat::VP9,
            CodecFormat::H264,
            CodecFormat::H265,
        ] {
            for backend in [
                HardwareBackend::Nvenc,
                HardwareBackend::Qsv,
                HardwareBackend::Amf,
                HardwareBackend::Vaapi,
                HardwareBackend::VideoToolbox,
                HardwareBackend::MediaCodec,
                HardwareBackend::Other,
            ] {
                assert_eq!(
                    max_repeat_frames(codec, BR_SPEED, backend),
                    max_repeat_frames(codec, BR_SPEED + 0.01, backend),
                    "{codec:?} {backend:?}"
                );
            }
        }
    }

    #[test]
    #[cfg(feature = "hwcodec")]
    fn ram_config_selects_the_actual_backend_and_preserves_other_encoders() {
        let sp = GenericService::new("repeat-backend-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        for (name, expected) in [
            ("h264_nvenc", HardwareBackend::Nvenc),
            ("hevc_nvenc", HardwareBackend::Nvenc),
            ("h264_qsv", HardwareBackend::Qsv),
            ("hevc_qsv", HardwareBackend::Qsv),
            ("h264_amf", HardwareBackend::Amf),
            ("hevc_amf", HardwareBackend::Amf),
            ("h264_vaapi", HardwareBackend::Vaapi),
            ("hevc_vaapi", HardwareBackend::Other),
            ("hevc_videotoolbox", HardwareBackend::VideoToolbox),
            ("h264_videotoolbox", HardwareBackend::Other),
            ("h264_mediacodec", HardwareBackend::MediaCodec),
            ("hevc_mediacodec", HardwareBackend::MediaCodec),
        ] {
            let config = EncoderCfg::HWRAM(scrap::hwcodec::HwRamEncoderConfig {
                name: name.to_owned(),
                mc_name: None,
                width: 1920,
                height: 1080,
                quality: BR_BALANCED,
                keyframe_interval: None,
            });
            let codec_format = if name.starts_with("hevc_") {
                CodecFormat::H265
            } else {
                CodecFormat::H264
            };
            let mut refresh = StaticRefresh::new(
                VideoSource::Monitor,
                codec_format,
                &config,
                &sp,
                &recorder,
                0,
                1920,
                1080,
            );
            for quality in [0.1, BR_SPEED, BR_BALANCED, BR_BEST] {
                let limit = max_repeat_frames(codec_format, quality, expected);
                assert_output_budget(&mut refresh, &sp, quality, limit);
            }
        }
    }

    #[test]
    #[cfg(feature = "vram")]
    fn vram_config_resolves_ffmpeg_to_the_actual_hardware_backend() {
        let sp = GenericService::new("repeat-vram-backend-test".to_owned(), false);
        let recorder = Arc::new(Mutex::new(None));
        for (vendor, expected) in [
            ("NV", HardwareBackend::Nvenc),
            ("MFX", HardwareBackend::Qsv),
            ("AMF", HardwareBackend::Amf),
            ("FFMPEG", HardwareBackend::Other),
        ] {
            let config = EncoderCfg::VRAM(scrap::vram::VRamEncoderConfig {
                device: Default::default(),
                width: 1920,
                height: 1080,
                quality: BR_BALANCED,
                keyframe_interval: None,
                feature: serde_json::from_value(serde_json::json!({
                    "driver": "FFMPEG",
                    "vendor": vendor,
                    "luid": 0,
                    "data_format": "H264",
                }))
                .unwrap(),
            });
            let mut refresh = StaticRefresh::new(
                VideoSource::Monitor,
                CodecFormat::H264,
                &config,
                &sp,
                &recorder,
                0,
                1920,
                1080,
            );
            for quality in [0.1, BR_SPEED, BR_BALANCED, BR_BEST] {
                let limit = max_repeat_frames(CodecFormat::H264, quality, expected);
                assert_output_budget(&mut refresh, &sp, quality, limit);
            }
        }
    }
}

#[cfg(test)]
mod error_tests;
