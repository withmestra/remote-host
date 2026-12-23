// SPDX-License-Identifier: AGPL-3.0-only
//! The Linux half of `mestra_host::notice::BannerSink`: the band is drawn by the host itself (an [`Overlay`]), and whether it is
//! visible is read off the pictures the host captures, which are the pixels the screen shows. A band that is not in the latest picture
//! is not shown, whatever the compositor says.

use crate::band::{self, Band};
use crate::frame::Hub;
use crate::screen::Overlay;
use mestra_host::notice::{self, BannerLauncher, Look, Notice, NoticeMode};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a new band may take to appear in a picture before the session is refused.
pub const APPEAR_WITHIN: Duration = Duration::from_secs(3);
/// The capture takes a picture at least this often, still screen or not: one older than this has not been asked for, so one is.
const QUIET: Duration = Duration::from_secs(2);
/// A picture this old is no evidence: a healthy capture never gets here (one a [`QUIET`] and a copy), so the capture has stopped (an output
/// that is off, a compositor that does not answer), and the band is not known to be there.
const STALE: Duration = Duration::from_secs(3);

pub struct LinuxLauncher {
    overlay: Arc<dyn Overlay>,
    hub: Arc<Hub>,
    /// The output's size, which the band is drawn for.
    size: (u32, u32),
    live: Live,
}

/// The bands of the sessions that are open. They share one place, so a newer one covers an older, and any of them says someone is connected.
type Live = Arc<Mutex<HashMap<u64, Arc<Band>>>>;

pub struct Banner {
    id: u64,
    overlay: Arc<dyn Overlay>,
    live: Live,
    state: Mutex<State>,
}

struct State {
    /// What the band says; nothing once its session has ended.
    notice: Option<Notice>,
    detail: String,
    band: Arc<Band>,
    /// The band before the minute changed, until the new one has been seen: a picture may still show it.
    before: Option<Arc<Band>>,
    /// The pictures numbered above this one were taken after the band last changed.
    after_seq: u64,
    /// What the last picture newer than that showed: until a newer one comes, this still stands. Not "Shown" whatever it was.
    last: Look,
}

impl Drop for Banner {
    fn drop(&mut self) {
        self.live.lock().unwrap().remove(&self.id);
        self.overlay.hide(self.id);
    }
}

impl LinuxLauncher {
    pub fn new(overlay: Arc<dyn Overlay>, hub: Arc<Hub>, size: (u32, u32)) -> Self {
        Self { overlay, hub, size, live: Live::default() }
    }

    /// The picture shows the band of another open session in the same place.
    fn under_another(&self, id: u64, f: &crate::frame::Frame) -> bool {
        self.live.lock().unwrap().iter().any(|(other, band)| *other != id && band::shown(f, band, 0, 0))
    }

    fn seq(&self) -> u64 {
        self.hub.latest().map_or(0, |f| f.seq)
    }

    fn state(&self, n: &Notice, now: Instant, after_seq: u64) -> State {
        State { notice: Some(n.clone()), detail: band::detail(n, now), band: self.drawn(n, now), before: None, after_seq, last: Look::Shown }
    }

    fn drawn(&self, n: &Notice, now: Instant) -> Arc<Band> {
        // Cage gives a layer surface no pointer or touch, so there is no "End now" on Linux: the band is the notice-only one.
        let n = Notice { mode: NoticeMode::NoticeOnly, ..n.clone() };
        Arc::new(band::render(self.size.0, self.size.1, &n, now))
    }
}

impl BannerLauncher for LinuxLauncher {
    type Banner = Banner;

    /// Returns when the band is in a captured picture, or `None`, with nothing left on the screen.
    fn launch(&self, n: &Notice) -> Option<Banner> {
        let before = self.seq();
        let state = self.state(n, self.hub.now(), before);
        let band = state.band.clone();
        let id = self.overlay.show(band.clone())?;
        self.hub.ask_fresh();
        let banner = Banner { id, overlay: self.overlay.clone(), live: self.live.clone(), state: Mutex::new(state) };
        let until = Instant::now() + APPEAR_WITHIN;
        let mut seen = before;
        while Instant::now() < until {
            let Some(f) = self.hub.wait_newer(seen, Duration::from_millis(250)) else {
                if self.hub.is_closed() {
                    break;
                }
                continue;
            };
            seen = f.seq;
            if band::shown(&f, &band, 0, 0) {
                self.live.lock().unwrap().insert(id, band);
                return Some(banner);
            }
        }
        None // dropping `banner` takes it down
    }

    fn say(&self, b: &Banner, n: &Notice) {
        let state = self.state(n, self.hub.now(), 0);
        b.overlay.update(b.id, state.band.clone());
        self.live.lock().unwrap().insert(b.id, state.band.clone());
        *b.state.lock().unwrap() = State { after_seq: self.seq(), ..state };
        self.hub.ask_fresh(); // the new text is looked for in a picture taken after it, not after the next change of the screen
    }

    fn look(&self, b: &Banner) -> Look {
        if !b.overlay.alive(b.id) {
            return Look::Gone;
        }
        let mut st = b.state.lock().unwrap();
        let now = self.hub.now();
        if let Some(n) = st.notice.clone().filter(|n| band::detail(n, now) != st.detail) {
            // A minute on. The last look stands until a picture shows the new words or the old.
            let next = State { before: Some(st.band.clone()), last: st.last, ..self.state(&n, now, st.after_seq) };
            b.overlay.update(b.id, next.band.clone());
            self.live.lock().unwrap().insert(b.id, next.band.clone());
            *st = next;
            self.hub.ask_fresh();
        }
        let latest = self.hub.latest();
        let age = latest.as_ref().map(|f| self.hub.now().saturating_duration_since(f.at));
        if age.is_none_or(|a| a > QUIET) {
            self.hub.ask_fresh(); // a capture that has gone quiet is told from one that has stopped by answering
        }
        let fresh = latest.filter(|_| age.is_some_and(|a| a < STALE));
        let look = match fresh {
            None => Look::Hidden, // no recent picture of the screen: nothing says the band is there
            // No picture since the band last changed: the last look stands (it was Shown when the band was put up or changed).
            Some(f) if f.seq <= st.after_seq => st.last,
            Some(f) => {
                if band::shown(&f, &st.band, 0, 0) {
                    st.before = None;
                    Look::Shown
                } else if st.before.as_ref().is_some_and(|old| band::shown(&f, old, 0, 0)) || self.under_another(b.id, &f) {
                    Look::Shown
                } else {
                    Look::Hidden
                }
            }
        };
        st.last = look;
        if look != Look::Shown {
            // On a screen that does not change, the capture waits for a change that will not come: ask for a picture now.
            self.hub.ask_fresh();
        }
        look
    }

    fn raise(&self, b: &Banner) {
        // Nothing moves on Linux (the overlay layer is above every window), so no grace is given: the look stands as it is.
        b.overlay.raise(b.id);
    }

    // The band is fixed at the top edge: the notice's own `TOP` and `FOOT` are for Windows' shell, which draws over a band.
    fn place(&self, _: &Banner, _: bool) {}

    fn foot_clear(&self, _: &Banner) -> bool {
        false
    }

    fn pressed(&self, b: &Banner) -> bool {
        b.overlay.pressed(b.id)
    }

    fn over(&self, b: &Banner) {
        // The words of an ended session, not of a connected one.
        let band = band::render_ended(self.size.0, self.size.1, band::height_for(self.size.0, self.size.1), &notice::ENDED);
        let band = Arc::new(band);
        b.overlay.update(b.id, band.clone());
        self.live.lock().unwrap().remove(&b.id);
        *b.state.lock().unwrap() = State { notice: None, detail: String::new(), before: None, band, after_seq: self.seq(), last: Look::Shown };
        self.hub.ask_fresh();
    }
}
