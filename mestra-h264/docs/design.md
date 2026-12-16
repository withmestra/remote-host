# mestra-h264: design

Status: built into the host. The platform-independent parts are unit tested. The Media Foundation code (`src/mft.rs`, `src/mfplat.rs`)
has run on one Windows PC, as SYSTEM in the console session: Intel Quick Sync (Iris Plus 640), async, without a D3D manager, 1280x720
Baseline, a bitrate change accepted, about 6 ms a frame. Below, "estimate" marks a guess for what that run didn't show;
`docs/h264-on-the-pc.md`, at the root of the repository, is how to check another PC.

## Why this exists

The fork drops the unlicensed `hwcodec` crate, which was its only H.264
and H.265 encoder. Without a replacement the host sends VP8/VP9/AV1 in software. Speed
matters most, so H.264 comes first (browsers decode it in hardware, and `avc1` is universal in
WebCodecs). This crate is the replacement: an encoder that asks the OS for H.264 and ships no codec.

## What it is

| Piece | File | Runs where |
| --- | --- | --- |
| `Encoder` trait (`new`, `encode`, `request_keyframe`, `set_bitrate`, `flush`) | `lib.rs` | everywhere |
| Config, validation, level and `avc1.*` codec string | `config.rs` | everywhere |
| Annex B and AVCC conversion, SPS/PPS extraction, `avcC` record, repetition at keyframes | `annexb.rs` | everywhere |
| Keyframe scheduling (GOP, on demand, minimum gap) | `keyframe.rs` | everywhere |
| Packetiser (repeat parameter sets, pick output format) | `packetize.rs` | everywhere |
| BGRA and I420 to NV12 | `convert.rs` | everywhere |
| `FakeEncoder` | `fake.rs` | everywhere |
| One display's encoder: replace it once if it fails, then give up; key-frame requests; what is still owed | `stream.rs` | everywhere |
| Whether H.264 is offered at all: after a good probe, not for a while after a failure | `gate.rs` | everywhere |
| The probe, and its one-line report | `probe.rs` | everywhere, `run_windows` on Windows |
| Repeats on a still screen | `still.rs` | everywhere |
| `MfEncoder` (Media Foundation) | `mft.rs` | Windows |
| `mfplat.dll`, loaded at run time so the host starts where it is missing (N editions) | `mfplat.rs` | Windows |

## MFT choice and fallbacks

Order tried by `MfEncoder::new` (`Backend::Auto`):

1. **Hardware MFTs**: `MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, HARDWARE | SORTANDFILTER, out = H264)`.
   On a typical screen PC this is expected to list Intel Quick Sync, NVIDIA or AMD encoders
   (seen: "Intel Quick Sync Video H.264 Encoder MFT"; the other two are an unverified estimate). Each is activated with
   `IMFActivate::ActivateObject`, given a D3D11 device manager, configured, and kept if every step
   succeeds; a vendor MFT that refuses configuration falls to the next one.
2. **Microsoft's software encoder** `CLSID_MSH264EncoderMFT`, created directly with `CoCreateInstance`
   (no D3D, CPU only). Microsoft's page "H.264 Video Encoder" lists Baseline, Main and High profiles and says low-latency
   mode encodes slices in parallel (read there; the encoder itself is unverified here).
3. If both fail the error is `Error::Unavailable` with every reason, and the host should fall back to
   VP9/AV1 (libvpx/libaom) rather than send nothing.

The host uses `Backend::HardwareOnly`: with no hardware encoder it sends VP9 or AV1. `SoftwareOnly` is for measuring.
The D3D11 device manager is optional (`EncoderConfig::d3d_manager`): the probe tries without, then with, and the host uses what worked.

### Settings (low latency)

Input NV12, output H.264. Output type is set before input type (Microsoft's encoder requires this order; that other encoders do is an unverified estimate).
Through `ICodecAPI`, best effort except rate control: `AVLowLatencyMode`, `AVEncCommonRateControlMode`
(CBR default, peak-constrained VBR option with peak 1.5 x mean), `AVEncCommonMeanBitRate`,
`AVEncMPVDefaultBPictureCount = 0`, `AVEncCommonRealTime`, CABAC only for Main. GOP is set to
unlimited in the encoder and owned by `KeyframeScheduler`, so keyframe timing is deterministic and
testable. On-demand keyframes use `CODECAPI_AVEncVideoForceKeyFrame` on the next input frame, with a
minimum gap of 4 frames so a viewer that asks repeatedly cannot cause a keyframe stream.
Bitrate changes use `AVEncCommonMeanBitRate` at runtime (unverified estimate: expected to work on
the MS encoder and common vendor MFTs, accepted by Quick Sync, untested on the others; if a driver rejects it `set_bitrate` returns the error and the old rate stays).

Profile: **Baseline** (constrained, `avc1.42E0xx`) is the default for the widest WebCodecs support
and no reordering; **Main** (`avc1.4D00xx`) is available. `EncoderConfig::codec_string` gives the
`xx` from the macroblock rate (level table A-1); `ParamSets::codec_string` gives it from the real SPS.

### Output

Annex B (what RustDesk's `EncodedVideoFrame` carries for H.264) or AVCC (4-byte lengths). Every
keyframe leaves with SPS+PPS in front: MFTs differ on whether they repeat them, so the packetiser
caches the sets (from the stream or the output type's `MF_MT_MPEG_SEQUENCE_HEADER`) and prepends them
when missing. For AVCC, `ParamSets::avcc_record()` builds the `description` for
`VideoDecoder.configure`. For Annex B, WebCodecs needs `avc: { format: "annexb" }` in the config
(Chrome supports it; Safari and Firefox are still to be checked).

## Sync and async MFTs

Hardware MFTs are normally **async** (`MF_TRANSFORM_ASYNC = 1`, per Microsoft's MFT documentation; seen on Quick Sync): they must be unlocked with
`MF_TRANSFORM_ASYNC_UNLOCK`, they refuse `ProcessInput` unless an `METransformNeedInput` event was
delivered (unverified estimate for specific vendors), and they hand output over only after `METransformHaveOutput`. `MfEncoder` keeps a
`need_input` credit counter and the times of the frames in flight and pumps events through
`IMFMediaEventGenerator`. After each input it waits for that frame's own output, so a healthy encoder adds its encode time and
not a frame of delay. An encoder that keeps a frame back is recognised after three waits in vain and no longer waited for; the host
then feeds a still picture again until it is out.
Every wait is bounded (500 ms to start, 50 ms per frame, both unverified guesses): a missing request for input is an
`encode` error, an output that never arrives marks the outstanding frames dropped (counted in
`Flow::dropped`), and `flush` stops waiting for DrainComplete after the bound. The logic is in
`flow.rs` and is tested against a scripted fake driver. The software MFT is sync: `ProcessInput`, then `ProcessOutput` until
`MF_E_TRANSFORM_NEED_MORE_INPUT`.

## Expected latency (estimates; measured so far: Quick Sync at 1280x720, about 6 ms a frame)

| Path | Encode time per frame, 1080p | Pipeline delay |
| --- | --- | --- |
| Quick Sync / NVENC / AMF hardware | 2-8 ms | about 1 frame (33 ms at 30 fps) |
| MS software MFT, low-latency slice mode, 4 cores | 10-30 ms, 20-50 percent of the CPU | about 1 frame |

Dominated by capture, the copy into the MFT (system-memory NV12 here, no GPU texture path yet) and
the network. A zero-copy path (D3D11 texture in, `MFCreateDXGISurfaceBuffer`) is the later
optimisation; RustDesk's seam hands over CPU YUV today, so the first version matches it.

## Known driver quirks and how the code treats them

- **Async MFTs** (above): unlock, event loop, never call `ProcessOutput` without a `HaveOutput` (the rule is from Microsoft's documentation).
- **`MF_E_NOTACCEPTING` on `ProcessInput`** (sync MFTs): drain output, retry once (documented behaviour; not seen on a real MFT). `S_OK` with no sample counts as "needs input" and a drain is capped at 64 steps, so a misbehaving MFT cannot spin the thread.
- **`MF_E_TRANSFORM_STREAM_CHANGE`**: some encoders announce a changed output type after the first
  IDR; the code re-reads `GetOutputAvailableType(0, 0)`, sets it and re-seeds parameter sets.
- **Hardware MFT without a D3D11 manager**: some are reported to fail or misbehave without one
  (unverified estimate; the exact error is not known). The probe tries both ways.
- **Output sample ownership**: if the MFT does not provide samples the code allocates (`max(cbSize, 1 MiB)`);
  `MFT_OUTPUT_DATA_BUFFER` fields are taken out of `ManuallyDrop` so nothing leaks.
- **Missing SPS/PPS**: handled by the packetiser (above).
- **Runtime bitrate or force-keyframe refused**: reported (bitrate) or ignored (keyframe; the encoder's
  own IDR on stream start remains).
- Lifetime: Media Foundation is started once per process and shut down when the last encoder drops;
`ShutdownObject` is called on the vendor activate object when an MFT is abandoned or dropped.
`flush` drains and restarts the stream (the next frame is a keyframe).
- Device lost on a GPU reset or driver update: `encode` fails and `Stream` opens a new encoder, once.
- Resolution change: the host's video service restarts with the new size, as for every codec. Not handled: HDR or 10-bit.

## Session 0 and the SYSTEM service

The service runs as SYSTEM and starts `--server` in the **active console session**
(`run_exe_in_session`, `platform/windows.rs`), so capture and encode live in that user session with a
SYSTEM token, not in session 0 itself. That is expected to be the good case, a hardware MFT working there as for any process on that
desktop (seen with a user signed in; an unverified estimate for the logon screen, which is still the console session).

The risk (all of the following about session 0 is an unverified estimate) is any encode that ends up in the service process in **session 0** (session 0 isolation:
no interactive desktop, and on many drivers `D3D11CreateDevice(HARDWARE)` fails or yields a device on
no display adapter, so Quick Sync in particular might be missing, NVENC might still work: both unverified estimates, from general reports, not tests). It is also
unproven that vendor MFTs initialise for a SYSTEM token on a machine with no user logged in and the
GPU asleep. Unknowns, to settle on a PC (`docs/h264-on-the-pc.md`, step 2):

1. Does `--list` show hardware MFTs as SYSTEM in session 0? (unknown; likely varies by vendor)
2. Does `--backend hw` work as SYSTEM in the console session before and after logon?

**Fallback:** VP9 or AV1 from libvpx/libaom. The host logs the probe's line when it starts and `EncoderInfo` at each session, so a
fleet of kiosks tells us which path they got.

## In the host

`rustdesk/libs/scrap/src/common/h264.rs` implements RustDesk's `EncoderApi` over `Stream`, always compiled in (no cargo feature).

- **Offering it.** `--server` runs the probe at start in a child process (`mestra-remote.exe --check-h264`, same token and session),
  because a bad driver can crash what loads it. The host kills it after 25 s and carries on without H.264; the child shows no crash
  dialog and limits where DLLs load from as the host does, before anything is loaded (`child.rs`). Until it has passed, H.264 is not offered; when it passes, open sessions move to it.
- **Choosing it.** RustDesk's negotiation is unchanged: H.264 when every viewer decodes it and none of them outvotes it.
- **Stream.** NV12 in; Annex B `h264s` out, parameter sets on each key frame, times in ms, stock bitrates, constant rate, nominal 30
  fps with the capture loop setting the pace. Where the driver leaves them out, `sps.rs` adds to
  the SPS the colours (BT.601 matrix, 16-235; viewers read them only there) and, if the stream cannot reorder (Baseline, or POC type 2),
  `max_num_reorder_frames = 0`, without which some decoders hold frames back. The probe prints the result.
- **Failing.** An encoder that errors, gives nothing for 3 frames at the start or 15 later (rate control may
  skip a few) or ignores a key-frame request for 8 is replaced once. If that fails
  too, the video service restarts on VP9 or AV1 with the connections up, and H.264 is withdrawn for 5 minutes, then probed again at
  the next login; each further failure doubles the wait, to about 5 hours. After 3 replacements the next one ends H.264 in the same way,
  however far apart they were. A day without trouble clears both counts (`gate.rs`).
- **Sizes.** The probe tries 1280x720 only. A display whose size the encoder will not open for goes to VP9 alone and is tried again after
  5 minutes, then twice as long each time; the others keep H.264. Two sizes refused with no encoder opened in between is the driver,
  and H.264 is withdrawn as above.
- **Hanging.** The encoder has its own thread (`worker.rs`). A call that has not returned in 5 s (10 s to open) is given up on: the session
  moves to VP9 or AV1 with its connections, and the thread is left in the driver, as nothing can end it safely. While one is there no
  encoder is opened; after 3 in one host process, none is until the host restarts. Screen capture uses the same driver and is not covered.
- **Crashing.** `h264-history` in the state folder says that an encoder is open, in a session or in the probe, and how often the host or
  Windows went down with one open. It is flushed to the disk before the driver is touched; if it cannot be written, the driver is not
  touched. Each crash holds H.264 back twice as long, from 5 minutes, or from a day if the probe was open, to 7 days. 30 days without one
  clears the count, added up from start to start, at most 7 days for each, so that a wrong clock cannot clear it. A file that is damaged,
  or still cannot be read after ten tries, holds it back for a day (`history.rs`). Being told to stop, a sign-out, a restart of Windows and a kill do not count, by the
  exit code the service sees; a power cut does. The host, like the probe, crashes without an error box.
- **Key frames.** A viewer's refresh asks the running encoder for one instead of rebuilding it.
- **Still screens.** See `still.rs`: at most 10 repeats a second for 4 seconds, less once they add nothing, then silence.

## Patent and licence position

What we ship is an AGPL crate that calls `IMFTransform`. It holds **no H.264 implementation**: the encoding is done by the encoder that comes
with Windows or by the GPU vendor's driver. Windows N editions lack Media Foundation until the Media Feature Pack is installed; the host
then sends VP9 or AV1. H.265, and any encoder of our own (x264, OpenH264), are not part of this.

Source: Microsoft Learn, "H.264 Video Encoder" (learn.microsoft.com/en-us/windows/win32/medfound/h-264-video-encoder).
