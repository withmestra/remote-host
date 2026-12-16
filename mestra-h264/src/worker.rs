// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! An encoder on a thread of its own, so that a call which never returns from the driver costs the caller a bounded wait and not
//! its thread. The caller then gets [`Error::Stuck`] and goes on with another codec, in the same process and with the viewers still
//! connected; the thread and its encoder are left behind, since nothing can safely end them, and [`stuck`] is true until the
//! driver lets go, or for good once that has happened [`MAX_LEFT`] times.

use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{Encoder, EncoderConfig, Error, Frame, Packet};

/// Far beyond any wait of our own (`flow.rs`) and the 2 s after which Windows resets a hung GPU.
const CALL_LIMIT: Duration = Duration::from_secs(5);
/// Opening loads the driver, which may be slow the first time.
const OPEN_LIMIT: Duration = Duration::from_secs(10);

/// Threads this process may leave behind before it opens no more encoders, even if the driver let go of them.
pub const MAX_LEFT: u32 = 3;

static LEFT: Left = Left::new();

/// No encoder may be opened: one is still inside a call that was given up on, or it has happened too often.
pub fn stuck() -> bool {
    LEFT.stuck()
}

/// The threads left behind, and how many there ever were.
struct Left(Mutex<(Vec<JoinHandle<()>>, u32)>);

impl Left {
    const fn new() -> Self {
        Self(Mutex::new((Vec::new(), 0)))
    }

    fn stuck(&self) -> bool {
        self.still_there() > 0 || self.0.lock().unwrap().1 >= MAX_LEFT
    }

    fn still_there(&self) -> usize {
        let mut left = self.0.lock().unwrap();
        left.0.retain(|t| !t.is_finished());
        left.0.len()
    }

    fn add(&self, thread: Option<JoinHandle<()>>) {
        let mut left = self.0.lock().unwrap();
        left.1 = left.1.saturating_add(1);
        left.0.extend(thread);
    }
}

type Job = Box<dyn FnOnce(&mut dyn Encoder) + Send>;

pub struct Worker {
    /// `None` once the encoder is closing or given up on.
    jobs: Option<Sender<Job>>,
    /// Never sent to: it closes when the encoder has been dropped.
    closed: Receiver<()>,
    thread: Option<JoinHandle<()>>,
    limit: Duration,
    left: &'static Left,
    /// Goes with the next frame, so that asking never waits.
    want_key: bool,
    pending: u32,
    /// The frame's copy, reused. It cannot be lent: the thread may keep it for ever.
    copy: Vec<u8>,
}

impl Worker {
    /// `guard` is dropped after the encoder, whenever that is.
    pub fn open<E: Encoder>(guard: impl Send + 'static, open: impl FnOnce() -> Result<E, Error> + Send + 'static) -> Result<Self, Error> {
        // Another display's service may have asked before H.264 was withdrawn.
        if stuck() {
            return Err(Error::Stuck("another encoder is, or has been too often".into()));
        }
        Self::with_limits(&LEFT, OPEN_LIMIT, CALL_LIMIT, guard, open)
    }

    fn with_limits<E: Encoder>(
        left: &'static Left,
        open_limit: Duration,
        limit: Duration,
        guard: impl Send + 'static,
        open: impl FnOnce() -> Result<E, Error> + Send + 'static,
    ) -> Result<Self, Error> {
        let (jobs, todo) = channel::<Job>();
        let (opened_tx, opened) = channel();
        let (closed_tx, closed) = channel();
        let run = move || {
            let _closed = closed_tx; // dropped last
            let _guard = guard;
            match open() {
                Ok(mut encoder) => {
                    opened_tx.send(Ok(())).ok();
                    for job in todo {
                        job(&mut encoder);
                    }
                }
                Err(e) => {
                    opened_tx.send(Err(e)).ok();
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("h264".into())
            .spawn(run)
            .map_err(|e| Error::Unavailable(format!("no thread for the encoder: {e}")))?;
        let mut worker =
            Self { jobs: Some(jobs), closed, thread: Some(thread), limit, left, want_key: false, pending: 0, copy: Vec::new() };
        match opened.recv_timeout(open_limit) {
            Ok(result) => result.map(|()| worker),
            Err(_) => Err(worker.give_up("opening")),
        }
    }

    fn ask<T: Send + 'static>(&mut self, what: &str, f: impl FnOnce(&mut dyn Encoder) -> T + Send + 'static) -> Result<T, Error> {
        let (tx, rx) = channel();
        let Some(jobs) = &self.jobs else { return Err(Error::Stuck("it was given up on".into())) };
        let sent = jobs.send(Box::new(move |encoder| {
            tx.send(f(encoder)).ok();
        }));
        match sent.map_or(Err(RecvTimeoutError::Disconnected), |()| rx.recv_timeout(self.limit)) {
            Ok(answer) => Ok(answer),
            Err(RecvTimeoutError::Timeout) => Err(self.give_up(what)),
            Err(RecvTimeoutError::Disconnected) => Err(Error::Encode("the encoder's thread has ended".into())),
        }
    }

    fn give_up(&mut self, what: &str) -> Error {
        self.jobs = None; // if it ever comes back, it closes the encoder and ends
        self.left.add(self.thread.take());
        Error::Stuck(format!("{what} did not return"))
    }
}

impl Encoder for Worker {
    fn new(_: EncoderConfig) -> Result<Self, Error> {
        Err(Error::Unavailable("use Worker::open".into()))
    }

    fn encode(&mut self, frame: &Frame) -> Result<Vec<Packet>, Error> {
        let mut data = std::mem::take(&mut self.copy);
        data.clear();
        data.extend_from_slice(frame.data);
        let (stride, pts_us, key) = (frame.stride, frame.pts_us, std::mem::take(&mut self.want_key));
        let (result, pending, data) = self.ask("encoding", move |encoder| {
            if key {
                encoder.request_keyframe();
            }
            let result = encoder.encode(&Frame { data: &data, stride, pts_us });
            (result, encoder.pending(), data)
        })?;
        self.copy = data;
        self.pending = pending;
        result
    }

    fn request_keyframe(&mut self) {
        self.want_key = true;
    }

    fn set_bitrate(&mut self, kbps: u32) -> Result<(), Error> {
        self.ask("setting the bitrate", move |encoder| encoder.set_bitrate(kbps))?
    }

    fn pending(&self) -> u32 {
        self.pending
    }

    fn flush(&mut self) -> Result<Vec<Packet>, Error> {
        self.pending = 0;
        self.ask("draining", |encoder| encoder.flush())?
    }
}

/// Waits, within the limit, until the encoder is closed: its successor may need what it holds.
impl Drop for Worker {
    fn drop(&mut self) {
        if self.jobs.take().is_some() && self.closed.recv_timeout(self.limit) == Err(RecvTimeoutError::Timeout) {
            self.give_up("closing");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeEncoder;
    use std::sync::{Arc, Weak};

    const NEVER: Duration = Duration::from_secs(3600);
    const SOON: Duration = Duration::from_millis(20);

    fn cfg() -> EncoderConfig {
        EncoderConfig { width: 64, height: 64, gop_frames: 0, ..Default::default() }
    }

    /// Blocks in the named call until the test lets go of the other end.
    struct Wedged(&'static str, Receiver<()>);

    impl Wedged {
        fn at(&self, call: &str) {
            if self.0 == call {
                self.1.recv().ok();
            }
        }
    }

    impl Encoder for Wedged {
        fn new(_: EncoderConfig) -> Result<Self, Error> {
            unreachable!()
        }
        fn encode(&mut self, _: &Frame) -> Result<Vec<Packet>, Error> {
            self.at("encode");
            Ok(Vec::new())
        }
        fn request_keyframe(&mut self) {}
        fn set_bitrate(&mut self, _: u32) -> Result<(), Error> {
            self.at("bitrate");
            Ok(())
        }
        fn flush(&mut self) -> Result<Vec<Packet>, Error> {
            Ok(Vec::new())
        }
    }

    impl Drop for Wedged {
        fn drop(&mut self) {
            self.at("close");
        }
    }

    fn wait_until(done: impl Fn() -> bool) {
        while !done() {
            std::thread::yield_now();
        }
    }

    #[test]
    fn it_encodes_as_the_encoder_does_and_closes_before_drop_returns() {
        let guard = Arc::new(());
        let held: Weak<()> = Arc::downgrade(&guard);
        let mut w = Worker::with_limits(&LEFT, NEVER, NEVER, guard, || FakeEncoder::new(cfg())).unwrap();
        let pic = vec![0; cfg().frame_len()];
        let key = |w: &mut Worker, pts_us| w.encode(&Frame { data: &pic, stride: 0, pts_us }).unwrap()[0].key;
        assert!(key(&mut w, 0) && !key(&mut w, 1));
        w.request_keyframe();
        assert!(key(&mut w, 2) && !key(&mut w, 3));
        assert!(w.set_bitrate(900).is_ok() && w.set_bitrate(0).is_err());
        assert!(matches!(w.encode(&Frame { data: &[0], stride: 0, pts_us: 4 }), Err(Error::Frame(_))));
        assert!(held.upgrade().is_some());
        drop(w);
        assert!(held.upgrade().is_none());
        let refused = Worker::with_limits(&LEFT, NEVER, NEVER, (), || Err::<FakeEncoder, _>(Error::Unavailable("none".into())));
        assert!(matches!(refused, Err(Error::Unavailable(_))));
    }

    #[test]
    fn a_call_that_never_returns_is_left_behind_until_it_does() {
        static LEFT: Left = Left::new();
        for (n, call) in ["open", "encode", "bitrate", "close"].into_iter().enumerate() {
            let (release, gate) = channel();
            let guard = Arc::new(());
            let held = Arc::downgrade(&guard);
            // Only the call that blocks has the short limit, so no other can miss it.
            let open = move || {
                let encoder = Wedged(call, gate);
                encoder.at("open");
                Ok(encoder)
            };
            match Worker::with_limits(&LEFT, if call == "open" { SOON } else { NEVER }, SOON, guard, open) {
                Err(e) => assert!(call == "open" && matches!(e, Error::Stuck(_))),
                Ok(mut w) => {
                    let result = match call {
                        "encode" => w.encode(&Frame { data: &[], stride: 0, pts_us: 0 }).map(|_| ()),
                        "bitrate" => w.set_bitrate(1),
                        _ => Ok(()),
                    };
                    assert_eq!(matches!(result, Err(Error::Stuck(_))), call != "close");
                    if call != "close" {
                        assert!(matches!(w.set_bitrate(1), Err(Error::Stuck(_))), "and at once from then on");
                    }
                }
            }
            assert!(LEFT.stuck() && LEFT.still_there() == 1 && held.upgrade().is_some(), "{call}");
            drop(release);
            wait_until(|| LEFT.still_there() == 0);
            assert!(held.upgrade().is_none());
            assert_eq!(LEFT.stuck(), n as u32 + 1 >= MAX_LEFT, "let go, and forgiven only so often");
        }
    }
}
