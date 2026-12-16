// The real negotiation in codec.rs, with the fake encoder behind the gate. One test, because the codec state is global.
use super::*;
use crate::CodecFormat;
use base::message_proto::{supported_decoding::PreferCodec, video_frame, SupportedDecoding};
use mestra_h264::fake::FakeEncoder;
use std::sync::atomic::{AtomicU32, Ordering};

/// Encoders from now on that fail on their first frame.
static FAILING: AtomicU32 = AtomicU32::new(0);

static REFUSED_WIDTHS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

pub(super) fn opener() -> Opener {
    Box::new(|cfg| {
        if REFUSED_WIDTHS.lock().unwrap().contains(&cfg.width) {
            return Err(Error::Unavailable("too wide".into()));
        }
        let mut fake = <FakeEncoder as mestra_h264::Encoder>::new(cfg)?;
        fake.fail_next = FAILING
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        // On its own thread and counted, as the real one is.
        Ok(Box::new(Worker::open(Open::new(history::Open::Session)?, move || Ok(fake))?))
    })
}

fn viewer(prefer: PreferCodec, h264: i32) -> SupportedDecoding {
    SupportedDecoding {
        ability_vp9: 1,
        ability_av1: 1,
        ability_h264: h264,
        prefer: prefer.into(),
        ..Default::default()
    }
}

fn open(width: usize, height: usize) -> ResultType<Encoder> {
    let config = config_for(width, height, 0.67, None).ok_or_else(|| anyhow!("no h264"))?;
    Encoder::new(EncoderCfg::H264(config), false)
}

fn pass_probe() {
    *GATE.lock().unwrap() = Gate::new();
    let mut gate = GATE.lock().unwrap();
    assert!(gate.claim_probe(Instant::now()));
    gate.probed(Report { ok: true, bitrate: true, ..Default::default() }, Instant::now());
}

#[test]
fn h264_is_chosen_used_and_left_for_another_codec_without_losing_the_session() {
    let join = |id, v| Encoder::update(EncodingUpdate::Update(id, v));

    // The probe is noted on the disk while it runs, so that a driver that takes Windows down is not probed at every start. If it
    // cannot be noted it does not run.
    let dir = std::env::temp_dir().join(format!("mestra-h264-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    HISTORY.lock().unwrap().load(history_file(&dir), 5).unwrap();
    let note = || std::fs::read_to_string(history_file(&dir)).unwrap();
    assert!(noted_probe(|| Report { ok: note().starts_with("2 "), ..Default::default() }).ok);
    assert!(note().starts_with("0 "));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(noted_probe(|| panic!("probed without a note")).text.contains("remembered"));
    *HISTORY.lock().unwrap() = History::new();

    // Before the probe has passed: the viewer asks for H.264 and gets a software codec.
    join(1, viewer(PreferCodec::H264, 1));
    assert!(matches!(Encoder::negotiated_codec(), CodecFormat::VP9 | CodecFormat::AV1));
    assert!(!Encoder::supported_encoding().h264);

    // The probe passes with the session open.
    pass_probe();
    Encoder::update(EncodingUpdate::Check);
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::H264);
    assert!(Encoder::supported_encoding().h264);

    // A second viewer that cannot decode H.264 moves both, and its leaving moves back.
    join(2, viewer(PreferCodec::VP9, 0));
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::VP9);
    Encoder::update(EncodingUpdate::Remove(2));
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::H264);
    // So does asking for VP9 or AV1 by name.
    join(1, viewer(PreferCodec::AV1, 1));
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::AV1);
    join(1, viewer(PreferCodec::Auto, 1));
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::H264);

    // Frames leave as the stock host sent them: h264s, Annex B, times in ms, parameter sets on the key frame.
    let mut encoder = open(640, 480).unwrap();
    let fmt = encoder.yuvfmt();
    assert_eq!((fmt.pixfmt, fmt.u, fmt.stride), (Pixfmt::NV12, 640 * 480, vec![640, 640]));
    let picture = vec![0u8; 640 * 480 * 3 / 2];
    let mut frame = |encoder: &mut Encoder, ms| {
        let vf = encoder.encode_to_message(EncodeInput::YUV(&picture), ms)?;
        match vf.union {
            Some(video_frame::Union::H264s(v)) => Ok::<_, hbb_common::anyhow::Error>(v.frames[0].clone()),
            other => bail!("not h264: {other:?}"),
        }
    };
    let first = frame(&mut encoder, 40).unwrap();
    assert!(first.key && first.pts == 40 && first.data.starts_with(&[0, 0, 0, 1, 0x67]));
    assert!(!frame(&mut encoder, 73).unwrap().key);
    assert!(encoder.latency_free() && encoder.is_hardware());

    // Quality moves the bitrate; a key frame comes when asked for, from the same encoder.
    let balanced = encoder.bitrate();
    encoder.set_quality(1.5).unwrap();
    assert!(encoder.bitrate() > balanced);
    assert!(encoder.request_keyframe() && !encoder.latency_free());
    assert!(frame(&mut encoder, 106).unwrap().key && encoder.latency_free());

    // A display H.264 cannot do is refused on its own, and the others keep H.264. A resized one is a new encoder.
    assert!(config_for(1365, 768, 0.67, None).is_none());
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::H264);
    drop(encoder);
    assert_eq!(HISTORY.lock().unwrap().now_open(), history::Open::Nothing);
    assert_eq!(open(1280, 720).unwrap().yuvfmt().w, 1280);

    // A display the encoder will not open for goes to VP9 alone: the choice stays H.264, so the others are not restarted.
    REFUSED_WIDTHS.lock().unwrap().push(7680);
    let vp9 = |width, height| {
        EncoderCfg::VPX(crate::VpxEncoderConfig { width, height, quality: 1.0, codec: crate::VpxVideoCodecId::VP9, keyframe_interval: None })
    };
    assert!(open(7680, 1080).is_err());
    assert!(config_for(7680, 1080, 0.67, None).is_none());
    assert_eq!(settle(&vp9(7680, 1080), 7680, 1080), CodecFormat::VP9);
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::H264);
    assert!(Encoder::supported_encoding().h264 && open(640, 480).is_ok());
    // Two sizes in a row is the driver: every display moves.
    REFUSED_WIDTHS.lock().unwrap().push(640);
    assert!(open(640, 480).is_err() && config_for(1280, 720, 0.67, None).is_some());
    REFUSED_WIDTHS.lock().unwrap().push(1280);
    assert!(open(1280, 720).is_err() && config_for(800, 600, 0.67, None).is_none());
    assert!(matches!(Encoder::negotiated_codec(), CodecFormat::VP9 | CodecFormat::AV1));
    REFUSED_WIDTHS.lock().unwrap().clear();
    pass_probe();
    Encoder::update(EncodingUpdate::Check);
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::H264);
    // A fallback for any other reason is everyone's, as in the stock host.
    assert_eq!(settle(&vp9(640, 480), 640, 480), CodecFormat::VP9);
    assert_eq!(Encoder::negotiated_codec(), CodecFormat::VP9);
    Encoder::update(EncodingUpdate::Check);

    // One bad encoder is replaced inside the session.
    FAILING.store(1, Ordering::SeqCst);
    let mut encoder = open(640, 480).unwrap();
    assert!(frame(&mut encoder, 0).unwrap().key);

    // But not for ever, however well each new one starts: after the fourth, the service is told to switch.
    for left in (0..mestra_h264::gate::MAX_REPLACED).rev() {
        FAILING.store(1, Ordering::SeqCst);
        let mut encoder = open(640, 480).unwrap();
        let result = frame(&mut encoder, 0);
        assert_eq!(result.is_ok(), left > 0);
        assert!(left > 0 || result.unwrap_err().to_string() == ENCODE_NEED_SWITCH);
    }
    pass_probe();

    // Two in a row: the video service is told to switch, disables this encoder, and finds another codec chosen. The viewer is
    // still connected throughout, and H.264 is neither offered nor opened.
    FAILING.store(2, Ordering::SeqCst);
    let mut encoder = open(640, 480).unwrap();
    assert_eq!(frame(&mut encoder, 0).unwrap_err().to_string(), ENCODE_NEED_SWITCH);
    encoder.disable();
    assert!(matches!(Encoder::negotiated_codec(), CodecFormat::VP9 | CodecFormat::AV1));
    assert!(!Encoder::supported_encoding().h264 && !Encoder::usable_encoding().unwrap().h264);
    assert!(config_for(640, 480, 0.67, None).is_none());

    // One chosen just before H.264 was withdrawn does not open, and the sessions have moved on.
    pass_probe();
    Encoder::update(EncodingUpdate::Check);
    let config = config_for(640, 480, 0.67, None).unwrap();
    GATE.lock().unwrap().failed(Instant::now());
    assert!(Encoder::new(EncoderCfg::H264(config), false).is_err());
    assert!(matches!(Encoder::negotiated_codec(), CodecFormat::VP9 | CodecFormat::AV1));
    Encoder::update(EncodingUpdate::Remove(1));
}

/// The calls the Mac cannot compile, so a test that only reads them: every probe is noted first, and as a probe; every encoder of
/// a session as one. Without it, undoing either would go unnoticed.
#[test]
fn windows_only_code_notes_the_driver_before_touching_it() {
    let source = include_str!("../h264.rs").split_whitespace().collect::<Vec<_>>().join(" ");
    let count = |what: &str| source.matches(what).count();
    assert_eq!((count("child::probe("), count("noted_probe(|| child::probe(&[]))")), (1, 1));
    assert_eq!(count("Open::new(history::Open::Probe)"), 1);
    assert_eq!((count("MfEncoder::new("), count("Worker::open(Open::new(history::Open::Session)?, move || { let encoder = MfEncoder::new(cfg)?;")), (1, 1));
}
