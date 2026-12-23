// SPDX-License-Identifier: AGPL-3.0-only
//! The notice rules (`mestra_host::notice::BannerSink`, the code the Windows host runs) over the Linux launcher, on the fake screen:
//! the band must be in a captured picture before a session starts, and a session never goes on with its band out of the picture for
//! more than `BACK_WITHIN`. Time is given to `check`, so nothing here waits for a clock.

use mestra_host::notice::{BannerSink, Notice, NoticeMode, NoticeSink, Who, BACK_WITHIN};
use mestra_remote_linux::fake::FakeScreen;
use mestra_remote_linux::frame::{Clock, Hub};
use mestra_remote_linux::launcher::LinuxLauncher;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SESSION: [u8; 16] = [7; 16];

fn notice() -> Notice {
    Notice { mode: NoticeMode::Always, controlling: true, started: Instant::now(), lasts: 600, stays: 660, who: Who { name: "Ada".into(), org: "Acme".into(), note: String::new() } }
}

struct Rig {
    screen: Arc<FakeScreen>,
    hub: Arc<Hub>,
    sink: BannerSink<LinuxLauncher>,
    n: std::sync::atomic::AtomicU64,
}

impl Rig {
    fn new() -> Self {
        Self::with_hub(Arc::new(Hub::default()))
    }

    fn with_hub(hub: Arc<Hub>) -> Self {
        let screen = FakeScreen::new(640, 360);
        hub.publish(640, 360, 640 * 4, screen.compose(0));
        let sink = BannerSink::new(LinuxLauncher::new(screen.clone(), hub.clone(), (640, 360)));
        Self { screen, hub, sink, n: 0.into() }
    }

    /// The compositor draws a picture of the screen as it is.
    fn snap(&self) {
        let n = self.n.fetch_add(1, Ordering::SeqCst) + 1;
        self.hub.publish(640, 360, 640 * 4, self.screen.compose(n));
    }

    /// Runs `f`, which waits for pictures, while pictures are taken.
    fn with_pictures<T>(&self, f: impl FnOnce() -> T) -> T {
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::SeqCst) {
                    self.snap();
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            let r = f();
            done.store(true, Ordering::SeqCst);
            r
        })
    }

    fn start(&self) -> bool {
        self.with_pictures(|| self.sink.session_started(SESSION, notice()))
    }
}

#[test]
fn a_session_starts_once_its_band_is_in_a_picture_and_not_before() {
    let r = Rig::new();
    assert!(r.start());
    assert_eq!(r.screen.band_ids().len(), 1);
    r.snap();
    let c = r.sink.check(Instant::now());
    assert!(c.end.is_empty() && c.restart.is_empty() && c.pressed.is_empty(), "nothing to say of a band that is there");
}

#[test]
fn no_overlay_means_no_session() {
    let r = Rig::new();
    r.screen.no_overlay.store(true, Ordering::SeqCst);
    assert!(!r.start());
    assert!(r.screen.band_ids().is_empty());
}

#[test]
fn a_band_that_is_never_in_the_picture_is_taken_down_and_refused() {
    let r = Rig::new();
    // Something is always over it: the compositor has it, the picture never does.
    let stop = AtomicBool::new(false);
    let ok = std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                r.screen.cover_all(true);
            }
        });
        let ok = r.with_pictures(|| r.sink.session_started(SESSION, notice()));
        stop.store(true, Ordering::SeqCst);
        ok
    });
    assert!(!ok, "a band nobody can see does not start a session");
    assert!(r.screen.band_ids().is_empty(), "and nothing is left on the screen");
}

#[test]
fn a_covered_band_is_put_back_and_a_band_that_stays_covered_ends_the_session() {
    let r = Rig::new();
    assert!(r.start());
    let t0 = Instant::now();
    // Covered once: the sink raises it, and it is back.
    r.screen.cover_all(true);
    r.snap();
    let c = r.sink.check(t0);
    assert!(c.end.is_empty());
    r.snap();
    let c = r.sink.check(t0 + Duration::from_millis(300));
    assert!(c.end.is_empty() && c.restart.is_empty(), "raised, and back in the picture");
    // Covered for good: the session ends after BACK_WITHIN.
    r.screen.stuck_cover.store(true, Ordering::SeqCst);
    r.screen.cover_all(true);
    let mut ended = false;
    for i in 0..30 {
        r.snap();
        let c = r.sink.check(t0 + Duration::from_secs(1) + Duration::from_millis(250 * i));
        if c.end.iter().any(|(id, _)| *id == SESSION) {
            ended = true;
            assert!(250 * i >= BACK_WITHIN.as_millis() as u64 - 250, "not before it has been out of the picture for {BACK_WITHIN:?}");
            break;
        }
    }
    assert!(ended, "a band that stays covered ends the session");
}

#[test]
fn a_band_the_compositor_drops_is_put_up_again() {
    let r = Rig::new();
    assert!(r.start());
    let id = r.screen.band_ids()[0];
    r.screen.kill(id);
    r.snap();
    let c = r.sink.check(Instant::now());
    assert_eq!(c.restart, vec![SESSION]);
    r.with_pictures(|| r.sink.restart(SESSION));
    assert_eq!(r.screen.band_ids().len(), 1);
    r.snap();
    let c = r.sink.check(Instant::now() + Duration::from_millis(300));
    assert!(c.end.is_empty() && c.restart.is_empty());
}

#[test]
fn what_mestra_says_of_the_session_is_drawn_and_seen_and_the_end_is_said() {
    let r = Rig::new();
    assert!(r.start());
    let before = r.screen.compose(0);
    r.with_pictures(|| r.sink.describe(SESSION, Who { name: "Grace Hopper".into(), org: "Navy".into(), note: "fixing the playlist".into() }, 300));
    r.snap();
    assert_ne!(before, r.screen.compose(0), "the band's words changed");
    assert!(r.sink.check(Instant::now()).end.is_empty(), "and the new band is the one that is looked for");
    r.sink.session_ended(SESSION);
    r.snap();
    // The ended band stays for a few seconds, then goes with the sink's own clock.
    assert_eq!(r.screen.band_ids().len(), 1);
    let _ = r.sink.check(Instant::now() + Duration::from_secs(10));
    assert!(r.screen.band_ids().is_empty(), "the ended band is gone after its few seconds");
}

/// A still screen: the capture takes a picture only every two seconds (eight checks) unless it is asked for one, which is what
/// `copy_with_damage` does with nothing changing. A band that is covered for good must still end the session, on the time the check is
/// given (no sleeps).
#[test]
fn a_band_covered_for_good_on_a_still_screen_ends_the_session() {
    let r = Rig::new();
    assert!(r.start());
    let t0 = Instant::now();
    r.screen.stuck_cover.store(true, Ordering::SeqCst);
    r.screen.cover_all(true); // nothing on the screen changes after this, as far as a damage-driven capture can tell
    let mut ended_at = None;
    for i in 0..60u64 {
        if r.hub.take_fresh() || i % 8 == 0 {
            r.snap();
        }
        let c = r.sink.check(t0 + Duration::from_millis(250 * i));
        if c.end.iter().any(|(id, _)| *id == SESSION) {
            ended_at = Some(i);
            break;
        }
    }
    let i = ended_at.expect("a band that is covered for good ends the session, however rarely the screen changes");
    assert!(i <= 10, "ended at check {i}: about BACK_WITHIN (two seconds, eight checks) after the first picture without the band");
}

/// Nothing may be taken for evidence that the capture has not produced since the band changed: while no newer picture exists, the last look
/// stands, whether that was Shown or Hidden.
#[test]
fn with_no_newer_picture_the_last_look_stands() {
    let r = Rig::new();
    assert!(r.start());
    r.snap();
    r.screen.stuck_cover.store(true, Ordering::SeqCst);
    r.screen.cover_all(true);
    r.snap();
    let t0 = Instant::now();
    let _ = r.sink.check(t0); // Hidden, from the picture that shows no band
    assert!(r.hub.take_fresh(), "a band that is not in the picture asks for another");
    // No picture comes. Looking again and again must not turn it back into Shown.
    for i in 1..=10 {
        let c = r.sink.check(t0 + Duration::from_millis(300 * i));
        if !c.end.is_empty() {
            return;
        }
    }
    panic!("a band last seen hidden, with no newer picture, was taken for shown");
}

/// A clock the test moves.
struct Manual(std::sync::Mutex<Instant>);
impl Clock for Manual {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

/// The capture stops (an output that is off, a compositor that does not answer): the last picture, which shows the band, is believed for
/// a while and then is not. A picture is asked for as soon as the latest is older than the capture's own interval.
#[test]
fn a_picture_that_is_too_old_is_no_evidence_of_the_band() {
    let clock = Arc::new(Manual(std::sync::Mutex::new(Instant::now())));
    let r = Rig::with_hub(Arc::new(Hub::with_clock(clock.clone())));
    assert!(r.start());
    r.snap();
    let advance = |ms: u64| *clock.0.lock().unwrap() += Duration::from_millis(ms);
    let _ = r.hub.take_fresh();
    let t0 = Instant::now();
    advance(1000);
    r.sink.check(t0);
    assert!(!r.hub.take_fresh(), "a picture a second old is as often as a capture takes one: nothing asked");
    advance(1500); // 2.5 s old
    let c = r.sink.check(t0 + Duration::from_millis(300));
    assert!(c.end.is_empty());
    assert!(r.hub.take_fresh(), "older than the capture's interval: a picture is asked for");
    // 3.5 s old, no picture came: not evidence any more. The session ends once that has lasted BACK_WITHIN.
    advance(1000);
    let mut ended = false;
    for i in 0..12 {
        advance(250);
        if r.sink.check(t0 + Duration::from_millis(600 + 250 * i)).end.iter().any(|(id, _)| *id == SESSION) {
            ended = true;
            break;
        }
    }
    assert!(ended, "with the capture stopped, the session ends");
}

/// A band whose words have just changed is looked for in a picture taken after the change, which is asked for.
#[test]
fn new_words_on_the_band_ask_for_a_picture() {
    let r = Rig::new();
    assert!(r.start());
    let _ = r.hub.take_fresh();
    r.sink.describe(SESSION, Who { name: "Grace".into(), org: String::new(), note: String::new() }, 300);
    assert!(r.hub.take_fresh());
}

/// The time on the band moves on with the session, and neither picture of the change is taken for a band that is not there.
#[test]
fn the_time_on_the_band_moves_on() {
    let clock = Arc::new(Manual(std::sync::Mutex::new(Instant::now())));
    let r = Rig::with_hub(Arc::new(Hub::with_clock(clock.clone())));
    assert!(r.start());
    let first = r.screen.compose(0);
    let t0 = Instant::now();
    *clock.0.lock().unwrap() += Duration::from_secs(61);
    r.hub.publish(640, 360, 640 * 4, first.clone()); // taken before the new words are drawn
    let look = |ms: u64| {
        let c = r.sink.check(t0 + Duration::from_millis(ms));
        assert!(c.end.is_empty() && c.restart.is_empty());
    };
    look(300);
    assert_ne!(first, r.screen.compose(0), "a minute on, the band says so");
    assert!(r.hub.take_fresh(), "and is looked for in a new picture");
    r.snap();
    for i in 2..14 {
        look(300 * i);
    }
}

/// Two sessions on a narrow screen: the bands lie in one place, and the words of the newer one are not the older session's band going missing.
#[test]
fn a_session_under_the_band_of_another_goes_on() {
    let screen = FakeScreen::new(768, 1366);
    let hub = Arc::new(Hub::default());
    let handle = screen.run(hub.clone(), 60);
    let sink = BannerSink::new(LinuxLauncher::new(screen.clone(), hub.clone(), (768, 1366)));
    let who = |name: &str, org: &str| Notice { who: Who { name: name.into(), org: org.into(), note: "Call the front desk about this".into() }, ..notice() };
    assert!(sink.session_started(SESSION, who("Bartholomew Featherstone", "Northern Operations")));
    assert!(sink.session_started([8; 16], who("Al", "")));
    let seq = hub.seq();
    hub.wait_newer(seq + 1, Duration::from_secs(5)).expect("a picture of both");
    let t0 = Instant::now();
    for i in 0..12 {
        let c = sink.check(t0 + Duration::from_millis(300 * i));
        assert!(c.end.is_empty(), "ended at check {i}");
    }
    screen.stop();
    handle.join().unwrap();
}
