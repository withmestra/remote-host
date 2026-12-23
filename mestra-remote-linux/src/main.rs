// SPDX-License-Identifier: AGPL-3.0-only
//! `mestra-remote`: Mestra Remote for the Linux Player.
//!
//! ```text
//! mestra-remote --state-dir DIR --control-socket PATH --player-uid UID [--socket-group GID]
//! ```
//! `DIR` holds the signed `host.conf` the Player writes. Without one, or with one that does not verify against the key this build pins,
//! the host exits and the relay never hears of the screen. A lab build (`--features lab`) also takes `--screen fake:WxH`,
//! `--encoder fake`, `--lab-key KEY` and `--id-url`/`--relay-url`.

use mestra_host::config;
use mestra_remote_linux::ctl;
use mestra_remote_linux::encode;
use mestra_remote_linux::host::{Host, Screen};
use mestra_remote_linux::rendezvous::{self, Urls};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn usage() -> ! {
    eprintln!("usage: mestra-remote --state-dir DIR --control-socket PATH --player-uid UID [--socket-group GID]");
    std::process::exit(2);
}

#[derive(Default)]
struct Args {
    state_dir: Option<PathBuf>,
    socket: Option<PathBuf>,
    player_uid: Option<u32>,
    socket_group: Option<u32>,
    screen: Option<String>,
    encoder: Option<String>,
    lab_key: Option<String>,
    id_url: Option<String>,
    relay_url: Option<String>,
    input_log: Option<PathBuf>,
}

fn parse() -> Args {
    let mut a = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let Some(v) = it.next() else { usage() };
        match k.as_str() {
            "--state-dir" => a.state_dir = Some(v.into()),
            "--control-socket" => a.socket = Some(v.into()),
            "--player-uid" => a.player_uid = v.parse().ok(),
            "--socket-group" => a.socket_group = v.parse().ok(),
            "--screen" if cfg!(feature = "lab") => a.screen = Some(v),
            "--encoder" if cfg!(feature = "lab") => a.encoder = Some(v),
            "--lab-key" if cfg!(feature = "lab") => a.lab_key = Some(v),
            "--id-url" if cfg!(feature = "lab") => a.id_url = Some(v),
            "--relay-url" if cfg!(feature = "lab") => a.relay_url = Some(v),
            "--lab-input-log" if cfg!(feature = "lab") => a.input_log = Some(v.into()),
            _ => usage(),
        }
    }
    a
}

fn die(what: &str) -> ! {
    eprintln!("mestra remote: {what}");
    std::process::exit(1);
}

fn main() {
    let a = parse();
    let (Some(dir), Some(socket), Some(player_uid)) = (a.state_dir.clone(), a.socket.clone(), a.player_uid) else { usage() };
    let key = match &a.lab_key {
        Some(k) => config::key_from_b64(k),
        None => config::pinned_key(),
    }
    .unwrap_or_else(|| die("this build has no Mestra key"));
    // SAFETY: the handler only stores to an atomic, which is signal-safe.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }

    let hub = Arc::new(mestra_remote_linux::frame::Hub::default());
    let (screen, overlay_ok, capture) = open_screen(&a, hub.clone());
    let encoder = open_encoder(&a);
    let commit = env!("MESTRA_BUILD_COMMIT");
    let host = Host::open(&dir, key, screen, encoder, commit, overlay_ok).unwrap_or_else(|e| die(&e));
    eprintln!("mestra remote: {} ({commit})", host.note);

    let handler_host = host.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let ctl_thread = ctl::listen(&socket, player_uid, a.socket_group, stop.clone(), Arc::new(move |l: &str| handler_host.answer_control_line(l))).unwrap_or_else(|e| die(&format!("control socket: {e}")));
    host.watch_sessions();
    let urls = match (&a.id_url, &a.relay_url) {
        (Some(i), Some(r)) => Urls { id: i.clone(), relay: r.clone() },
        _ => Urls::from_relay(&host.cfg.relay),
    };
    let h = host.clone();
    std::thread::spawn(move || rendezvous::run(h, urls));
    let mut lost_screen = false;
    while !STOP.load(Ordering::SeqCst) && !host.stopping.load(Ordering::SeqCst) {
        // The screen's capture ends when cage does (it exits when the browser it started does). A host that stayed would take logins, burn
        // their tickets, and fail every session: it exits instead, and the unit that runs it starts it again with the compositor.
        if hub.is_closed() {
            lost_screen = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    eprintln!("mestra remote: stopping{}", if lost_screen { " (the screen's capture ended)" } else { "" });
    host.end_all(mestra_host::sessions::LOST);
    host.stopping.store(true, Ordering::SeqCst);
    stop.store(true, Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(500));
    drop(capture);
    let _ = ctl_thread.join();
    let _ = std::fs::remove_file(&socket);
    if lost_screen {
        std::process::exit(1);
    }
}

/// What keeps the screen going while the host runs.
struct Capture {
    #[allow(dead_code)]
    stop: Box<dyn Fn() + Send>,
}
impl Drop for Capture {
    fn drop(&mut self) {
        (self.stop)();
    }
}

fn open_screen(a: &Args, hub: Arc<mestra_remote_linux::frame::Hub>) -> (Screen, bool, Capture) {
    #[cfg(feature = "lab")]
    if let Some(spec) = a.screen.as_deref().and_then(|s| s.strip_prefix("fake:")) {
        let (w, h) = spec.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or_else(|| die("--screen fake:WIDTHxHEIGHT"));
        let fake = mestra_remote_linux::fake::FakeScreen::new(w, h);
        if let Some(p) = &a.input_log {
            fake.log_to(p).unwrap_or_else(|e| die(&format!("input log: {e}")));
        }
        fake.run(hub.clone(), 30);
        let f = fake.clone();
        return (Screen { hub, input: fake.clone(), overlay: fake, size: (w, h) }, true, Capture { stop: Box::new(move || f.stop()) });
    }
    #[cfg(target_os = "linux")]
    {
        let _ = a;
        match mestra_remote_linux::wl::open(hub.clone()) {
            Ok(w) => {
                let size = w.size;
                let stop = w.stop;
                (Screen { hub, input: w.input, overlay: w.overlay, size }, w.overlay_ok, Capture { stop })
            }
            Err(e) => die(&format!("the screen: {e}")),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (a, hub);
        die("this host runs on a Linux screen (a lab build can use --screen fake:WIDTHxHEIGHT)")
    }
}

fn open_encoder(a: &Args) -> Arc<encode::Factory> {
    #[cfg(feature = "lab")]
    if a.encoder.as_deref() == Some("fake") {
        return Arc::new(|_| Ok(Box::new(encode::Fake::new(60)) as Box<dyn encode::Vp9Encoder>));
    }
    let _ = a;
    #[cfg(feature = "gst")]
    {
        Arc::from(encode::gst::factory())
    }
    #[cfg(not(feature = "gst"))]
    {
        die("this build has no video encoder (build with --features gst)")
    }
}
