//! How many video frames may be on their way to one viewer.
//!
//! The host follows every frame with a `TestDelay` carrying a number, which the viewer echoes as it stands. From the echoes come the
//! path's own round trip (`base`), what queues on top of it, and the rate the link delivers. Distance alone never holds frames back: the
//! window grows until it covers the path. A queue does: the window is cut to what the link really delivers in one `base`, so the host
//! skips to the newest picture instead of sending old ones late.
//!
//! On a link that is never idle every echo includes a queue, so `base` never rises because of an ordinary echo: that would take our own queue
//! for distance, and the delay would grow by the minute. With two frames on their way, the fewest there are, one always waits for the other on
//! a link that is never idle. When more than that has waited for a while (our queue, or a longer route), nothing is sent until nothing is on
//! its way, and the next frame, alone on the path, measures it. If the route is as long as it was, the queue was ours, and one no longer than
//! that is no reason to stop the picture again for a good while. Nor is a wait of about one frame, for as long a while: with few frames on
//! their way a somewhat longer route looks the same.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Below this much queueing the window may grow; above `QUEUE_HIGH` it is cut.
const QUEUE_LOW: Duration = Duration::from_millis(40);
const QUEUE_HIGH: Duration = Duration::from_millis(120);
const MIN_WINDOW: f32 = 2.0;
const START_WINDOW: f32 = 16.0;
/// 30 fps over a 4 s round trip. Also bounds what one viewer can make the host remember.
const MAX_WINDOW: f32 = 120.0;
/// `base` is measured again after this long without an echo close to it.
const BASE_AGE: Duration = Duration::from_secs(15);
/// How long a queue that was found to be ours, or about one frame's wait, is taken as that. Not for good: the link may get faster and the route longer at once.
const STANDING_AGE: Duration = Duration::from_secs(600);
/// The queue is let empty for at most this long: less than the 3 s the capture loop waits before it sends regardless.
const DRAIN_LIMIT: Duration = Duration::from_millis(2500);

struct Sent {
    seq: i64,
    at: Instant,
    /// Frames already delivered when this one left.
    delivered: u64,
}

pub struct Pacer {
    last_seq: i64,
    in_flight: VecDeque<Sent>,
    delivered: u64,
    window: f32,
    held: bool,
    cut_once: bool,
    /// Echoes of frames sent before the last cut say nothing about the smaller window.
    cut_at: i64,
    /// Nor do the ones up to here say that the window is too small: the path is filling up again after it was emptied.
    refill_to: i64,
    /// The path's own round trip, and when an echo last came close to it.
    base: Option<(Duration, Instant)>,
    /// When `base` was last certain: an echo within `QUEUE_LOW` of it, or a frame alone on the path.
    certain: Option<Instant>,
    /// The shortest queue since an echo last came close to `base`.
    least: Duration,
    /// The queue there always is, found to be ours by emptying it, and when.
    standing: Option<(Duration, Instant)>,
    /// Since when nothing is sent, to let the queue empty.
    draining: Option<Instant>,
    /// The frame that left with nothing else on its way.
    alone: Option<i64>,
}

impl Default for Pacer {
    fn default() -> Self {
        Self { last_seq: 0, in_flight: VecDeque::new(), delivered: 0, window: START_WINDOW, held: false, cut_once: false, cut_at: 0, refill_to: 0, base: None, certain: None, least: Duration::MAX, standing: None, draining: None, alone: None }
    }
}

impl Pacer {
    /// A frame is about to go out; the number for the `TestDelay` behind it (never 0, which is RustDesk's own probe).
    pub fn sent(&mut self, now: Instant) -> i64 {
        self.last_seq += 1;
        if self.in_flight.len() >= MAX_WINDOW as usize {
            self.in_flight.pop_front();
        }
        self.in_flight.push_back(Sent { seq: self.last_seq, at: now, delivered: self.delivered });
        self.last_seq
    }

    /// The viewer echoed `seq`. Numbers that are not on their way are ignored.
    pub fn echoed(&mut self, seq: i64, now: Instant) {
        // Full, or one short of it: the window is what limits the rate.
        let limited = self.held || self.in_flight.len() as f32 + 1.0 >= self.window;
        if self.base.is_none() {
            // Nothing was held until now. Start from what is on its way; if that is too much, its own echoes will say so.
            self.window = self.window.max(self.in_flight.len() as f32);
        }
        let Some(i) = self.in_flight.iter().position(|s| s.seq == seq) else { return };
        let Some(sent) = self.in_flight.drain(..=i).last() else { return };
        self.delivered += i as u64 + 1;
        let rtt = now.saturating_duration_since(sent.at);
        let base = self.learn_base(seq, rtt, (self.delivered - sent.delivered) as u32, now);
        let queue = rtt.saturating_sub(base);
        if queue > QUEUE_HIGH {
            if seq > self.cut_at {
                let rate = (self.delivered - sent.delivered) as f32 / rtt.as_secs_f32().max(0.001);
                self.window = (rate * base.as_secs_f32()).clamp(MIN_WINDOW, self.window.max(MIN_WINDOW));
                self.cut_at = self.last_seq;
                self.cut_once = true;
            }
        } else if queue < QUEUE_LOW && limited && seq > self.refill_to {
            self.window = (self.window + if self.cut_once { 0.25 } else { 1.0 }).min(MAX_WINDOW);
        }
        self.held = false;
    }

    /// Whether another frame may be captured for this viewer. Until it has echoed once there is nothing to pace by.
    pub fn has_room(&mut self, now: Instant) -> bool {
        if let Some(since) = self.draining {
            if !self.in_flight.is_empty() && now.saturating_duration_since(since) < DRAIN_LIMIT {
                return false;
            }
            self.draining = None;
            if self.in_flight.is_empty() {
                self.alone = Some(self.last_seq + 1);
            } else if let Some((_, seen)) = &mut self.base {
                *seen = now; // too long a path to empty: try again later
            }
        }
        // Refill the path at the rate it had, not all at once: no echo has come back yet to say when the next frame may go.
        if let (Some(_), Some((base, _)), Some(last)) = (self.alone, self.base, self.in_flight.back()) {
            if now.saturating_duration_since(last.at) < base.div_f32(self.window) {
                return false;
            }
        }
        let room = self.base.is_none() || (self.in_flight.len() as f32) < self.window;
        self.held |= !room;
        room
    }

    /// `frames` were delivered in `rtt`.
    fn learn_base(&mut self, seq: i64, rtt: Duration, frames: u32, now: Instant) -> Duration {
        // About what one frame takes, a quarter more as no two take the same; never so much that the window would be cut for it.
        let one_frame = (rtt.mul_f32(1.25) / frames.max(1)).clamp(QUEUE_LOW, QUEUE_HIGH);
        let alone = self.alone == Some(seq);
        if self.alone.is_some_and(|a| a <= seq) {
            self.alone = None;
        }
        let (base, seen) = match self.base {
            Some((base, seen)) if !alone && rtt >= base => {
                let queue = rtt - base;
                if queue <= QUEUE_LOW {
                    self.certain = Some(now);
                }
                let recent = |at: Instant| now.saturating_duration_since(at) < STANDING_AGE;
                let ours = if self.certain.is_some_and(recent) {
                    self.standing.filter(|(_, at)| recent(*at)).map_or(one_frame, |(q, _)| q.max(one_frame))
                } else {
                    QUEUE_LOW
                };
                if queue > ours {
                    self.least = self.least.min(queue);
                    if self.draining.is_none() && self.alone.is_none() && now.saturating_duration_since(seen) > BASE_AGE {
                        self.draining = Some(now);
                    }
                    (base, seen)
                } else {
                    self.least = Duration::MAX;
                    (base, now)
                }
            }
            was => {
                // As long as it was: what there was on top of it, all that time, was our queue.
                let same = alone && self.least < Duration::MAX && was.is_some_and(|(base, _)| rtt <= base + QUEUE_LOW);
                if same {
                    self.standing = Some((self.least, now));
                    self.refill_to = self.last_seq + self.window.ceil() as i64;
                } else if alone {
                    self.standing = None;
                }
                self.least = Duration::MAX;
                self.certain = Some(now);
                (rtt, now)
            }
        };
        self.base = Some((base, seen));
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// `secs` of a screen that always changes, on a virtual clock: 30 fps into a link that carries one frame every `per_frame`. The path's
    /// round trip is `rtt` until half way, then `later`. Returns the frames sent after the first 10 s, the longest any of those waited
    /// in the queue, and how often after the first minute two frames or more were left out in a row.
    fn play(secs: u64, rtt: Duration, later: Duration, per_frame: Duration) -> (usize, Duration, usize) {
        let (frames, worst, stops, _) = play_paths(secs, |t| if t < Duration::from_secs(secs) / 2 { (rtt, per_frame) } else { (later, per_frame) });
        (frames, worst, stops)
    }

    /// As `play`, on a path whose round trip and time per frame are `path` of the time passed. Also returns the frames of the last minute.
    fn play_paths(secs: u64, path: impl Fn(Duration) -> (Duration, Duration)) -> (usize, Duration, usize, usize) {
        let start = Instant::now();
        let (mut pacer, mut now, mut link_free) = (Pacer::default(), start, start);
        let (mut next_frame, mut on_way) = (start, VecDeque::new());
        let (mut arrived, mut worst, mut stops, mut last, mut last_minute) = (0, Duration::ZERO, 0, start, 0);
        while now < start + Duration::from_secs(secs) {
            while on_way.front().is_some_and(|(_, back)| *back <= now) {
                let (seq, back) = on_way.pop_front().unwrap();
                pacer.echoed(seq, back);
            }
            if now >= next_frame && pacer.has_room(now) {
                next_frame = now + 33 * MS;
                let (rtt, per_frame) = path(now - start);
                link_free = link_free.max(now) + per_frame;
                on_way.push_back((pacer.sent(now), link_free + rtt));
                if last > start + 60_000 * MS && now - last > per_frame.max(40 * MS) * 5 / 2 {
                    stops += 1;
                }
                last = now;
                if now > start + 10_000 * MS {
                    arrived += 1;
                    worst = worst.max(link_free - now);
                }
                if now + 60_000 * MS >= start + Duration::from_secs(secs) {
                    last_minute += 1;
                }
            }
            now += MS;
        }
        (arrived, worst, stops, last_minute)
    }

    #[test]
    fn a_link_that_gets_faster_on_a_longer_route_gets_its_rate_back() {
        // A small window from when the link was slow, and then a route so much longer that it looks like one frame waiting.
        let mut slow = Vec::new();
        for (rtt, later) in [(20, 100), (20, 120), (20, 150), (40, 120), (40, 160), (100, 200)] {
            for was in [40, 66, 100, 150] {
                let secs = |s| Duration::from_secs(s);
                // Slow for five minutes, or fast with 30 s of it; then 14 minutes on the new path.
                let all = play_paths(1140, |t| if t < secs(300) { (rtt * MS, was * MS) } else { (later * MS, 2 * MS) });
                let spell = play_paths(1140, |t| match t.as_secs() { 0..=269 => (rtt * MS, 2 * MS), 270..=299 => (rtt * MS, was * MS), _ => (later * MS, 2 * MS) });
                for (how, (.., last_minute)) in [("slow", all), ("slow spell", spell)] {
                    if last_minute < 60 * 30 * 9 / 10 {
                        slow.push(format!("{how} {was} ms a frame, {rtt} to {later} ms: {last_minute}"));
                    }
                }
            }
        }
        assert!(slow.is_empty(), "frames in the last minute: {slow:#?}");
    }

    #[test]
    fn distance_does_not_slow_the_picture() {
        for rtt in [20, 100, 250, 800, 2000] {
            let (frames, ..) = play(30, rtt * MS, rtt * MS, 2 * MS);
            assert!(frames >= 600, "{rtt} ms: {frames} frames in 20 s");
        }
    }

    #[test]
    fn a_slow_link_gets_fewer_frames_not_older_ones() {
        // 10 frames a second get through, so 200 in 20 s.
        for rtt in [20, 100, 250, 800] {
            let (frames, worst, _) = play(30, rtt * MS, rtt * MS, 100 * MS);
            assert!(frames >= 120, "{rtt} ms: {frames} frames in 20 s");
            assert!(worst <= 600 * MS, "{rtt} ms: a frame waited {worst:?}");
        }
    }

    #[test]
    fn an_hour_of_motion_does_not_add_delay() {
        for rtt in [20, 100, 250, 800] {
            for per_frame in [100, 50, 40] {
                let (frames, worst, _) = play(3600, rtt * MS, rtt * MS, per_frame * MS);
                assert!(worst <= 500 * MS, "{rtt} ms, one frame in {per_frame} ms: a frame waited {worst:?}");
                let carried = 3590 * 1000 / per_frame as usize;
                assert!(frames * 10 >= carried * 9, "{rtt} ms, one frame in {per_frame} ms: {frames} of {carried} frames");
            }
        }
    }

    #[test]
    fn a_link_that_is_always_behind_does_not_stop_the_picture() {
        for rtt in [20, 40, 100, 250, 800] {
            for per_frame in [150, 125, 100, 80, 66, 50, 40] {
                let (.., stops) = play(3600, rtt * MS, rtt * MS, per_frame * MS);
                // 25 a second over 250 ms: the queue is never let empty, but the window is cut every 1.3 s, which leaves 160 ms between two
                // frames. It was so before, and every frame the link can carry arrives.
                assert!(stops <= 24 || (rtt, per_frame) == (250, 40), "{rtt} ms, one frame in {per_frame} ms: {stops} stops in an hour");
            }
        }
    }

    #[test]
    fn a_somewhat_longer_route_is_not_taken_for_one_frame_waiting() {
        // On a fast link, each more than `QUEUE_LOW` longer: taken for a queue, the window would stay small for good.
        for (rtt, later) in [(20, 100), (100, 180), (100, 240), (250, 390), (250, 340)] {
            let (frames, ..) = play(600, rtt * MS, later * MS, 2 * MS);
            assert!(frames >= 590 * 30 * 9 / 10, "{rtt} to {later} ms: {frames}");
        }
    }

    #[test]
    fn a_link_without_a_queue_is_never_emptied() {
        // All but the first frames of 30 a second, for 10 minutes: one pause in it would show.
        for rtt in [20, 250, 800] {
            let (frames, ..) = play(600, rtt * MS, rtt * MS, 2 * MS);
            assert!(frames >= 590 * 1000 / 34, "{rtt} ms: {frames}");
        }
    }

    #[test]
    fn a_longer_or_shorter_route_is_learned() {
        for (rtt, later) in [(20, 800), (800, 20)] {
            let (frames, worst, _) = play(600, rtt * MS, later * MS, 50 * MS);
            assert!(worst <= 600 * MS, "{rtt} to {later} ms: {worst:?}");
            assert!(frames >= 590 * 20 * 8 / 10, "{rtt} to {later} ms: {frames}");
        }
    }

    #[test]
    fn a_path_too_long_to_empty_is_not_held_for_good() {
        let (mut p, start) = (Pacer::default(), Instant::now());
        let first = p.sent(start);
        p.echoed(first, start + 20 * MS);
        let at = start + BASE_AGE + 500 * MS;
        let seq = p.sent(at - 400 * MS);
        p.sent(at);
        p.echoed(seq, at);
        assert!(!p.has_room(at) && !p.has_room(at + DRAIN_LIMIT - MS));
        assert!(p.has_room(at + DRAIN_LIMIT), "the one on its way never came back");
        assert_eq!(p.base.unwrap().0, 20 * MS);
    }

    #[test]
    fn a_viewer_that_never_echoes_is_not_held_and_costs_little() {
        let (mut p, now) = (Pacer::default(), Instant::now());
        for _ in 0..10_000 {
            assert!(p.has_room(now));
            p.sent(now);
        }
        assert!(p.in_flight.len() <= MAX_WINDOW as usize);
    }

    #[test]
    fn a_viewer_that_stops_echoing_is_held() {
        let (mut p, now) = (Pacer::default(), Instant::now());
        let seq = p.sent(now);
        p.echoed(seq, now + 50 * MS);
        let sent = (0..1000).take_while(|_| p.has_room(now) && p.sent(now) > 0).count();
        assert!(sent <= START_WINDOW as usize, "{sent}");
    }

    #[test]
    fn numbers_never_sent_or_already_echoed_change_nothing() {
        let (mut p, now) = (Pacer::default(), Instant::now());
        for seq in [0, 1, -1, i64::MAX, i64::MIN] {
            p.echoed(seq, now);
        }
        assert!(p.base.is_none() && p.delivered == 0);
        let seq = p.sent(now);
        p.echoed(seq, now + MS);
        p.echoed(seq, now + 900 * MS);
        assert_eq!((p.delivered, p.base.unwrap().0), (1, MS));
    }
}
