// SPDX-License-Identifier: AGPL-3.0-only
//! A screen for machines with no Wayland: a moving picture published at a steady rate, with the bands composed over it as a compositor
//! would, and input that is written down. For tests and for trying the host against a relay (`--screen fake:WxH`, lab builds).
//! Each fault a real screen can have is a call: a window over the band, the band taken away.

use crate::band::Band;
use crate::frame::Hub;
use crate::input::Event;
use crate::screen::{InputSink, Overlay};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Shown {
    band: Arc<Band>,
    /// Something is over it (a window that came later).
    covered: bool,
    pressed: bool,
}

pub struct FakeScreen {
    pub width: u32,
    pub height: u32,
    bands: Mutex<BTreeMap<u64, Shown>>,
    next: AtomicU64,
    /// Refuse to show any band at all (a compositor with no overlay).
    pub no_overlay: AtomicBool,
    /// Raising a band that is covered does nothing (a window that keeps coming back over it).
    pub stuck_cover: AtomicBool,
    pub played: Mutex<Vec<Event>>,
    pub resets: AtomicU64,
    stop: AtomicBool,
    /// Where each event is also written, one `{:?}` line each (a lab run in another process reads it).
    log: Mutex<Option<std::fs::File>>,
}

impl FakeScreen {
    pub fn new(width: u32, height: u32) -> Arc<Self> {
        Arc::new(Self { width, height, bands: Mutex::default(), next: AtomicU64::new(1), no_overlay: AtomicBool::new(false), stuck_cover: AtomicBool::new(false), played: Mutex::default(), resets: AtomicU64::new(0), stop: AtomicBool::new(false), log: Mutex::new(None) })
    }

    /// Something comes over the band, or goes away again.
    pub fn cover(&self, id: u64, covered: bool) {
        if let Some(s) = self.bands.lock().unwrap().get_mut(&id) {
            s.covered = covered;
        }
    }

    pub fn cover_all(&self, covered: bool) {
        for s in self.bands.lock().unwrap().values_mut() {
            s.covered = covered;
        }
    }

    /// The compositor drops the band.
    pub fn kill(&self, id: u64) {
        self.bands.lock().unwrap().remove(&id);
    }

    pub fn log_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        *self.log.lock().unwrap() = Some(std::fs::OpenOptions::new().create(true).append(true).open(path)?);
        Ok(())
    }

    pub fn press(&self, id: u64) {
        if let Some(s) = self.bands.lock().unwrap().get_mut(&id) {
            s.pressed = true;
        }
    }

    pub fn band_ids(&self) -> Vec<u64> {
        self.bands.lock().unwrap().keys().copied().collect()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// One picture: a grey ramp with a square that moves with `n`, the bands over it unless covered.
    pub fn compose(&self, n: u64) -> Vec<u8> {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut d = vec![0u8; w * h * 4];
        let (sx, sy) = ((n as usize * 7) % w.saturating_sub(64).max(1), (n as usize * 3) % h.saturating_sub(64).max(1));
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 4;
                let inside = x >= sx && x < sx + 64 && y >= sy && y < sy + 64;
                let v = if inside { 250 } else { (40 + (x * 60 / w + y * 60 / h)) as u8 };
                d[o..o + 4].copy_from_slice(&[v, v / 2, 255 - v, 255]);
            }
        }
        for s in self.bands.lock().unwrap().values().filter(|s| !s.covered) {
            let b = &s.band;
            for y in 0..(b.height as usize).min(h) {
                let row = (y * w) * 4;
                let n = (b.width as usize).min(w) * 4;
                d[row..row + n].copy_from_slice(&b.px[y * b.width as usize * 4..y * b.width as usize * 4 + n]);
            }
        }
        d
    }

    /// Publishes pictures at `fps` until [`stop`](Self::stop).
    pub fn run(self: &Arc<Self>, hub: Arc<Hub>, fps: u32) -> std::thread::JoinHandle<()> {
        let me = self.clone();
        std::thread::spawn(move || {
            let every = Duration::from_micros(1_000_000 / u64::from(fps.max(1)));
            let mut n = 0u64;
            let mut next = Instant::now();
            while !me.stop.load(Ordering::SeqCst) {
                hub.publish(me.width, me.height, me.width as usize * 4, me.compose(n));
                n += 1;
                next += every;
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
            hub.close();
        })
    }
}

impl Overlay for FakeScreen {
    fn show(&self, band: Arc<Band>) -> Option<u64> {
        if self.no_overlay.load(Ordering::SeqCst) {
            return None;
        }
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.bands.lock().unwrap().insert(id, Shown { band, covered: false, pressed: false });
        Some(id)
    }
    fn update(&self, id: u64, band: Arc<Band>) {
        if let Some(s) = self.bands.lock().unwrap().get_mut(&id) {
            s.band = band;
        }
    }
    fn raise(&self, id: u64) {
        if !self.stuck_cover.load(Ordering::SeqCst) {
            self.cover(id, false);
        }
    }
    fn hide(&self, id: u64) {
        self.kill(id);
    }
    fn alive(&self, id: u64) -> bool {
        self.bands.lock().unwrap().contains_key(&id)
    }
    fn pressed(&self, id: u64) -> bool {
        self.bands.lock().unwrap().get_mut(&id).is_some_and(|s| std::mem::take(&mut s.pressed))
    }
}

impl InputSink for FakeScreen {
    fn play(&self, e: Event, _: u32, _: u32) {
        if let Some(f) = self.log.lock().unwrap().as_mut() {
            use std::io::Write;
            let _ = writeln!(f, "{e:?}");
        }
        self.played.lock().unwrap().push(e);
    }
    fn reset(&self) {
        self.resets.fetch_add(1, Ordering::SeqCst);
    }
}
