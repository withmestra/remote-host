// SPDX-License-Identifier: AGPL-3.0-only
//! The Wayland side against a real compositor: a headless cage, and a stand-in for the Player (a window of one colour). Linux only, and
//! skipped where `cage` is not installed. Linux only (a plain Debian machine, or CI).
//!
//! One test, in order, because every step shares the one compositor (and this process's `WAYLAND_DISPLAY`):
//!   1. screencopy gives the Player's picture, at the output's size;
//!   2. the virtual pointer and keyboard reach the Player;
//!   3. a second top-level window (the way the design first proposed to put up the notice) is maximised and takes the keyboard, so
//!      the remote keys stop reaching the Player: this is what the notice decision rests on;
//!   4. on a stock cage there is no overlay, and a session that needs the notice is refused;
//!   5. with the image's patched cage (`MESTRA_CAGE_PATCHED=1`): the band is in the captured picture, the Player keeps the keyboard, the
//!      pointer goes through it to the Player, and a window mapped later does not cover it.
#![cfg(target_os = "linux")]

mod support;

use mestra_host::notice::{BannerLauncher, Look, Notice, NoticeMode, Who};
use mestra_remote_linux::frame::Hub;
use mestra_remote_linux::input::Event;
use mestra_remote_linux::launcher::LinuxLauncher;
use mestra_remote_linux::wl;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::*;

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 6)
}

/// Both tests start a compositor and set this process's environment: one at a time.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn the_host_on_cage() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if !have_cage() {
        eprintln!("skipped: cage is not installed");
        return;
    }
    let _cage = start_cage();
    let player = Window::open(0xff20c040); // red 0x20, green 0xc0, blue 0x40
    player.wait("the Player's window", |s| s.configured.is_some());

    let hub = Arc::new(Hub::default());
    let host = wl::open(hub.clone()).expect("the host opens the screen");
    let (w, h) = host.size;
    let _want = hub.want(); // the capture parks without a claim
    // A screen with no keyboard has a seat with no keyboard, so the Player's window is not given one until the first virtual keyboard
    // comes: the host's devices are made by the first event.
    host.input.play(Event::Move { x: 1, y: 1 }, w, h);
    player.wait("the keyboard", |s| s.keyboard_focus);
    {
        let seen = player.seen.lock().unwrap();
        let (cw, ch) = seen.configured.unwrap();
        assert_eq!((w as i32, h as i32), (cw, ch), "the picture is the output, which the Player fills");
        assert!(seen.maximized);
    }

    // 1. The picture is the Player's.
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let f = hub.wait_newer(0, Duration::from_secs(1)).expect("a picture");
        if near(f.pixel(w / 2, h / 2), [0x20, 0xc0, 0x40]) {
            break;
        }
        assert!(Instant::now() < until, "the Player's colour never showed in the picture: {:?}", f.pixel(w / 2, h / 2));
    }

    // 2. Pointer and keyboard reach the Player.
    host.input.play(Event::Move { x: 200, y: 100 }, w, h);
    player.wait("the pointer", |s| s.pointer.iter().any(|(x, y)| (x - 200.0).abs() < 2.0 && (y - 100.0).abs() < 2.0));
    host.input.play(Event::Button { code: 0x110, down: true }, w, h);
    host.input.play(Event::Button { code: 0x110, down: false }, w, h);
    player.wait("the click", |s| s.buttons.contains(&(0x110, true)) && s.buttons.contains(&(0x110, false)));
    host.input.play(Event::Key { code: 30, down: true }, w, h);
    host.input.play(Event::Key { code: 30, down: false }, w, h);
    player.wait("the key", |s| s.keys.contains(&(30, true)) && s.keys.contains(&(30, false)));

    // A session that ends with a button down frees it: the compositor does not when the virtual pointer goes.
    {
        let mut held = mestra_remote_linux::input::Keys::default();
        let press = mestra_remote_linux::wire::message::MouseEvent { mask: (2 << 3) | 1, x: 200, y: 100, ..Default::default() };
        for e in held.mouse(&press) {
            host.input.play(e, w, h);
        }
        player.wait("the button", |s| s.buttons.contains(&(0x111, true)));
        for e in held.release_all() {
            host.input.play(e, w, h);
        }
        host.input.reset();
        player.wait("the button to come up", |s| s.buttons.contains(&(0x111, false)));
        host.input.play(Event::Move { x: 200, y: 100 }, w, h);
        player.wait("the keyboard again", |s| s.keyboard_focus);
    }

    // 3. A second top-level window takes the keyboard, and is maximised whatever size it wants.
    {
        let second = Window::open(0xffb01e1e);
        second.wait("the second window", |s| s.configured.is_some());
        player.wait("the Player to lose the keyboard", |s| s.left_focus >= 1);
        assert!(second.seen.lock().unwrap().maximized, "cage maximises every window that has no parent");
        host.input.play(Event::Key { code: 31, down: true }, w, h);
        host.input.play(Event::Key { code: 31, down: false }, w, h);
        second.wait("the key to reach the new window", |s| s.keys.contains(&(31, true)));
        assert!(!player.seen.lock().unwrap().keys.iter().any(|(k, _)| *k == 31), "the Player got a key meant for it");
    }
    player.wait("the Player to have the keyboard back", |s| s.keyboard_focus);

    // 4 and 5. The notice.
    let notice = Notice { mode: NoticeMode::Always, controlling: true, started: Instant::now(), lasts: 600, stays: 660, who: Who { name: "Ada".into(), org: "Acme".into(), note: String::new() } };
    let launcher = LinuxLauncher::new(host.overlay.clone(), hub.clone(), host.size);
    assert_eq!(host.overlay_ok, std::env::var("MESTRA_CAGE_PATCHED").as_deref() == Ok("1"), "the overlay is offered exactly when cage has it");
    if std::env::var("MESTRA_CAGE_PATCHED").as_deref() != Ok("1") {
        assert!(launcher.launch(&notice).is_none(), "stock cage has no overlay: the notice cannot be shown, so no session may run");
        (host.stop)();
        return;
    }
    let banner = launcher.launch(&notice).expect("the band is in a captured picture");
    assert_eq!(launcher.look(&banner), Look::Shown);
    assert!(player.seen.lock().unwrap().keyboard_focus, "the band must not take the keyboard");
    let before = player.seen.lock().unwrap().keys.len();
    host.input.play(Event::Key { code: 32, down: true }, w, h);
    host.input.play(Event::Key { code: 32, down: false }, w, h);
    player.wait("keys to reach the Player under the band", |s| s.keys.len() >= before + 2);
    // A window mapped later goes under the band.
    let later = Window::open(0xff303030);
    later.wait("the later window", |s| s.configured.is_some());
    let seq = hub.latest().map_or(0, |f| f.seq);
    hub.wait_newer(seq + 1, Duration::from_secs(5)).expect("a picture after the window");
    assert_eq!(launcher.look(&banner), Look::Shown, "the band stays above windows mapped after it");
    // The pointer over the band: cage does not crash, and the click goes to the window under it (the band takes no input).
    // (The window mapped last is the one under it, and has the pointer.)
    let clicks = later.seen.lock().unwrap().buttons.len();
    host.input.play(Event::Move { x: 100, y: 10 }, w, h);
    host.input.play(Event::Button { code: 0x110, down: true }, w, h);
    host.input.play(Event::Button { code: 0x110, down: false }, w, h);
    later.wait("the click through the band", |s| s.buttons.len() >= clicks + 2);
    assert!(!launcher.pressed(&banner));
    drop(banner);
    host.input.reset();
    (host.stop)();
}

/// cage exits while nobody is watching (its client ended): the capture is parked, and still notices, so the host does not stay up
/// taking tickets for a screen that is gone.
#[test]
fn a_parked_capture_notices_cage_going_away() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if !have_cage() {
        return;
    }
    let cage = start_cage();
    let player = Window::open(0xff20c040);
    player.wait("the Player's window", |s| s.configured.is_some());
    let hub = Arc::new(Hub::default());
    let host = wl::open(hub.clone()).expect("the host opens the screen");
    assert_eq!(hub.wanted(), 0, "nobody is watching: the capture is parked");
    drop(player);
    drop(cage); // cage is killed
    let until = Instant::now() + Duration::from_secs(10);
    while !hub.is_closed() {
        assert!(Instant::now() < until, "the hub was not closed when cage went away");
        std::thread::sleep(Duration::from_millis(50));
    }
    (host.stop)();
}

/// The patched cage lets only the user named in `CAGE_OVERLAY_UID` use the overlay layer: a window of the kiosk's own cannot cover the
/// Player with one.
#[test]
fn the_overlay_layer_is_for_one_user() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if !have_cage() || std::env::var("MESTRA_CAGE_PATCHED").as_deref() != Ok("1") {
        return;
    }
    let other = (unsafe { libc::getuid() } + 1).to_string();
    let _cage = start_cage_with(&[("CAGE_OVERLAY_UID", other)]);
    let _player = Window::open(0xff20c040);
    let hub = Arc::new(Hub::default());
    let host = wl::open(hub.clone()).expect("the host opens the screen");
    assert!(!host.overlay_ok, "another user's overlay is not offered to this one");
    (host.stop)();
}

/// What the software path costs at 1080p on this machine, with the Player playing: a headless cage at 1920 by 1080, a window that
/// repaints a third of its blocks 30 times a second, screencopy of it, and VP9 through GStreamer at 30 pictures a second for 300 pictures.
/// It prints pictures a second and the CPU of the whole process (which includes the stand-in's own painting, so it is a little high).
/// Run it with `MESTRA_CAGE_BENCH=1 cargo test --features lab,gst --test cage -- --nocapture bench`.
#[cfg(feature = "gst")]
#[test]
fn bench_1080p() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    use mestra_remote_linux::encode::{gst::GstVp9, kbps_for, Frame, Quality, Settings, Vp9Encoder};
    if !have_cage() || std::env::var("MESTRA_CAGE_BENCH").as_deref() != Ok("1") {
        eprintln!("skipped: no cage, or MESTRA_CAGE_BENCH is not 1");
        return;
    }
    let _cage = start_cage();
    outputs::set_size(1920, 1080);
    let player = Window::open_animated(0xff000000);
    player.wait("a 1080p window", |s| s.configured == Some((1920, 1080)));
    let hub = Arc::new(Hub::default());
    let host = wl::open(hub.clone()).expect("the host opens the screen");
    assert_eq!(host.size, (1920, 1080));
    let _want = hub.want();
    let kbps = kbps_for(1920, 1080, 30, Quality::Balanced);
    let mut enc = GstVp9::new(Settings { width: 1920, height: 1080, fps: 30, kbps }).unwrap();
    let cpu = || unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut u);
        u.ru_utime.tv_sec as f64 + u.ru_utime.tv_usec as f64 / 1e6 + u.ru_stime.tv_sec as f64 + u.ru_stime.tv_usec as f64 / 1e6
    };
    let mut last = hub.seq();
    for _ in 0..30 {
        let f = hub.wait_newer(last, Duration::from_secs(5)).expect("pictures");
        last = f.seq;
        enc.encode(&Frame { data: &f.data, stride: f.stride, pts_us: 0 }, false).unwrap();
    }
    let (t0, c0) = (Instant::now(), cpu());
    let (mut pictures, mut bytes) = (0usize, 0usize);
    let mut due = Instant::now();
    while pictures < 300 {
        if let Some(f) = hub.wait_newer(last, Duration::from_millis(500)) {
            last = f.seq;
            for p in enc.encode(&Frame { data: &f.data, stride: f.stride, pts_us: t0.elapsed().as_micros() as i64 }, false).unwrap() {
                bytes += p.data.len();
            }
            pictures += 1;
        }
        due += Duration::from_micros(33_333);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
    }
    let wall = t0.elapsed().as_secs_f64();
    eprintln!("1080p VP9 from cage, Player stand-in animated ({kbps} kbps asked): {:.1} pictures/s, {:.2} cores of CPU, {:.0} kbps", pictures as f64 / wall, (cpu() - c0) / wall, bytes as f64 * 8.0 / 1000.0 / wall);
    (host.stop)();
}

/// How long a pointer move and a key take from the host's call to the Player's window hearing of it (virtual device, cage, the window's own
/// event loop), over 300 of each, printed. Not a pass or fail except for a generous bound. `MESTRA_CAGE_BENCH=1`, `-- --nocapture latency`.
#[test]
fn input_latency() {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if !have_cage() || std::env::var("MESTRA_CAGE_BENCH").as_deref() != Ok("1") {
        return;
    }
    let _cage = start_cage();
    let player = Window::open(0xff20c040);
    player.wait("the Player's window", |s| s.configured.is_some());
    let hub = Arc::new(Hub::default());
    let host = wl::open(hub.clone()).expect("the host opens the screen");
    let (w, h) = host.size;
    host.input.play(Event::Move { x: 1, y: 1 }, w, h);
    player.wait("the keyboard", |s| s.keyboard_focus);
    let mut moves = Vec::new();
    let mut keys = Vec::new();
    for i in 0..300u32 {
        let n = player.seen.lock().unwrap().pointer.len();
        let t = Instant::now();
        host.input.play(Event::Move { x: 100 + (i % 500) as i32, y: 100 + (i % 7) as i32 }, w, h);
        while player.seen.lock().unwrap().pointer.len() == n {
            std::thread::sleep(Duration::from_micros(100));
            assert!(t.elapsed() < Duration::from_secs(2), "a move never arrived");
        }
        moves.push(t.elapsed());
        let n = player.seen.lock().unwrap().keys.len();
        let t = Instant::now();
        host.input.play(Event::Key { code: 30, down: true }, w, h);
        host.input.play(Event::Key { code: 30, down: false }, w, h);
        while player.seen.lock().unwrap().keys.len() < n + 2 {
            std::thread::sleep(Duration::from_micros(100));
            assert!(t.elapsed() < Duration::from_secs(2), "a key never arrived");
        }
        keys.push(t.elapsed());
    }
    let pct = |v: &mut Vec<Duration>, p: usize| {
        v.sort();
        v[v.len() * p / 100]
    };
    eprintln!("input latency, host call to the window: move median {:?} p99 {:?}; key press and release median {:?} p99 {:?}", pct(&mut moves, 50), pct(&mut moves, 99), pct(&mut keys, 50), pct(&mut keys, 99));
    (host.stop)();
}
