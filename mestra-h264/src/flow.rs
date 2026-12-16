// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! The sync and async MFT driving logic, kept free of Media Foundation types so it can be
//! tested with a scripted fake. `mft.rs` implements [`Driver`] on the real transform.
//!
//! Rules that matter (from the review of the first version):
//! - nothing waits without a bound: `next_event(wait_ms)` returns `None` on timeout;
//! - `encode` waits for the frame it was just given, so a healthy encoder adds its encode time and not a whole frame of delay;
//! - outputs are matched to inputs by sample time, so a frame the encoder skips is known to be gone as soon as a later one comes;
//! - a `ProcessOutput` that succeeds with no sample counts as "needs input", never "call again";
//! - a drain that keeps producing is capped.

use std::collections::VecDeque;

use crate::{Error, Packet};

/// Frames the encoder may hold; more than this after a bounded wait and they count as dropped.
pub const MAX_IN_FLIGHT: u32 = 2;
/// Longest wait for an async MFT to ask for input, for its DrainComplete, or for the output of a new stream's first frame
/// (the driver starts up in it).
pub const START_WAIT_MS: u32 = 500;
/// Longest wait for the output of the frame just fed in, and so the cost of one the encoder skips. The probe refuses encoders
/// that need more than 33 ms; a frame that takes longer than this now and then comes out with the next one.
pub const OUTPUT_WAIT_MS: u32 = 50;
/// After this many waits in a row with no output the encoder is one that keeps a frame back: stop waiting for that one.
pub const LATE_LIMIT: u32 = 3;
/// Every so many frames an encoder that kept one back is waited for again: it may only have been slow for a while.
pub const RECHECK_HOLD: u32 = 300;
/// Given-up frames still remembered, in case they come after all.
const MAX_LOST: usize = 8;
/// Most `ProcessOutput` calls in one drain; no real encoder yields this many for one input.
pub const MAX_DRAIN_STEPS: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ev {
    NeedInput,
    HaveOutput,
    DrainComplete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    /// A sample was appended to the output.
    Produced,
    /// S_OK with no sample (seen during stream changes on some drivers).
    Empty,
    NeedInput,
    /// Output type renegotiated; call again.
    Renegotiated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputResult {
    Accepted,
    /// `MF_E_NOTACCEPTING`: drain output, then retry once.
    NotAccepting,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Flow {
    pub need_input: u32,
    /// Times (µs) of the frames fed in and not yet come out. The first `lost` of them were given up on.
    sent: VecDeque<i64>,
    lost: usize,
    /// Frames given up on after a bounded wait (the encoder skipped or merged them).
    pub dropped: u32,
    pub drained: bool,
    /// Frames this encoder is known to keep back (0 for a low-latency one), not waited for.
    pub hold: u32,
    late: u32,
    since_hold: u32,
    /// Output has been seen: the driver is running.
    warm: bool,
}

impl Flow {
    /// Frames the encoder still owes.
    pub fn in_flight(&self) -> u32 {
        (self.sent.len() - self.lost) as u32
    }

    fn fed(&mut self, pts_us: i64) {
        self.sent.push_back(pts_us);
    }

    /// A frame came out. Nothing is reordered, so every older one has either come or never will. The nearest time is taken, as
    /// a driver may round them; one that makes them up gets the oldest frame or the newest, and neither can block.
    fn came(&mut self, pts_us: i64) {
        self.warm = true;
        let nearest = self.sent.iter().enumerate().min_by_key(|(_, t)| t.abs_diff(pts_us)).map(|(i, _)| i);
        let Some(i) = nearest else { return };
        self.sent.drain(..=i);
        self.lost = self.lost.saturating_sub(i + 1);
        // It keeps back no more than it does now.
        self.hold = self.hold.min(self.in_flight());
        if self.in_flight() == 0 {
            self.late = 0;
        }
    }

    fn give_up(&mut self) {
        self.dropped += self.in_flight();
        self.late = 0;
        let extra = self.sent.len().saturating_sub(MAX_LOST);
        self.sent.drain(..extra);
        self.lost = self.sent.len();
    }

    /// After a drain the encoder has nothing.
    pub fn clear(&mut self) {
        self.sent.clear();
        self.lost = 0;
    }
}

pub trait Driver {
    type Input;
    fn flow(&mut self) -> &mut Flow;
    /// Next async event, waiting at most `wait_ms` (0 polls). `None` = nothing.
    fn next_event(&mut self, wait_ms: u32) -> Result<Option<Ev>, Error>;
    fn input(&mut self, i: &Self::Input) -> Result<InputResult, Error>;
    fn output(&mut self, out: &mut Vec<Packet>) -> Result<Out, Error>;
}

fn note_out<D: Driver>(d: &mut D, r: Out, out: &[Packet]) {
    if let (Out::Produced, Some(p)) = (r, out.last()) {
        d.flow().came(p.pts_us);
    }
}

/// Handle events until none are left. The first read may wait. Returns whether any event arrived.
pub fn pump<D: Driver>(d: &mut D, out: &mut Vec<Packet>, wait_ms: u32) -> Result<bool, Error> {
    let mut any = false;
    let mut first = wait_ms;
    loop {
        let ev = d.next_event(first)?;
        first = 0;
        let Some(ev) = ev else { return Ok(any) };
        any = true;
        match ev {
            Ev::NeedInput => d.flow().need_input += 1,
            Ev::HaveOutput => {
                let r = d.output(out)?;
                note_out(d, r, out);
            }
            Ev::DrainComplete => {
                let f = d.flow();
                f.clear();
                f.drained = true;
                return Ok(true);
            }
        }
    }
}

/// `pts_us` is the input's sample time.
pub fn async_encode<D: Driver>(d: &mut D, input: &D::Input, pts_us: i64, out: &mut Vec<Packet>) -> Result<(), Error> {
    while d.flow().need_input == 0 {
        if !pump(d, out, START_WAIT_MS)? {
            return Err(Error::Encode("encoder stalled: no request for input".into()));
        }
    }
    if d.input(input)? == InputResult::NotAccepting {
        return Err(Error::Encode("async MFT refused input it asked for".into()));
    }
    {
        let f = d.flow();
        f.need_input -= 1;
        f.fed(pts_us);
    }
    pump(d, out, 0)?;
    let f = d.flow();
    f.since_hold = if f.hold == 0 { 0 } else { (f.since_hold + 1) % RECHECK_HOLD };
    let recheck = f.hold > 0 && f.since_hold == 0;
    // Bounded: each turn either sees an event or is a timeout, and timeouts end it.
    while d.flow().in_flight() > if recheck { 0 } else { d.flow().hold } {
        let wait = if d.flow().warm { OUTPUT_WAIT_MS } else { START_WAIT_MS };
        if pump(d, out, wait)? {
            continue;
        }
        let f = d.flow();
        f.late += 1;
        if f.in_flight() > MAX_IN_FLIGHT {
            f.give_up(); // nothing came back
        } else if f.late >= LATE_LIMIT {
            f.hold = f.in_flight();
        }
        break;
    }
    Ok(())
}

/// After the caller has sent the DRAIN command.
pub fn async_flush<D: Driver>(d: &mut D, out: &mut Vec<Packet>) -> Result<(), Error> {
    d.flow().drained = false;
    while !d.flow().drained {
        if !pump(d, out, START_WAIT_MS)? {
            break; // bounded: give up waiting for DrainComplete
        }
    }
    let f = d.flow();
    f.clear();
    f.need_input = 0;
    Ok(())
}

pub fn sync_drain<D: Driver>(d: &mut D, out: &mut Vec<Packet>) -> Result<(), Error> {
    for _ in 0..MAX_DRAIN_STEPS {
        let r = d.output(out)?;
        note_out(d, r, out);
        match r {
            Out::NeedInput | Out::Empty => return Ok(()),
            Out::Produced | Out::Renegotiated => {}
        }
    }
    Err(Error::Encode("MFT kept producing output without asking for input".into()))
}

pub fn sync_encode<D: Driver>(d: &mut D, input: &D::Input, pts_us: i64, out: &mut Vec<Packet>) -> Result<(), Error> {
    if d.input(input)? == InputResult::NotAccepting {
        sync_drain(d, out)?;
        if d.input(input)? == InputResult::NotAccepting {
            return Err(Error::Encode("MFT refuses input after draining".into()));
        }
    }
    d.flow().fed(pts_us);
    sync_drain(d, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Fake {
        /// inputs never answered
        skip: Vec<u32>,
        /// inputs whose output is due, oldest first
        owed: VecDeque<u32>,
        flow: Flow,
        events: VecDeque<Ev>,
        outs: VecDeque<Out>,
        inputs: Vec<u32>,
        refuse_first: bool,
        /// each Ev::NeedInput is queued automatically after an input (a healthy async MFT)
        auto_need: bool,
        auto_out: bool,
        waits: u32,
        /// the output of an input comes only with the input after it
        keeps_one: bool,
        /// the output arrives only once waited for (a normal async encoder)
        slow_out: u32,
    }

    impl Driver for Fake {
        type Input = u32;
        fn flow(&mut self) -> &mut Flow {
            &mut self.flow
        }
        fn next_event(&mut self, wait_ms: u32) -> Result<Option<Ev>, Error> {
            if wait_ms > 0 {
                self.waits += 1;
                if self.events.is_empty() && self.slow_out > 0 && !self.owed.is_empty() {
                    self.slow_out -= 1;
                    self.outs.push_back(Out::Produced);
                    return Ok(Some(Ev::HaveOutput));
                }
            }
            Ok(self.events.pop_front())
        }
        fn input(&mut self, i: &u32) -> Result<InputResult, Error> {
            if std::mem::take(&mut self.refuse_first) {
                return Ok(InputResult::NotAccepting);
            }
            self.inputs.push(*i);
            let skipped = self.skip.contains(i);
            if !skipped {
                self.owed.push_back(*i);
            }
            if self.keeps_one && self.inputs.len() > 1 {
                self.events.push_back(Ev::HaveOutput);
                self.outs.push_back(Out::Produced);
            }
            if self.auto_out && !skipped {
                self.events.push_back(Ev::HaveOutput);
                self.outs.push_back(Out::Produced);
            }
            if self.auto_need {
                self.events.push_back(Ev::NeedInput);
            }
            Ok(InputResult::Accepted)
        }
        fn output(&mut self, out: &mut Vec<Packet>) -> Result<Out, Error> {
            let r = self.outs.pop_front().unwrap_or(Out::NeedInput);
            if r == Out::Produced {
                out.push(Packet { data: vec![1], pts_us: self.owed.pop_front().map_or(0, time), key: false });
            }
            Ok(r)
        }
    }

    fn time(i: u32) -> i64 {
        i as i64 * 33_000
    }

    fn encode(d: &mut Fake, i: u32) -> Vec<Packet> {
        let mut out = Vec::new();
        async_encode(d, &i, time(i), &mut out).unwrap();
        out
    }

    /// Rate control skips a frame now and then. Each may cost the one wait that finds it out, and nothing after it.
    #[test]
    fn a_skipped_frame_costs_one_wait_and_no_delay() {
        for slow_out in [0, u32::MAX] {
            let auto_out = slow_out == 0;
            let mut d = Fake { auto_need: true, auto_out, slow_out, skip: vec![10, 11, 20, 30, 40], ..Default::default() };
            d.events.push_back(Ev::NeedInput);
            for i in 0..100 {
                let before = d.waits;
                let out = encode(&mut d, i);
                if d.skip.contains(&i) {
                    assert!(out.is_empty() && d.waits - before == 1, "{i}");
                    continue;
                }
                assert_eq!((out.len(), out[0].pts_us), (1, time(i)), "its own frame, at once");
                assert_eq!((d.flow.in_flight(), d.flow.hold), (0, 0), "nothing still owed after {i}");
                assert!(!auto_out || i == 0 || d.waits == before);
            }
        }
    }

    #[test]
    fn an_encoder_that_was_only_slow_is_waited_for_again() {
        let mut d = Fake { auto_need: true, keeps_one: true, ..Default::default() };
        d.events.push_back(Ev::NeedInput);
        for i in 0..10 {
            encode(&mut d, i);
        }
        assert_eq!(d.flow.hold, 1);
        (d.keeps_one, d.slow_out) = (false, u32::MAX);
        // Outputs now need a wait, and while one is not waited for it is fetched by the next encode.
        let n = (10..).take_while(|&i| encode(&mut d, i).last().map(|p| p.pts_us) != Some(time(i))).count();
        assert!(n <= RECHECK_HOLD as usize);
        assert_eq!((d.flow.hold, d.flow.in_flight()), (0, 0));
    }

    #[test]
    fn a_frame_given_up_on_that_comes_after_all_is_not_taken_for_a_newer_one() {
        let mut f = Flow::default();
        [1_000, 2_000, 3_000].map(|t| f.fed(t));
        f.give_up();
        assert_eq!((f.in_flight(), f.dropped), (0, 3));
        f.fed(4_000);
        f.came(3_000);
        assert_eq!(f.in_flight(), 1);
        f.came(3_999); // rounded by the driver
        assert_eq!(f.in_flight(), 0);
        f.came(4_000); // one too many
        assert_eq!(f.in_flight(), 0);
    }

    #[test]
    fn async_dropped_frames_never_hang() {
        let mut d = Fake { auto_need: true, ..Default::default() };
        d.events.push_back(Ev::NeedInput);
        for i in 0..20 {
            encode(&mut d, i); // no HaveOutput ever arrives
        }
        assert_eq!(d.inputs.len(), 20);
        assert!(d.flow.dropped > 0);
        assert!(d.flow.in_flight() <= MAX_IN_FLIGHT + 1);
        assert!(d.flow.sent.len() <= MAX_LOST + 3);
    }

    #[test]
    fn async_normal_flow_accounts_outputs() {
        let mut d = Fake { auto_need: true, auto_out: true, ..Default::default() };
        d.events.push_back(Ev::NeedInput);
        let mut out = Vec::new();
        for i in 0..5 {
            out.extend(encode(&mut d, i));
        }
        assert_eq!(out.len(), 5);
        assert_eq!(d.flow.in_flight(), 0);
        assert_eq!(d.flow.dropped, 0);
    }

    /// Without this wait the first encode of every session would come back empty, and the host reads that as a broken encoder.
    #[test]
    fn async_encode_returns_the_frame_it_was_given() {
        let mut d = Fake { auto_need: true, slow_out: 3, ..Default::default() };
        d.events.push_back(Ev::NeedInput);
        for i in 0..3 {
            assert_eq!((encode(&mut d, i).len(), d.flow.in_flight()), (1, 0));
        }
    }

    #[test]
    fn async_encoder_that_keeps_a_frame_stops_being_waited_for() {
        let mut d = Fake { auto_need: true, keeps_one: true, ..Default::default() };
        d.events.push_back(Ev::NeedInput);
        let mut out = Vec::new();
        for i in 0..20 {
            out.extend(encode(&mut d, i));
            assert_eq!(d.flow.in_flight(), 1); // the caller can see a frame is owed
        }
        assert_eq!((out.len(), d.flow.hold, d.flow.dropped, d.waits), (19, 1, 0, 1 + LATE_LIMIT)); // the 1 is for the first NeedInput
    }

    #[test]
    fn async_without_need_input_is_an_error_not_a_hang() {
        let mut d = Fake::default();
        let e = async_encode(&mut d, &0, 0, &mut Vec::new()).unwrap_err();
        assert!(e.to_string().contains("stalled"));
    }

    #[test]
    fn async_flush_ends_on_drain_complete_or_timeout() {
        let mut d = Fake::default();
        [1, 2, 3].map(|t| d.flow.fed(t));
        d.events.extend([Ev::HaveOutput, Ev::DrainComplete]);
        d.outs.push_back(Out::Produced);
        let mut out = Vec::new();
        async_flush(&mut d, &mut out).unwrap();
        assert_eq!((out.len(), d.flow.in_flight()), (1, 0));
        // no DrainComplete at all: returns after the bounded wait
        [4, 5].map(|t| d.flow.fed(t));
        async_flush(&mut d, &mut out).unwrap();
        assert_eq!(d.flow.in_flight(), 0);
    }

    #[test]
    fn sync_empty_sample_does_not_spin() {
        let mut d = Fake::default();
        d.outs.extend(std::iter::repeat(Out::Empty).take(1000));
        sync_encode(&mut d, &1, 1, &mut Vec::new()).unwrap();
        assert_eq!(d.outs.len(), 999); // one call, then stopped
    }

    #[test]
    fn sync_endless_output_is_capped() {
        let mut d = Fake::default();
        d.outs.extend(std::iter::repeat(Out::Produced).take(1000));
        assert!(sync_encode(&mut d, &1, 1, &mut Vec::new()).is_err());
        assert_eq!(d.outs.len(), 1000 - MAX_DRAIN_STEPS as usize);
    }

    #[test]
    fn sync_notaccepting_drains_and_retries_once() {
        let mut d = Fake { refuse_first: true, ..Default::default() };
        d.outs.extend([Out::Produced, Out::NeedInput]);
        let mut out = Vec::new();
        sync_encode(&mut d, &7, 7, &mut out).unwrap();
        assert_eq!(d.inputs, [7]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn sync_renegotiation_continues() {
        let mut d = Fake::default();
        d.outs.extend([Out::Renegotiated, Out::Produced, Out::NeedInput]);
        let mut out = Vec::new();
        sync_encode(&mut d, &1, 1, &mut out).unwrap();
        assert_eq!((out.len(), d.flow.in_flight()), (1, 0));
    }
}
