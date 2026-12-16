// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Windows Media Foundation H.264 encoder (hardware MFT first, Microsoft's software MFT after).
//!
//! Written against Microsoft's documentation. See `docs/design.md` for the quirks handled and for what has been run where.

use std::ptr;

use windows::core::{Interface, GUID};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

use crate::config::{Backend, EncoderConfig, PixelFormat, Profile, RateControl};
use crate::keyframe::KeyframeScheduler;
use crate::packetize::Packetizer;
use crate::flow::{self, Driver, Ev, InputResult, Out};
// These names shadow the glob import above: nothing here may link to mfplat.dll (see mfplat.rs).
use crate::mfplat::{MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFShutdown, MFStartup, MFTEnumEx};
use crate::{convert, Encoder, Error, Frame, Packet};

/// Smallest output buffer if the MFT reports no size.
const MIN_OUT_BYTES: u32 = 1 << 20;
/// Minimum frames between two keyframes, however many a viewer asks for.
const MIN_KEY_GAP: u32 = 4;

fn werr(what: &str, e: windows::core::Error) -> Error {
    Error::Encode(format!("{what}: {e}"))
}

/// What was chosen, for logs and for the host to report.
#[derive(Clone, Debug)]
pub struct EncoderInfo {
    pub name: String,
    pub hardware: bool,
    pub is_async: bool,
    pub d3d_manager: bool,
}

pub struct MfEncoder {
    cfg: EncoderConfig,
    mft: IMFTransform,
    codec: Option<ICodecAPI>,
    events: Option<IMFMediaEventGenerator>,
    info: EncoderInfo,
    sched: KeyframeScheduler,
    pk: Packetizer,
    scratch: Vec<u8>,
    /// Reused output sample when the MFT does not provide its own (allocated once).
    out_sample: Option<IMFSample>,
    flow: flow::Flow,
    started: bool,
    activate: Option<IMFActivate>,
    _dev: Option<(ID3D11Device, IMFDXGIDeviceManager)>,
    _mf: MfGuard,
}

// SAFETY: the MFT objects live in the MTA, so any thread of it may use them, one at a time. The MTA lasts while some thread is in
// it: the guard's reference belongs to the thread that opened the encoder, which must therefore outlive it. `worker.rs` opens, uses
// and drops it on one thread.
unsafe impl Send for MfEncoder {}

impl MfEncoder {
    pub fn info(&self) -> &EncoderInfo {
        &self.info
    }

    /// Hardware H.264 encoders on this machine: names only, nothing is started.
    pub fn list_hardware() -> Vec<String> {
        unsafe {
            let Ok(_g) = MfGuard::acquire() else { return vec![] };
            enumerate(true)
                .map(|v| v.iter().map(|a| friendly_name(a)).collect())
                .unwrap_or_default()
        }
    }

    fn open(cfg: &EncoderConfig) -> Result<Self, Error> {
        unsafe {
            let g = MfGuard::acquire().map_err(|e| werr("MFStartup", e))?;
            let mut last = String::from("none tried");
            if cfg.backend != Backend::SoftwareOnly {
                match enumerate(true) {
                    Ok(list) if list.is_empty() => last = "no hardware H.264 MFT enumerated".into(),
                    Ok(list) => {
                        for act in list {
                            match Self::from_activate(cfg, &act, true, g.clone()) {
                                Ok(e) => return Ok(e),
                                Err(e) => {
                                    last = format!("{}: {e}", friendly_name(&act));
                                    // Release the vendor's encode session before trying the next MFT.
                                    let _ = act.ShutdownObject();
                                }
                            }
                        }
                    }
                    Err(e) => last = format!("MFTEnumEx: {e}"),
                }
            }
            if cfg.backend == Backend::HardwareOnly {
                return Err(Error::Unavailable(last));
            }
            let sw: IMFTransform = CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| Error::Unavailable(format!("software MFT: {e}; hardware: {last}")))?;
            Self::setup(cfg, sw, "Microsoft H264 Encoder MFT".into(), false, None, None, g)
        }
    }

    unsafe fn from_activate(cfg: &EncoderConfig, act: &IMFActivate, hw: bool, g: MfGuard) -> Result<Self, Error> {
        let name = friendly_name(act);
        let mft: IMFTransform = act.ActivateObject().map_err(|e| werr("ActivateObject", e))?;
        // The probe (probe.rs) finds out which of the two works on this machine.
        let dev = if cfg.d3d_manager { Some(make_device_manager().map_err(|e| werr("D3D11 device manager", e))?) } else { None };
        Self::setup(cfg, mft, name, hw, dev, Some(act.clone()), g)
    }

    unsafe fn setup(
        cfg: &EncoderConfig,
        mft: IMFTransform,
        name: String,
        hardware: bool,
        dev: Option<(ID3D11Device, IMFDXGIDeviceManager)>,
        activate: Option<IMFActivate>,
        mf: MfGuard,
    ) -> Result<Self, Error> {
        // Async MFTs must be unlocked before use (quirk 1).
        let mut is_async = false;
        if let Ok(attrs) = mft.GetAttributes() {
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1 {
                is_async = true;
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(|e| werr("async unlock", e))?;
            }
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        }
        let mut d3d_manager = false;
        if let (true, Some((_, mgr))) = (hardware, dev.as_ref()) {
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize).map_err(|e| werr("D3D manager", e))?;
            d3d_manager = true;
        }

        let codec: Option<ICodecAPI> = mft.cast().ok();
        if let Some(c) = &codec {
            apply_codec_settings(c, cfg)?;
        }

        // Output type first, then input (quirk: H.264 encoders refuse input before output).
        let out_t = MFCreateMediaType().map_err(|e| werr("MFCreateMediaType", e))?;
        out_t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| werr("major", e))?;
        out_t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| werr("subtype", e))?;
        out_t.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_kbps * 1000).map_err(|e| werr("bitrate", e))?;
        set_size_rate(&out_t, cfg)?;
        out_t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| werr("interlace", e))?;
        declare_colours(&out_t);
        let prof = match cfg.profile {
            Profile::Baseline => eAVEncH264VProfile_Base.0,
            Profile::Main => eAVEncH264VProfile_Main.0,
        };
        out_t.SetUINT32(&MF_MT_MPEG2_PROFILE, prof as u32).map_err(|e| werr("profile", e))?;
        out_t.SetUINT32(&MF_MT_MPEG2_LEVEL, cfg.level_idc() as u32).map_err(|e| werr("level", e))?;
        mft.SetOutputType(0, &out_t, 0).map_err(|e| werr("SetOutputType", e))?;

        let in_t = MFCreateMediaType().map_err(|e| werr("MFCreateMediaType", e))?;
        in_t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| werr("major", e))?;
        in_t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| werr("subtype", e))?;
        set_size_rate(&in_t, cfg)?;
        in_t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| werr("interlace", e))?;
        declare_colours(&in_t);
        mft.SetInputType(0, &in_t, 0).map_err(|e| werr("SetInputType", e))?;

        let out_sample = out_sample_for(&mft)?;
        let mut pk = Packetizer::new(cfg.output);
        if let Ok(cur) = mft.GetOutputCurrentType(0) {
            seed_from_type(&mut pk, &cur);
        }

        mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0).map_err(|e| werr("flush", e))?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| werr("begin", e))?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| werr("start", e))?;

        let events: Option<IMFMediaEventGenerator> = if is_async { mft.cast().ok() } else { None };
        if is_async && events.is_none() {
            return Err(Error::Encode("async MFT without an event generator".into()));
        }
        Ok(Self {
            cfg: cfg.clone(),
            mft,
            codec,
            events,
            info: EncoderInfo { name, hardware, is_async, d3d_manager },
            sched: KeyframeScheduler::new(cfg.gop_frames, MIN_KEY_GAP),
            pk,
            scratch: Vec::new(),
            out_sample,
            flow: flow::Flow::default(),
            started: false,
            activate,
            _dev: dev,
            _mf: mf,
        })
    }

    unsafe fn make_sample(nv12: &[u8], pts_us: i64, fps: u32) -> Result<IMFSample, Error> {
        let buf = MFCreateMemoryBuffer(nv12.len() as u32).map_err(|e| werr("MFCreateMemoryBuffer", e))?;
        let mut p: *mut u8 = ptr::null_mut();
        buf.Lock(&mut p, None, None).map_err(|e| werr("Lock", e))?;
        ptr::copy_nonoverlapping(nv12.as_ptr(), p, nv12.len());
        buf.Unlock().map_err(|e| werr("Unlock", e))?;
        buf.SetCurrentLength(nv12.len() as u32).map_err(|e| werr("SetCurrentLength", e))?;
        let s = MFCreateSample().map_err(|e| werr("MFCreateSample", e))?;
        s.AddBuffer(&buf).map_err(|e| werr("AddBuffer", e))?;
        s.SetSampleTime(pts_us * 10).map_err(|e| werr("SetSampleTime", e))?;
        s.SetSampleDuration(10_000_000 / fps as i64).map_err(|e| werr("SetSampleDuration", e))?;
        Ok(s)
    }

    unsafe fn sample_to_packet(&mut self, s: &IMFSample) -> Result<Packet, Error> {
        let b = s.ConvertToContiguousBuffer().map_err(|e| werr("contiguous", e))?;
        let mut p: *mut u8 = ptr::null_mut();
        let mut len = 0u32;
        b.Lock(&mut p, None, Some(&mut len)).map_err(|e| werr("Lock out", e))?;
        let raw = std::slice::from_raw_parts(p, len as usize).to_vec();
        b.Unlock().map_err(|e| werr("Unlock out", e))?;
        let t = s.GetSampleTime().unwrap_or(0);
        Ok(self.pk.packetize(&raw, t / 10))
    }

    unsafe fn encode_inner(&mut self, frame: &Frame) -> Result<Vec<Packet>, Error> {
        let mut out = Vec::new();
        let force = self.sched.next_is_key();
        let sample = {
            let nv12 = to_nv12(&self.cfg, &mut self.scratch, frame)?;
            Self::make_sample(nv12, frame.pts_us, self.cfg.fps)?
        };
        if force {
            if let Some(c) = &self.codec {
                // Best effort: if refused, the encoder's own first-frame IDR still stands.
                let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
        }
        self.started = true;
        if self.events.is_some() {
            flow::async_encode(self, &sample, frame.pts_us, &mut out)?;
        } else {
            flow::sync_encode(self, &sample, frame.pts_us, &mut out)?;
        }
        Ok(out)
    }
}

impl Driver for MfEncoder {
    type Input = IMFSample;

    fn flow(&mut self) -> &mut flow::Flow {
        &mut self.flow
    }

    fn next_event(&mut self, wait_ms: u32) -> Result<Option<Ev>, Error> {
        let Some(gen) = self.events.clone() else { return Ok(None) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms as u64);
        loop {
            match unsafe { gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => {
                    let kind = unsafe { ev.GetType() }.map_err(|e| werr("event type", e))?;
                    if kind == METransformNeedInput.0 as u32 {
                        return Ok(Some(Ev::NeedInput));
                    } else if kind == METransformHaveOutput.0 as u32 {
                        return Ok(Some(Ev::HaveOutput));
                    } else if kind == METransformDrainComplete.0 as u32 {
                        return Ok(Some(Ev::DrainComplete));
                    } else if kind == MEError.0 as u32 {
                        let hr = unsafe { ev.GetStatus() }.map(|h| h.0).unwrap_or(E_FAIL.0);
                        return Err(Error::Encode(format!("MFT error event 0x{hr:08x}")));
                    }
                    // other events (marker, status): ignore and read on
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if wait_ms == 0 || std::time::Instant::now() >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(e) => return Err(werr("GetEvent", e)),
            }
        }
    }

    fn input(&mut self, i: &IMFSample) -> Result<InputResult, Error> {
        match unsafe { self.mft.ProcessInput(0, i, 0) } {
            Ok(()) => Ok(InputResult::Accepted),
            Err(e) if e.code() == MF_E_NOTACCEPTING => Ok(InputResult::NotAccepting),
            Err(e) => Err(werr("ProcessInput", e)),
        }
    }

    fn output(&mut self, out: &mut Vec<Packet>) -> Result<Out, Error> {
        unsafe {
            let mut buf = MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, ..Default::default() };
            if let Some(s) = &self.out_sample {
                // Reuse the one allocation: empty it, hand the MFT a reference.
                if let Ok(b) = s.GetBufferByIndex(0) {
                    let _ = b.SetCurrentLength(0);
                }
                buf.pSample = std::mem::ManuallyDrop::new(Some(s.clone()));
            }
            let mut status = 0u32;
            let mut bufs = [buf];
            let r = self.mft.ProcessOutput(0, &mut bufs, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut bufs[0].pSample);
            let _events = std::mem::ManuallyDrop::take(&mut bufs[0].pEvents);
            match r {
                Ok(()) => match sample {
                    Some(s) => {
                        let pkt = self.sample_to_packet(&s)?;
                        out.push(pkt);
                        Ok(Out::Produced)
                    }
                    None => Ok(Out::Empty),
                },
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Out::NeedInput),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // Output type changed (some drivers do this after the first IDR): adopt theirs.
                    let t = self.mft.GetOutputAvailableType(0, 0).map_err(|e| werr("available type", e))?;
                    self.mft.SetOutputType(0, &t, 0).map_err(|e| werr("renegotiate", e))?;
                    seed_from_type(&mut self.pk, &t);
                    self.out_sample = out_sample_for(&self.mft)?;
                    Ok(Out::Renegotiated)
                }
                Err(e) => Err(werr("ProcessOutput", e)),
            }
        }
    }
}

impl Encoder for MfEncoder {
    fn new(cfg: EncoderConfig) -> Result<Self, Error> {
        cfg.validate()?;
        Self::open(&cfg)
    }

    fn encode(&mut self, frame: &Frame) -> Result<Vec<Packet>, Error> {
        unsafe { self.encode_inner(frame) }
    }

    fn request_keyframe(&mut self) {
        self.sched.request();
    }

    fn set_bitrate(&mut self, kbps: u32) -> Result<(), Error> {
        let mut c = self.cfg.clone();
        c.bitrate_kbps = kbps;
        c.validate()?;
        if let Some(codec) = &self.codec {
            unsafe {
                codec
                    .SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(kbps * 1000))
                    .map_err(|e| werr("set bitrate", e))?;
                if c.rate_control == RateControl::PeakConstrainedVbr {
                    let _ = codec.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(kbps * 1500));
                }
            }
        }
        self.cfg = c;
        Ok(())
    }

    fn pending(&self) -> u32 {
        self.flow.in_flight()
    }

    /// Drains what the encoder holds. The stream then restarts (a keyframe follows), so
    /// `encode` may be called again.
    fn flush(&mut self) -> Result<Vec<Packet>, Error> {
        let mut out = Vec::new();
        if !self.started {
            return Ok(out);
        }
        unsafe {
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0).map_err(|e| werr("drain", e))?;
            if self.events.is_some() {
                flow::async_flush(self, &mut out)?;
            } else {
                flow::sync_drain(self, &mut out)?;
                self.flow.clear();
            }
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        self.sched.request();
        Ok(out)
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
            if let Some(a) = &self.activate {
                let _ = a.ShutdownObject();
            }
        }
    }
}

// ---- helpers ----

/// Process-wide Media Foundation lifetime: MFStartup on the first guard, MFShutdown when the
/// last one drops. COM is initialised (MTA) on the acquiring thread and uninitialised on drop
/// only if the guard is dropped on that same thread; dropped elsewhere it leaves one COM
/// reference on the original thread, which ends with that thread.
struct MfGuardInner {
    com_thread: Option<std::thread::ThreadId>,
}

#[derive(Clone)]
struct MfGuard(#[allow(dead_code)] std::sync::Arc<MfGuardInner>);

static MF_REFS: std::sync::Mutex<u32> = std::sync::Mutex::new(0);

impl MfGuard {
    unsafe fn acquire() -> windows::core::Result<Self> {
        // S_OK and S_FALSE both need a matching CoUninitialize; RPC_E_CHANGED_MODE does not.
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let mut n = MF_REFS.lock().unwrap();
        if *n == 0 {
            if let Err(e) = MFStartup() {
                if com {
                    CoUninitialize();
                }
                return Err(e);
            }
        }
        *n += 1;
        Ok(Self(std::sync::Arc::new(MfGuardInner { com_thread: com.then(|| std::thread::current().id()) })))
    }
}

impl Drop for MfGuardInner {
    fn drop(&mut self) {
        unsafe {
            let mut n = MF_REFS.lock().unwrap();
            *n = n.saturating_sub(1);
            if *n == 0 {
                let _ = MFShutdown();
            }
            if self.com_thread == Some(std::thread::current().id()) {
                CoUninitialize();
            }
        }
    }
}

fn to_nv12<'a>(cfg: &EncoderConfig, scratch: &'a mut Vec<u8>, f: &'a Frame) -> Result<&'a [u8], Error> {
    let (w, h) = (cfg.width as usize, cfg.height as usize);
    match cfg.input {
        PixelFormat::Nv12 => f.data.get(..w * h * 3 / 2).ok_or_else(|| Error::Frame("short NV12 frame".into())),
        PixelFormat::I420 => {
            convert::i420_to_nv12(f.data, w, h, scratch)?;
            Ok(scratch)
        }
        PixelFormat::Bgra => {
            let stride = if f.stride == 0 { w * 4 } else { f.stride };
            convert::bgra_to_nv12(f.data, w, h, stride, scratch)?;
            Ok(scratch)
        }
    }
}

unsafe fn enumerate(hardware: bool) -> windows::core::Result<Vec<IMFActivate>> {
    let out_t = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let flags = if hardware {
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER
    } else {
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER
    };
    let mut p: *mut Option<IMFActivate> = ptr::null_mut();
    let mut n = 0u32;
    MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, &out_t, &mut p, &mut n)?;
    let mut v = Vec::new();
    if !p.is_null() {
        for i in 0..n as usize {
            // Take ownership of each activate object so it is released on drop.
            if let Some(a) = ptr::read(p.add(i)) {
                v.push(a);
            }
        }
        CoTaskMemFree(Some(p as *const _));
    }
    Ok(v)
}

unsafe fn friendly_name(a: &IMFActivate) -> String {
    let mut buf = [0u16; 128];
    let mut len = 0u32;
    // GetString copies into our buffer; avoids the CoTaskMem allocation of GetAllocatedString.
    if a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, Some(&mut len)).is_ok() {
        String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
    } else {
        "unnamed MFT".into()
    }
}

unsafe fn make_device_manager() -> windows::core::Result<(ID3D11Device, IMFDXGIDeviceManager)> {
    let mut dev: Option<ID3D11Device> = None;
    D3D11CreateDevice(
        None,
        D3D_DRIVER_TYPE_HARDWARE,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut dev),
        None,
        None,
    )?;
    let dev = dev.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    // Hardware MFTs use the device from several threads.
    if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    let mut token = 0u32;
    let mgr = MFCreateDXGIDeviceManager(&mut token)?;
    mgr.ResetDevice(&dev, token)?;
    Ok((dev, mgr))
}

unsafe fn set_size_rate(t: &IMFMediaType, cfg: &EncoderConfig) -> Result<(), Error> {
    let pack = |a: u32, b: u32| ((a as u64) << 32) | b as u64;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height)).map_err(|e| werr("frame size", e))?;
    t.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps, 1)).map_err(|e| werr("frame rate", e))?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(|e| werr("par", e))?;
    Ok(())
}

/// BT.601 with 16-235 luma, as `convert.rs` and the host make it. Best effort: `sps.rs` adds what the driver leaves out.
unsafe fn declare_colours(t: &IMFMediaType) {
    let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32);
    let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
}

/// The sample to receive output in, unless the MFT brings its own.
unsafe fn out_sample_for(mft: &IMFTransform) -> Result<Option<IMFSample>, Error> {
    let info = mft.GetOutputStreamInfo(0).map_err(|e| werr("GetOutputStreamInfo", e))?;
    if info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0 {
        return Ok(None);
    }
    let b = MFCreateMemoryBuffer(info.cbSize.max(MIN_OUT_BYTES)).map_err(|e| werr("alloc out", e))?;
    let s = MFCreateSample().map_err(|e| werr("alloc out sample", e))?;
    s.AddBuffer(&b).map_err(|e| werr("AddBuffer", e))?;
    Ok(Some(s))
}

unsafe fn seed_from_type(pk: &mut Packetizer, t: &IMFMediaType) {
    // MF_MT_MPEG_SEQUENCE_HEADER carries Annex B SPS+PPS on most encoders.
    let mut len = 0u32;
    if t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).map(|n| len = n).is_ok() && len > 0 {
        let mut b = vec![0u8; len as usize];
        if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut b, None).is_ok() {
            pk.seed(&b);
        }
    }
}

unsafe fn apply_codec_settings(c: &ICodecAPI, cfg: &EncoderConfig) -> Result<(), Error> {
    let set = |g: &GUID, v: VARIANT| c.SetValue(g, &v);
    // Best effort: drivers differ on what they accept, and a refused tuning knob should
    // not cost the whole encoder. Rate control is the exception.
    let _ = set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
    let mode = match cfg.rate_control {
        RateControl::Cbr => eAVEncCommonRateControlMode_CBR.0,
        RateControl::PeakConstrainedVbr => eAVEncCommonRateControlMode_PeakConstrainedVBR.0,
    };
    set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(mode as u32)).map_err(|e| werr("rate control", e))?;
    let _ = set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(cfg.bitrate_kbps * 1000));
    if cfg.rate_control == RateControl::PeakConstrainedVbr {
        let _ = set(&CODECAPI_AVEncCommonMaxBitRate, VARIANT::from(cfg.bitrate_kbps * 1500));
    }
    // No B-frames: they add a frame of delay each and WebCodecs would need reordering.
    let _ = set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
    // The scheduler owns keyframe timing, so the encoder's own GOP is effectively infinite.
    if set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(u32::MAX)).is_err() {
        // Refused, it would keep the driver's own default, often one or two seconds.
        let _ = set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(3000u32));
    }
    let _ = set(&CODECAPI_AVEncCommonRealTime, VARIANT::from(true));
    let _ = set(&CODECAPI_AVEncH264CABACEnable, VARIANT::from(cfg.profile != Profile::Baseline));
    Ok(())
}
