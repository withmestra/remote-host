//! The only thing an end user on the screen may ever see: a small "being viewed" notice. The host has no window
//! code of its own; a platform layer implements [`NoticeSink`] (a topmost banner from a helper process in the console
//! session) and the default does nothing.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// When to show the notice, set in the signed config by the Player's delivery.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NoticeMode {
    /// Show nothing.
    Off,
    /// Show the notice for every session.
    Always,
    /// Screens with no touch or keyboard: the notice is the only thing, with who and how long; ending is from Mestra.
    NoticeOnly,
}

impl NoticeMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(Self::Off),
            "always" => Some(Self::Always),
            "notice-only" => Some(Self::NoticeOnly),
            _ => None,
        }
    }
}

/// Who is connected and what the organisation wants said, from Mestra by way of the Player and the SYSTEM-only control pipe, never
/// from the viewer. Everything in it has been through [`clean`]; a part that is missing is empty.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Who {
    pub name: String,
    pub org: String,
    /// The organisation's own line, such as who to call.
    pub note: String,
}

/// An organisation whose name has nothing to read in it.
pub const UNNAMED: &str = "another organisation";

pub const MAX_NAME: usize = 80;
pub const MAX_ORG: usize = 120;
pub const MAX_NOTE: usize = 300;

impl Who {
    /// Three fields, each base64url (no padding) of UTF-8 or `-` for nothing. `None` for anything else.
    pub fn decode(fields: [&str; 3]) -> Option<Self> {
        let text = |f: &str| -> Option<String> {
            if f == "-" {
                return Some(String::new());
            }
            if f.is_empty() {
                return None;
            }
            String::from_utf8(URL_SAFE_NO_PAD.decode(f).ok()?).ok()
        };
        Some(Self {
            name: clean(&text(fields[0])?, MAX_NAME),
            // Mestra's own staff come with no organisation. One whose name can't be shown must not look like them.
            org: match (text(fields[1])?.as_str(), clean(&text(fields[1])?, MAX_ORG)) {
                ("", _) => String::new(),
                (_, o) if o.is_empty() => UNNAMED.to_owned(),
                (_, o) => o,
            },
            note: clean(&text(fields[2])?, MAX_NOTE),
        })
    }

    /// The same three fields, for the banner. No text starts with `-` once encoded: that would take a byte UTF-8 never starts with,
    /// so a name can't pass for nothing.
    pub fn encode(&self) -> [String; 3] {
        [&self.name, &self.org, &self.note].map(|t| {
            if t.is_empty() {
                "-".to_owned()
            } else {
                URL_SAFE_NO_PAD.encode(t)
            }
        })
    }
}

/// One line of plain text at most `max` characters long: controls and any white space become one space; characters that turn the
/// direction of text, or that nobody can see, go. Text with no letter or digit left is nothing.
pub fn clean(s: &str, max: usize) -> String {
    let hidden = |c: char| {
        matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{34f}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{2800}' | '\u{ffa0}' | '\u{180b}'..='\u{180d}'
            | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
    };
    let spaced: String = s
        .chars()
        .filter(|c| !hidden(*c))
        .map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c })
        .collect();
    let line = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if !line.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    if line.chars().count() <= max {
        return line;
    }
    let cut: String = line.chars().take(max - 1).collect();
    format!("{}\u{2026}", cut.trim_end())
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Notice {
    pub mode: NoticeMode,
    /// True when the session may send input (control), false for view.
    pub controlling: bool,
    /// When the session began, and how many seconds after that it has ended at the latest. Not times of day: the screen's clock may
    /// be wrong.
    pub started: Instant,
    pub lasts: u32,
    /// How many seconds a banner stays up unless it is taken down: longer than the host lets a session go on, so only a banner the
    /// host lost ends by itself.
    pub stays: u32,
    pub who: Who,
}

/// What a banner stays beyond the longest session.
pub const STAYS_BEYOND: u32 = 60;

impl Notice {
    /// What the banner process reads, on one line: seconds only, never a time of day. Each text is base64url or `-`, so nothing in a
    /// name can add a field or a line.
    pub fn line(&self, now: Instant) -> String {
        let ran = now.saturating_duration_since(self.started).as_secs();
        let [name, org, note] = self.who.encode();
        let (controlling, button) = (u8::from(self.controlling), u8::from(self.mode != NoticeMode::NoticeOnly));
        format!("{controlling} {button} {ran} {} {} {name} {org} {note}", self.lasts, self.stays)
    }

    /// Adds what Mestra says; `left` is how many seconds Mestra lets the session go on, which can only shorten it.
    fn describe(&mut self, who: Who, left: u32, now: Instant) {
        let since = now.saturating_duration_since(self.started).as_secs();
        let until = u32::try_from(since).unwrap_or(u32::MAX).saturating_add(left);
        self.lasts = self.lasts.min(until);
        self.who = who;
    }
}

/// The banner process's only argument. Everything else comes through its pipe ([`Notice::line`]): every user of the PC can read a command
/// line.
pub const ARG: &str = "--notice";

/// What the banner process reads when its session has ended and no other is open: it says so for [`ENDED_FOR`] and goes.
pub const OVER: &str = "over";
pub const ENDED_FOR: Duration = Duration::from_secs(5);

/// What the banner process knows, from [`Notice::line`].
pub struct Banner {
    pub controlling: bool,
    /// It has the "End now" button, if the screen has anything to press it with.
    pub button: bool,
    pub who: Who,
    ran: u64,
    lasts: u64,
    stays: u64,
    began: Instant,
}

impl Banner {
    pub fn parse(line: &str, now: Instant) -> Option<Self> {

        let f: Vec<&str> = line.trim_end().split(' ').collect();
        let [controlling, button, ran, lasts, stays, name, org, note] = f[..] else {
            return None;
        };
        Some(Self {
            controlling: controlling == "1",
            button: button == "1",
            who: Who::decode([name, org, note])?,
            ran: ran.parse().ok()?,
            lasts: lasts.parse().ok()?,
            stays: stays.parse().ok()?,
            began: now,
        })
    }

    fn up(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.began).as_secs()
    }

    /// Seconds the session has run.
    pub fn secs(&self, now: Instant) -> u64 {
        self.ran + self.up(now)
    }

    /// Time until it ends at the latest, to the fraction of a second: the time of day it ends by must be the same each time it is worked out.
    pub fn left(&self, now: Instant) -> Duration {
        Duration::from_secs(self.lasts.saturating_sub(self.ran)).saturating_sub(now.saturating_duration_since(self.began))
    }

    /// Nobody has taken the banner down and no session can still be open. The end of `lasts` is not it: that is when Mestra means to
    /// end the session, and the banner stays until it has.
    pub fn over(&self, now: Instant) -> bool {
        self.up(now) >= self.stays
    }
}

/// How long a session may go on with its banner not seen.
pub const BACK_WITHIN: Duration = Duration::from_secs(2);

/// A banner that can't be seen for this long, though it was put back on top, goes to the other edge of the screen. Windows draws some things
/// of its own (the Start menu, the notification centre, the touch keyboard) above every window there is.
const MOVE_AFTER: Duration = Duration::from_millis(500);

/// The foot of the screen must have been clear for this long before the banner goes back there.
const CLEAR_FOR: Duration = Duration::from_secs(1);

/// Whether the foot is clear can't always be told from outside, so the banner also tries it this often.
const TRY_FOOT_EVERY: Duration = Duration::from_secs(60);

/// A banner covered again this soon after it went back shows that the foot only seemed clear.
const TOO_SOON: Duration = Duration::from_secs(5);

/// A banner that is in plain sight but hasn't answered for this long is replaced. Less is a busy PC.
const SILENT_FOR: Duration = Duration::from_secs(3);

/// How long a session may go on with a banner that is in plain sight but doesn't answer: its time stands still and its button is dead.
pub const ANSWERS_WITHIN: Duration = Duration::from_secs(10);

/// What the host says to the banner, on a line of its own, to send it to the top edge of the screen and back.
pub const TOP: &str = "top";
pub const FOOT: &str = "foot";

/// What [`NoticeSink::check`] found.
#[derive(Default, PartialEq, Eq, Debug)]
pub struct Check {
    /// [`NoticeSink::restart`] these, each on a thread of its own.
    pub restart: Vec<[u8; 16]>,
    /// End these sessions: their banner can't be shown. Said again until the session has ended; true the first time.
    pub end: Vec<([u8; 16], bool)>,
    /// End these sessions: someone at the screen pressed "End now". Said again as `end` is.
    pub pressed: Vec<([u8; 16], bool)>,
}

pub trait NoticeSink: Send + Sync {
    /// False when nothing can actually draw the notice. A session that needs one is then refused, never run unannounced.
    fn available(&self) -> bool {
        true
    }
    /// True only once the notice is on the screen. The caller refuses the session otherwise.
    #[must_use]
    fn session_started(&self, session_id: [u8; 16], notice: Notice) -> bool;
    /// What Mestra says of a session, which comes a moment after it has started.
    fn describe(&self, session_id: [u8; 16], who: Who, left: u32);
    fn session_ended(&self, session_id: [u8; 16]);
    /// Looks at every banner; called several times a second. A session never runs unannounced for longer than [`BACK_WITHIN`],
    /// nor with a banner that doesn't answer for longer than [`ANSWERS_WITHIN`].
    fn check(&self, _now: Instant) -> Check {
        Check::default()
    }
    /// Puts a banner that is gone back up. May block.
    fn restart(&self, _session_id: [u8; 16]) {}
}

/// The default until a platform sink is registered: reports itself unavailable, so a login that needs the notice is refused.
pub struct NoNotice;

impl NoticeSink for NoNotice {
    fn available(&self) -> bool {
        false
    }
    fn session_started(&self, _: [u8; 16], _: Notice) -> bool {
        false
    }
    fn describe(&self, _: [u8; 16], _: Who, _: u32) {}
    fn session_ended(&self, _: [u8; 16]) {}
}

/// Starts one banner. The platform half of [`BannerSink`].
pub trait BannerLauncher: Send + Sync {
    /// A running banner. Dropping it takes the banner down.
    type Banner: Send;
    /// Returns only when the banner is visible; `None` (and nothing left running) when it could not be shown.
    fn launch(&self, notice: &Notice) -> Option<Self::Banner>;
    /// Gives a running banner what has changed. Must not block. One that can't take it is not well, and [`NoticeSink::check`] sees to it.
    fn say(&self, banner: &Self::Banner, notice: &Notice);
    /// Whether the banner can be seen now.
    fn look(&self, banner: &Self::Banner) -> Look;
    /// Puts a banner that is covered or hidden back on top. Must not wait for it.
    fn raise(&self, banner: &Self::Banner);
    /// Sends the banner to the top edge of the screen ([`TOP`]) or back to the foot ([`FOOT`]). Must not block.
    fn place(&self, banner: &Self::Banner, top: bool);
    /// For a banner at the top edge: no window lies where it would be at the foot.
    fn foot_clear(&self, banner: &Self::Banner) -> bool;
    /// Someone pressed its "End now".
    fn pressed(&self, banner: &Self::Banner) -> bool;
    /// Tells the banner its session has ended ([`OVER`]). Must not block.
    fn over(&self, banner: &Self::Banner);
    /// For the log: a banner has been hidden or gone. Said once it is neither any more or its session has ended, and at most once a second for a session that goes on.
    fn missed(&self, _: Missed) {}
    /// For the log: the banner was seen again within [`FLICKER`] of a look that did not see it, `times` times in all for this banner. A cover that
    /// goes away just before each look shows up as a count that keeps rising.
    fn flicker(&self, _times: u32) {}
}

/// A look that finds the banner shown within this long of one that found it hidden is a flicker, and is counted.
pub const FLICKER: Duration = Duration::from_millis(300);

/// How far back the looks are counted for the share that found it hidden.
pub const SHARE_WINDOW: Duration = Duration::from_secs(10);

/// The share is judged only over a full window: looks that span at least this much of [`SHARE_WINDOW`] (less than all of it, as a look takes time
/// and the gaps vary), and at least [`SHARE_FROM`] of them. So a cover is never judged by the share early in the session. A short honest cover
/// (a toast, a menu, a display reset) near 2 s is not safe from it: the share ends about one lone 1.9 s cover in eight at the normal rate, and
/// the [`BACK_WITHIN`] rule ends one at about the same line.
pub const SHARE_SPAN: Duration = Duration::from_secs(8);

/// See [`SHARE_SPAN`]. About 40 looks fit in 10 s at the mean interval of [`look_interval`]. When the looks are slower (a flickering cover
/// slows them to about two a second) fewer than this fit in the window, so the window keeps the most recent [`SHARE_FROM`] looks however old
/// they are, up to [`SHARE_MAX_AGE`]: at 2 looks a second it stretches to about 10 s, at 1 a second to about 20 s. Looks are counted, not timed,
/// as a count is a fair sample of the time whatever the cover does: the looks are at random times, with gaps that have no memory. The trade-off:
/// a flickering cover is still ended on a slow PC, but a quarter of 20 looks is only 5, so an honest cover of about 2 s can end a session at
/// 2 looks a second (a few in a hundred) that the [`BACK_WITHIN`] rule alone would have kept. At the normal rate about 1 lone 1.9 s cover in 8
/// is ended by the share, the same as before (confirmed by simulating the old rule on the same seeds).
pub const SHARE_FROM: usize = 20;

/// No look older than this is counted, however few the looks. Below about 0.67 looks a second (20 do not fit) the share is never judged and
/// only the [`BACK_WITHIN`] rule is left; a host that slow is broken. The longer the age, the longer a slow window remembers an honest cover
/// (at 1 look a second, 20 s), which is why it is not longer.
pub const SHARE_MAX_AGE: Duration = Duration::from_secs(30);

/// The session ends when this share of the looks in the window found the banner hidden: a quarter. A look is at a random time ([`look_interval`]),
/// so the share of looks that find it hidden is the share of the time it is hidden, and no cover hides it for more than about a fifth of the
/// time for long. A Player that puts another window above the notice must do so rarely (at most once every 10 s: about one look in 40).
pub const SHARE_OF: (usize, usize) = (1, 4);

/// How long to wait before the next look, for a random number from the operating system. The gaps are exponential (memoryless): 20 ms and an
/// exponential with a mean of 230 ms, cut off at one second, about 247 ms on average. Looks at fixed times can be learned by whoever covers the
/// notice, who then uncovers it just for each look; with gaps that have no memory the time since the last look or the last raise says nothing of
/// the next. The cut-off keeps a full window of looks about 10 s long (the oldest look in it is at least 9 s old, less the time a look takes).
pub fn look_interval(random: u32) -> Duration {
    let u = (f64::from(random) + 0.5) / 4_294_967_296.0;
    let ms = 20.0 + -(1.0 - u).ln() * 230.0;
    Duration::from_millis(ms.min(1000.0) as u64)
}

/// The rules for how unseen time is told and repaid. Those of f4553d66 are kept for the tests to compare against.
#[derive(Clone, Copy, Debug)]
pub struct Rules {
    /// A look that finds the banner shown (or silent) repays the time since the last look divided by this. 1: all of it.
    repay_divisor: u32,
    /// The session also ends when a quarter or more of the looks in the window ([`SHARE_WINDOW`], [`SHARE_FROM`]) found it hidden.
    share: bool,
}

impl Rules {
    /// A shown look repays a quarter of the time (a cover that is up for a fifth of the looks or more is never repaid), and a quarter of the looks in
    /// the window of 10 s or 20 looks that found it hidden ends the session, however they are spread.
    pub const NOW: Rules = Rules { repay_divisor: 4, share: true };
    /// The same without the share, for tests of what the 2 s rule alone says.
    pub const NO_SHARE: Rules = Rules { repay_divisor: 4, share: false };
    /// As it was at f4553d66: repaid one for one, and no count of the share.
    pub const F4553D66: Rules = Rules { repay_divisor: 1, share: false };
}

/// How a banner was hidden, or gone, since this was last said.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Missed {
    pub times: u32,
    /// The most looks in a row that did not see it.
    pub in_a_row: u32,
    /// It was hidden when its session ended.
    pub to_the_end: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Look {
    Shown,
    /// It is there, but hidden, covered or off the screen.
    Hidden,
    /// It is in plain sight, but its window does not answer.
    Silent,
    /// Its process or its window is gone.
    Gone,
    /// Windows shows its secure desktop: the look says nothing either way. It neither adds to the time the banner was unseen nor takes any
    /// off, so that ending and starting the secure desktop again and again gains nothing.
    Passing,
}

/// A rectangle in pixels: left, top, right, bottom.
pub type Rect = [i32; 4];

/// What the platform sees of a banner.
#[derive(Clone, Debug)]
pub struct Seen {
    /// The desktop on the screen is Windows' own secure one, not the user's, or was a moment ago ([`SecureSeen`]).
    pub secure: bool,
    /// Not on it now, but the look came so soon after one that was that the user's desktop may not be painted again ([`SecureSeen`]).
    pub lingering: bool,
    pub running: bool,
    /// `None`: it has no window.
    pub window: Option<Window>,
}

#[derive(Clone, Debug)]
pub struct Window {
    pub answers: bool,
    /// Visible, drawn opaque, and on the desktop that is shown.
    pub visible: bool,
    pub at: Rect,
    pub screen: Rect,
    /// Where the visible windows above it are.
    pub above: Vec<Rect>,
    /// How many of the points looked at on the screen have the banner's colour, and of how many. A window above can draw nothing,
    /// as the Start menu's does, and a banner can be there and be blank.
    pub painted: (usize, usize),
    /// It was somewhere else, or of another size, once those points had been read: they need not be its own.
    pub moved: bool,
}

/// The share of its points that must show the banner when a window lies over it: the rest is its text and its button.
const PAINTED: (usize, usize) = (1, 2);

/// The share when nothing lies over it. Less: the longest texts and the button on a tall screen leave little more than half, and one that was
/// never painted shows none.
const PAINTED_ALONE: (usize, usize) = (1, 4);

/// The banner's unit of size, in pixels, on a screen this wide and high: every length of it is a number of these.
pub fn unit(width: i32, height: i32) -> f64 {
    f64::from(width) / 100. * if height > width { 2.2 } else { 1. }
}

/// The least width and height of a banner, in units. The smallest is the folded tag, 3 high, with a name and a time. One made smaller is not the
/// banner's doing, and can't be read.
const LEAST: (f64, f64) = (8., 2.8);

/// How long a look counts as made on Windows' secure desktop after it was last seen. The desktop does not switch in an instant: the user's
/// desktop is left unpainted for a moment on the way there and on the way back, and a look made then (about a quarter of a second at each
/// Ctrl+Alt+Del was logged) found the banner blank under a pile of windows that were not its own. Short, so that a banner that is really
/// hidden once the secure desktop is gone is still hidden.
pub const SECURE_GRACE: Duration = Duration::from_millis(500);

/// Whether a look was made while Windows showed its secure desktop (the Ctrl+Alt+Del page, the sign-in or lock screen, an administrator's prompt).
/// One question asked at the start of a look is not enough: the look reads windows and pixels for as long as 150 ms, and the desktop can switch
/// in the middle of it. So it is asked before and after, and a look that follows closely on one that saw it counts too.
#[derive(Default)]
pub struct SecureSeen {
    last: Option<Instant>,
}

/// Where a look was made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Desktop {
    /// The user's.
    Own,
    /// Windows' secure desktop, at the start or the end of the look.
    Secure,
    /// The user's, within [`SECURE_GRACE`] of a look on the secure one.
    Lingering,
}

impl SecureSeen {
    /// `before` and `after` are the answers asked at the start and at the end of one look, and `now` is the end.
    pub fn judge(&mut self, before: bool, after: bool, now: Instant) -> Desktop {
        if before || after {
            self.last = Some(now);
            return Desktop::Secure;
        }
        if self.last.is_some_and(|t| now.saturating_duration_since(t) < SECURE_GRACE) {
            Desktop::Lingering
        } else {
            Desktop::Own
        }
    }
}

impl Window {
    fn painted(&self, least: (usize, usize)) -> bool {
        self.painted.0 > 0 && self.painted.0 * least.1 >= self.painted.1 * least.0
    }

    /// A window above it lies over part of it.
    pub fn covered(&self) -> bool {
        self.above.iter().any(|o| meet(*o, self.at))
    }
}

impl Seen {
    /// For a banner that has just started: what it shows has been painted, or can't be looked at. One that is covered is put right later.
    pub fn drawn(&self) -> bool {
        self.secure || self.window.as_ref().is_some_and(|w| w.covered() || w.painted(PAINTED_ALONE))
    }

    pub fn judge(&self) -> Look {
        let Some(w) = self.window.as_ref().filter(|_| self.running) else {
            return Look::Gone;
        };
        if self.secure {
            return Look::Passing; // the user's desktop, where it is, is not the one on the screen
        }
        // Just after it, the user's desktop may not be painted yet: a look that finds the banner hidden is a hidden look like any other (said,
        // counted, raised, added to the unseen time, and the session ended for it), at the cost of a look that finds it well being neutral.
        // So a loop that goes back to the secure desktop within the grace can't keep the banner covered without end.
        match (self.ordinary(w), self.lingering) {
            (Look::Hidden, _) => Look::Hidden,
            (Look::Silent, true) => Look::Silent, // a frozen banner still counts toward its limit
            (_, true) => Look::Passing,
            (look, false) => look,
        }
    }

    /// What an ordinary look at its window finds, on the user's desktop.
    fn ordinary(&self, w: &Window) -> Look {
        let [l, t, r, b] = w.at;
        let on_screen = l < r && t < b && l >= w.screen[0] && t >= w.screen[1] && r <= w.screen[2] && b <= w.screen[3];
        let u = unit(w.screen[2] - w.screen[0], w.screen[3] - w.screen[1]);
        let small = f64::from(r - l) < u * LEAST.0 || f64::from(b - t) < u * LEAST.1;
        let blank = !w.painted(if w.covered() { PAINTED } else { PAINTED_ALONE });
        if !w.visible || !on_screen || small || blank {
            Look::Hidden
        } else if !w.answers {
            Look::Silent
        } else {
            Look::Shown
        }
    }

    /// What `see` sees of a banner. One that is hidden with nothing over it, or that folds, opens or goes to the other edge during the look, is
    /// looked at once more: for a moment it has its new size and is not drawn yet. The second look counts whatever it finds, so one that stays
    /// blank or goes on moving is hidden. `see` waits before the second look, for the drawing and the screen's next picture.
    pub fn settled(mut see: impl FnMut() -> Seen) -> Seen {
        let seen = see();
        if seen.judge() == Look::Hidden && seen.window.as_ref().is_some_and(|w| w.moved || !w.covered()) {
            return see();
        }
        seen
    }

    /// For a banner at the top edge: no window above it lies where it would be at the foot. The band is as wide there; the tag is in the
    /// opposite corner.
    pub fn foot_clear(&self) -> bool {
        self.window.as_ref().is_some_and(|w| {
            let [l, t, r, b] = w.at;
            let foot = [w.screen[2] - r, w.screen[3] - b, w.screen[2] - l, w.screen[3] - t];
            !self.secure && !w.above.iter().any(|o| meet(*o, foot))
        })
    }
}

/// Whether two rectangles overlap.
pub fn meet(a: Rect, b: Rect) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

struct Up<B> {
    notice: Notice,
    banner: B,
    /// The session's connections (a desktop and a file connection can share a session id): one banner for them all.
    conns: usize,
    /// When it was last looked at, what was seen, and for how long it has not been shown. Time it is shown takes that down again and no
    /// faster, so one that keeps going away is not back.
    looked: (Instant, Look),
    unseen: Duration,
    /// The same for a banner that is in plain sight but doesn't answer.
    silent: Duration,
    /// Since when it has been seen as it is now, at the edge where it is now.
    same: Option<Instant>,
    /// It was told to go to the top edge, then.
    top: Option<Instant>,
    /// At the top edge: since when the foot has been clear.
    clear: Option<Instant>,
    /// When it last went back to the foot.
    back: Option<Instant>,
    /// The foot only seemed clear the last time.
    doubt: bool,
    /// It was sent to the other edge since it was last seen.
    moved: bool,
    restarting: bool,
    /// Its session has been told to end.
    ending: bool,
    /// Looks in a row that have not seen it, what has not been said of them ([`BannerLauncher::missed`]), and when that was last said.
    hidden: u32,
    missed: Missed,
    said: Option<Instant>,
    /// The recent looks, with whether each found it hidden (not those on the secure desktop), for [`Rules::share`].
    looks: VecDeque<(Instant, bool)>,
    /// When a look last found it hidden, and how often a look found it shown again within [`FLICKER`] of that.
    last_hidden: Option<Instant>,
    flickers: u32,
}

impl<B> Up<B> {
    fn new(notice: Notice, banner: B) -> Self {
        Self {
            notice,
            banner,
            conns: 1,
            looked: (Instant::now(), Look::Shown),
            unseen: Duration::ZERO,
            silent: Duration::ZERO,
            same: None,
            top: None,
            clear: None,
            back: None,
            doubt: false,
            moved: false,
            restarting: false,
            ending: false,
            hidden: 0,
            missed: Missed::default(),
            said: None,
            looks: VecDeque::new(),
            last_hidden: None,
            flickers: 0,
        }
    }

    /// Takes in a look for the share of them that found it hidden: true when [`SHARE_OF`] or more of the looks in the window did. The window is
    /// the last [`SHARE_WINDOW`], or the last [`SHARE_FROM`] looks if that is fewer (none older than [`SHARE_MAX_AGE`]), and it is judged only
    /// when it holds [`SHARE_FROM`] looks that span [`SHARE_SPAN`]. A look on the secure desktop is no look.
    fn share(&mut self, look: Look, now: Instant) -> bool {
        let hidden = match look {
            Look::Passing => return false,
            Look::Hidden | Look::Gone => true,
            Look::Shown | Look::Silent => false,
        };
        self.looks.push_back((now, hidden));
        let age = |t: &Instant| now.saturating_duration_since(*t);
        while self.looks.front().is_some_and(|(t, _)| age(t) > SHARE_MAX_AGE || (age(t) > SHARE_WINDOW && self.looks.len() > SHARE_FROM)) {
            self.looks.pop_front();
        }
        let n = self.looks.iter().filter(|(_, h)| *h).count();
        let span = self.looks.front().map_or(Duration::ZERO, |(t, _)| age(t));
        self.looks.len() >= SHARE_FROM && span >= SHARE_SPAN && n * SHARE_OF.1 >= self.looks.len() * SHARE_OF.0
    }

    /// A look found it shown: whether that is within [`FLICKER`] of one that found it hidden.
    fn flickered(&mut self, look: Look, now: Instant) -> bool {
        match look {
            Look::Hidden | Look::Gone => {
                self.last_hidden = Some(now);
                false
            }
            Look::Shown if self.last_hidden.take().is_some_and(|t| now.saturating_duration_since(t) <= FLICKER) => {
                self.flickers += 1;
                true
            }
            _ => false,
        }
    }

    /// What there is to say now of the looks that didn't see it, `look` being the latest.
    fn missed(&mut self, look: Look, now: Instant) -> Option<Missed> {
        if look == Look::Passing {
            return None; // says nothing of the looks before it, or after
        }
        if matches!(look, Look::Hidden | Look::Gone) {
            self.hidden += 1;
            self.missed.times += u32::from(self.hidden == 1);
            self.missed.in_a_row = self.missed.in_a_row.max(self.hidden);
            return None;
        }
        self.hidden = 0;
        if self.missed.times == 0 || self.said.is_some_and(|s| now.saturating_duration_since(s) < Duration::from_secs(1)) {
            return None;
        }
        self.said = Some(now);
        Some(std::mem::take(&mut self.missed))
    }

    /// Takes in what is seen of it now, and says for how long it has been so.
    fn saw(&mut self, look: Look, now: Instant, rules: Rules) -> Duration {
        let (at, was) = std::mem::replace(&mut self.looked, (now, look));
        let since = now.saturating_duration_since(at);
        match was {
            Look::Shown => {
                self.unseen = self.unseen.saturating_sub(since / rules.repay_divisor);
                self.silent = self.silent.saturating_sub(since / rules.repay_divisor);
            }
            Look::Silent => self.silent += since,
            Look::Hidden | Look::Gone => self.unseen += since,
            Look::Passing => {}
        }
        if look != was {
            self.same = None;
        }
        now.saturating_duration_since(*self.same.get_or_insert(now))
    }

    /// The edge it should go to now, if not the one it is at: true is the top. `same` is for how long it has looked as it does.
    fn moves(&mut self, look: Look, same: Duration, now: Instant, foot_clear: impl FnOnce(&B) -> bool) -> Option<bool> {
        let top = match (look, self.top) {
            (Look::Hidden, at) if same >= MOVE_AFTER => at.is_none(),
            (Look::Shown, Some(since)) => {
                let clear = foot_clear(&self.banner).then(|| *self.clear.get_or_insert(now));
                self.clear = clear;
                let sure = !self.doubt && clear.is_some_and(|c| now.saturating_duration_since(c) >= CLEAR_FOR);
                if !sure && now.saturating_duration_since(since) < TRY_FOOT_EVERY {
                    return None;
                }
                false
            }
            _ => return None,
        };
        if top {
            self.doubt = self.back.is_some_and(|b| now.saturating_duration_since(b) < TOO_SOON);
        } else {
            self.back = Some(now);
        }
        self.top = top.then_some(now);
        (self.same, self.clear) = (None, None);
        Some(top)
    }
}

/// What was said of sessions whose banner is not up yet, at most this many.
const MAX_EARLY: usize = 64;

struct Shown<B> {
    up: HashMap<[u8; 16], Up<B>>,
    early: HashMap<[u8; 16], (Who, u32, Instant)>,
    /// The banner that says the last session has ended, and until when.
    leaving: Option<(B, Instant)>,
}

/// One banner for each session.
pub struct BannerSink<L: BannerLauncher> {
    launcher: L,
    rules: Rules,
    shown: Mutex<Shown<L::Banner>>,
}

impl<L: BannerLauncher> BannerSink<L> {
    pub fn new(launcher: L) -> Self {
        Self::with_rules(launcher, Rules::NOW)
    }

    /// For the tests that compare with the rules of f4553d66.
    pub fn with_rules(launcher: L, rules: Rules) -> Self {
        Self {
            launcher,
            rules,
            shown: Mutex::new(Shown {
                up: HashMap::new(),
                early: HashMap::new(),
                leaving: None,
            }),
        }
    }
}

impl<L: BannerLauncher> BannerSink<L> {
    /// What has not been said yet of a banner whose session has ended.
    fn last_words(&self, u: Up<L::Banner>) -> Up<L::Banner> {
        if u.missed.times > 0 || u.hidden > 0 {
            self.launcher.missed(Missed { to_the_end: u.hidden > 0, ..u.missed });
        }
        u
    }
}

// A banner is launched and taken down outside the lock: another session's end must not wait for it.
impl<L: BannerLauncher> NoticeSink for BannerSink<L> {
    fn session_started(&self, session_id: [u8; 16], mut notice: Notice) -> bool {
        {
            let mut s = self.shown.lock().unwrap();
            if let Some(u) = s.up.get_mut(&session_id) {
                u.conns += 1;
                return true;
            }
            if let Some((who, left, at)) = s.early.remove(&session_id) {
                notice.describe(who, left, at.max(notice.started));
            }
        }
        let ended = self.shown.lock().unwrap().leaving.take();
        drop(ended); // "Nobody is connected" is about to be untrue
        let Some(banner) = self.launcher.launch(&notice) else {
            return false;
        };
        let mut spare = None;
        let said = {
            let mut s = self.shown.lock().unwrap();
            match s.up.get_mut(&session_id) {
                Some(u) => {
                    u.conns += 1;
                    spare = Some(banner);
                }
                None => {
                    s.up.insert(session_id, Up::new(notice, banner));
                }
            }
            s.early.remove(&session_id) // said while the banner was coming up
        };
        drop(spare);
        if let Some((who, left, _)) = said {
            self.describe(session_id, who, left);
        }
        true
    }

    fn describe(&self, session_id: [u8; 16], who: Who, left: u32) {
        let now = Instant::now();
        let mut s = self.shown.lock().unwrap();
        let Some(u) = s.up.get_mut(&session_id) else {
            if s.early.len() >= MAX_EARLY {
                s.early.clear();
            }
            s.early.insert(session_id, (who, left, now));
            return;
        };
        if u.notice.who == who {
            return; // a Player that restarted says it again
        }
        u.notice.describe(who, left, now);
        self.launcher.say(&u.banner, &u.notice);
    }

    fn check(&self, now: Instant) -> Check {
        let mut c = Check::default();
        let mut shown = self.shown.lock().unwrap();
        for (id, u) in shown.up.iter_mut() {
            if self.launcher.pressed(&u.banner) {
                c.pressed.push((*id, !std::mem::replace(&mut u.ending, true)));
            }
            let look = self.launcher.look(&u.banner);
            let same = u.saw(look, now, self.rules);
            if let Some(m) = u.missed(look, now) {
                self.launcher.missed(m);
            }
            let moves = u.moves(look, same, now, |b| self.launcher.foot_clear(b));
            if let Some(top) = moves {
                self.launcher.place(&u.banner, top);
            }
            let flicker = u.flickered(look, now);
            let spread = u.share(look, now) && self.rules.share;
            if flicker {
                self.launcher.flicker(u.flickers);
            }
            if look == Look::Shown {
                u.moved = false;
                continue;
            }
            if look == Look::Passing {
                continue; // on the secure desktop: it is not asked to move, or raised, or ended for what that shows
            }
            // One that is sent to the other edge for the first time is looked at there too, however late this look came.
            let first = moves.is_some() && !u.moved;
            u.moved |= moves.is_some();
            let unseen = (u.unseen >= BACK_WITHIN || spread) && !first;
            if unseen || u.silent >= ANSWERS_WITHIN {
                c.end.push((*id, !std::mem::replace(&mut u.ending, true)));
            } else if look == Look::Hidden {
                self.launcher.raise(&u.banner);
            } else if !u.restarting && (look == Look::Gone || same >= SILENT_FOR) {
                u.restarting = true;
                c.restart.push(*id);
            }
        }
        let late = if shown.leaving.as_ref().is_some_and(|(_, until)| now >= *until) { shown.leaving.take() } else { None };
        drop(shown);
        drop(late);
        c
    }

    fn restart(&self, session_id: [u8; 16]) {
        let Some(notice) = self.shown.lock().unwrap().up.get(&session_id).map(|u| u.notice.clone()) else {
            return;
        };
        let banner = self.launcher.launch(&notice);
        let old = match self.shown.lock().unwrap().up.get_mut(&session_id) {
            None => banner, // ended meanwhile
            Some(u) => {
                u.restarting = false;
                u.same = None;
                banner.map(|b| {
                    if u.top.is_some() {
                        self.launcher.place(&b, true);
                    }
                    if u.notice != notice {
                        self.launcher.say(&b, &u.notice); // described meanwhile
                    }
                    std::mem::replace(&mut u.banner, b)
                })
            }
        };
        drop(old);
    }

    fn session_ended(&self, session_id: [u8; 16]) {
        let gone = {
            let mut s = self.shown.lock().unwrap();
            s.early.remove(&session_id);
            match s.up.get_mut(&session_id) {
                Some(u) if u.conns > 1 => {
                    u.conns -= 1;
                    None
                }
                _ => match s.up.remove(&session_id).map(|u| self.last_words(u)) {
                    Some(u) if s.up.is_empty() => {
                        self.launcher.over(&u.banner);
                        // It goes by itself; this is for one that doesn't.
                        s.leaving.replace((u.banner, Instant::now() + ENDED_FOR + Duration::from_secs(1))).map(|(b, _)| b)
                    }
                    u => u.map(|u| u.banner),
                },
            }
        };
        drop(gone);
    }
}

/// What a banner says when Mestra has not said who it is.
pub const SOMEONE: &str = "Someone is connected remotely";

/// The banner's first line, and all that the corner tag says beside the time.
pub fn headline(controlling: bool, who: &Who) -> String {
    let doing = if controlling { "controlling" } else { "viewing" };
    let name = if who.name.is_empty() { "Someone" } else { &who.name };
    match (who.name.is_empty(), who.org.is_empty()) {
        (true, true) => SOMEONE.to_owned(),
        (false, true) => format!("{name} is {doing} this screen"),
        (_, false) => format!("{name} from {} is {doing} this screen", who.org),
    }
}

/// The corner tag: the person without their organisation, as it is small, and on a narrow screen not what they do. The time is beside it.
pub fn tag(controlling: bool, who: &Who, narrow: bool) -> String {
    let short = Who {
        name: who.name.clone(),
        org: if who.name.is_empty() { who.org.clone() } else { String::new() },
        note: String::new(),
    };
    if narrow && !short.name.is_empty() {
        return format!("{} is connected", short.name);
    }
    headline(controlling, &short)
}

/// The button, and what the banner says once its session has ended and no other is open.
pub const END_NOW: &str = "End now";
pub const ENDED: [&str; 2] = ["The remote session has ended", "Nobody is connected to this screen."];

/// The banner's second line. `ends` is the time of day it ends by.
pub fn detail(secs: u64, ends: &str, note: &str) -> String {
    joined(format!("Connected {} \u{b7} ends by {ends}", ran(secs)), note)
}

/// The same line for a screen whose clock and time zone are not known to be right: how long is left at the most, in whole minutes, rounded up.
pub fn detail_within(secs: u64, left: u64, note: &str) -> String {
    let left = ran(left.div_ceil(60).max(1) * 60);
    joined(format!("Connected {} \u{b7} ends within {left}", ran(secs)), note)
}

fn joined(line: String, note: &str) -> String {
    if note.is_empty() {
        line
    } else {
        format!("{line} \u{b7} {note}")
    }
}

/// How long it has run, in whole minutes: each new text is a new picture to send to the viewer.
pub fn ran(secs: u64) -> String {
    let some = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    match (secs / 3600, secs / 60 % 60) {
        (0, 0) => "less than a minute".to_owned(),
        (0, m) => some(m, "minute"),
        (h, 0) => some(h, "hour"),
        (h, m) => format!("{} {}", some(h, "hour"), some(m, "minute")),
    }
}

/// The banner folds to a corner tag after this long.
pub const FOLD_AFTER_SECS: u32 = 10;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    /// Keeps the notices whose banner is up, in the order they came.
    #[derive(Clone, Default)]
    struct Fake {
        broken: Arc<Mutex<bool>>,
        /// What each banner shows: read from the line it was sent, as the real one does.
        live: Arc<Mutex<Vec<(u32, Banner)>>>,
        made: Arc<Mutex<u32>>,
        /// What is seen of every banner that is there.
        seen: Arc<Mutex<Option<Look>>>,
        raised: Arc<Mutex<u32>>,
        /// What covers each edge, in place of `seen`: the foot, then the top.
        covered: Arc<Mutex<[bool; 2]>>,
        /// The foot seems clear, whatever covers it.
        seems_clear: Arc<Mutex<bool>>,
        /// Those at the top edge, and how often any was sent to either.
        top: Arc<Mutex<(Vec<u32>, u32)>>,
        pressed: Arc<Mutex<Vec<u32>>>,
        over: Arc<Mutex<Vec<u32>>>,
        missed: Arc<Mutex<Vec<(u32, u32, bool)>>>,
        /// The last count of flickers said.
        flickers: Arc<Mutex<u32>>,
    }
    struct FakeBanner(Fake, u32);
    impl Drop for FakeBanner {
        fn drop(&mut self) {
            self.0.live.lock().unwrap().retain(|(id, _)| *id != self.1);
        }
    }
    impl BannerLauncher for Fake {
        type Banner = FakeBanner;
        fn launch(&self, n: &Notice) -> Option<FakeBanner> {
            if *self.broken.lock().unwrap() {
                return None;
            }
            let mut id = self.made.lock().unwrap();
            *id += 1;
            self.live.lock().unwrap().push((*id, shown(n)));
            Some(FakeBanner(self.clone(), *id))
        }
        fn say(&self, b: &FakeBanner, n: &Notice) {
            if let Some((_, s)) = self.live.lock().unwrap().iter_mut().find(|(id, _)| *id == b.1) {
                *s = shown(n);
            }
        }
        fn look(&self, b: &FakeBanner) -> Look {
            match self.live.lock().unwrap().iter().any(|(id, _)| *id == b.1) {
                true if self.covered.lock().unwrap()[usize::from(self.at_top(b.1))] => Look::Hidden,
                true => self.seen.lock().unwrap().unwrap_or(Look::Shown),
                false => Look::Gone,
            }
        }
        fn raise(&self, _: &FakeBanner) {
            *self.raised.lock().unwrap() += 1;
        }
        fn place(&self, b: &FakeBanner, top: bool) {
            let mut t = self.top.lock().unwrap();
            t.0.retain(|id| *id != b.1);
            t.0.extend(top.then_some(b.1));
            t.1 += 1;
        }
        fn foot_clear(&self, _: &FakeBanner) -> bool {
            !self.covered.lock().unwrap()[0] || *self.seems_clear.lock().unwrap()
        }
        fn pressed(&self, b: &FakeBanner) -> bool {
            self.pressed.lock().unwrap().contains(&b.1)
        }
        fn over(&self, b: &FakeBanner) {
            self.over.lock().unwrap().push(b.1);
        }
        fn missed(&self, m: Missed) {
            self.missed.lock().unwrap().push((m.times, m.in_a_row, m.to_the_end));
        }
        fn flicker(&self, times: u32) {
            *self.flickers.lock().unwrap() = times;
        }
    }
    fn shown(n: &Notice) -> Banner {
        let now = Instant::now();
        Banner::parse(&n.line(now), now).unwrap()
    }
    impl Fake {
        fn at_top(&self, id: u32) -> bool {
            self.top.lock().unwrap().0.contains(&id)
        }
        /// The names on the banners of open sessions.
        fn names(&self) -> Vec<String> {
            let over = self.over.lock().unwrap();
            self.live.lock().unwrap().iter().filter(|(id, _)| !over.contains(id)).map(|(_, n)| n.who.name.clone()).collect()
        }
    }
    fn notice() -> Notice {
        Notice {
            mode: NoticeMode::Always,
            controlling: false,
            started: Instant::now(),
            lasts: 3600,
            stays: 3660,
            who: Who::default(),
        }
    }
    fn who(name: &str) -> Who {
        Who { name: name.into(), ..Default::default() }
    }

    #[test]
    fn a_session_has_one_banner_until_its_last_connection_ends() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        assert!(s.session_started([1; 16], notice()) && s.session_started([2; 16], notice()));
        assert!(s.session_started([1; 16], notice()));
        assert_eq!(f.names().len(), 2);
        s.session_ended([1; 16]);
        assert_eq!(f.names().len(), 2, "another connection is left");
        s.session_ended([1; 16]);
        s.session_ended([1; 16]); // ending twice is harmless
        assert_eq!(f.names().len(), 1);
        s.session_ended([2; 16]);
        assert!(f.names().is_empty());
        *f.broken.lock().unwrap() = true;
        assert!(!s.session_started([3; 16], notice()));
        assert!(!NoNotice.session_started([3; 16], notice()));
    }

    #[test]
    fn a_banner_says_who_it_is_once_mestra_has() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        assert!(s.session_started([1; 16], notice()));
        assert_eq!(f.names(), [""]);
        s.describe([1; 16], who("Priya Nair"), 60);
        assert_eq!((f.names(), *f.made.lock().unwrap()), (vec!["Priya Nair".to_owned()], 1), "the same one");
        let lasts = f.live.lock().unwrap()[0].1.lasts;
        assert!((60..3600).contains(&lasts), "Mestra's end is nearer");
        s.describe([1; 16], who("Priya Nair"), 5);
        assert_eq!(f.live.lock().unwrap()[0].1.lasts, lasts, "said again by a Player that restarted");
        // Gone when it is described: the one that is put back says it.
        f.live.lock().unwrap().clear();
        s.describe([1; 16], who("Another"), 60);
        assert_eq!(s.check(Instant::now()).restart, [[1; 16]]);
        s.restart([1; 16]);
        assert_eq!(f.names(), ["Another"]);
        s.session_ended([1; 16]);
        assert!(f.names().is_empty());
        // Said before the banner is up; and of a session that never comes.
        for i in 0..=MAX_EARLY as u8 {
            s.describe([100 + i; 16], who("Nobody"), 60);
        }
        s.describe([4; 16], who("Olive Owner"), 60);
        assert!(f.names().is_empty() && s.shown.lock().unwrap().early.len() <= MAX_EARLY);
        assert!(s.session_started([4; 16], notice()));
        assert_eq!(f.names(), ["Olive Owner"]);
    }

    /// The screen's clock plays no part, and Mestra's end is not the banner's: it stays until the session has really ended.
    #[test]
    fn a_banner_stays_for_the_whole_session_by_elapsed_time_alone() {
        let mut n = notice();
        let at = n.started + Duration::from_secs(100);
        n.describe(who("Priya Nair"), 60, at);
        let b = Banner::parse(&n.line(at), at).unwrap();
        assert_eq!((b.who.name.as_str(), b.controlling, b.secs(at), b.left(at)), ("Priya Nair", false, 100, Duration::from_secs(60)));
        let after = |s: u64| at + Duration::from_secs(s);
        assert_eq!((b.secs(after(8)), b.left(after(8)), b.left(after(61))), (108, Duration::from_secs(52), Duration::ZERO));
        // The end it works out is the same moment whenever it is asked, or the banner would change its text back and forth.
        let ends = |ms: u64| Duration::from_millis(ms) + b.left(at + Duration::from_millis(ms));
        assert!((0..60_000).step_by(7).all(|ms| ends(ms) == ends(0)));
        assert!(!b.over(after(1)) && !b.over(after(61)) && !b.over(after(3600)), "the session may still be open");
        assert!(b.over(after(3660)));
        assert!(Banner::parse(&n.line(at)[2..], at).is_none());
    }

    /// From the Player's line to the banner, whole, at the greatest lengths Mestra allows and in letters of up to four bytes.
    #[test]
    fn the_longest_texts_reach_the_banner() {
        for letter in ["n", "\u{5d0}", "\u{738b}", "\u{1d504}"] {
            let w = Who { name: letter.repeat(MAX_NAME), org: letter.repeat(MAX_ORG), note: letter.repeat(MAX_NOTE) };
            let [name, org, note] = w.encode();
            let line = format!("SESSION 0b0c0d0e-1111-4222-8333-444455556666 86400 86400 {name} {org} {note}");
            let Some(crate::control::Command::Session(id, d)) = crate::control::parse(&line, 0) else {
                panic!("the host refused {} bytes", line.len());
            };
            let f = Fake::default();
            let s = BannerSink::new(f.clone());
            assert!(s.session_started(id, notice()));
            s.describe(id, d.who, d.left);
            assert_eq!(f.live.lock().unwrap()[0].1.who, w);
        }
        assert!(ARG.len() < 10, "nothing of it is on a command line");
    }

    #[test]
    fn a_banner_that_goes_away_comes_back_or_its_session_ends() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let at = Instant::now();
        let after = |ms: u64| at + Duration::from_millis(ms);
        let kill = || f.live.lock().unwrap().clear();
        let id = [1; 16];
        let restart = || Check { restart: vec![id], ..Default::default() };
        assert!(s.session_started(id, notice()));
        s.describe(id, who("Priya Nair"), 60);
        assert_eq!(s.check(at), Check::default());
        // Gone: back at once, with the same words, and asked for once.
        kill();
        assert_eq!(s.check(after(250)), restart());
        assert_eq!(s.check(after(500)), Check::default(), "one is on its way");
        s.restart(id);
        assert_eq!(f.names(), ["Priya Nair"]);
        assert_eq!(s.check(after(2_250)), Check::default());
        // Much later again, with a launcher that fails: tried again, then the session ends.
        kill();
        *f.broken.lock().unwrap() = true;
        assert_eq!(s.check(after(60_000)), restart());
        s.restart(id);
        assert_eq!(s.check(after(60_250)), restart());
        assert_eq!(s.check(after(61_999)), Check::default(), "still starting");
        assert_eq!(s.check(after(62_000)), Check { end: vec![(id, true)], ..Default::default() });
        s.session_ended(id);
        *f.broken.lock().unwrap() = false;
        s.restart(id); // what was starting comes up too late
        assert!(f.names().is_empty());
        assert_eq!(s.check(after(63_000)), Check::default());
        // One that comes back only to go again is not back.
        assert!(s.session_started(id, notice()));
        for ms in [70_000, 70_500, 71_000, 71_500] {
            kill();
            assert_eq!(s.check(after(ms)), restart());
            s.restart(id);
        }
        kill();
        assert_eq!(s.check(after(72_000)).end, [(id, true)]);
    }

    #[test]
    fn a_banner_that_is_not_seen_is_put_back_or_its_session_ends() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let at = Instant::now();
        let after = |ms: u64| at + Duration::from_millis(ms);
        let see = |l: Look| *f.seen.lock().unwrap() = Some(l);
        let id = [1; 16];
        assert!(s.session_started(id, notice()));
        // Covered for a moment: raised, and nothing else.
        see(Look::Hidden);
        assert_eq!((s.check(at), *f.raised.lock().unwrap()), (Check::default(), 1));
        see(Look::Shown);
        assert_eq!((s.check(after(250)), *f.raised.lock().unwrap()), (Check::default(), 1));
        // Covered again, and put back on top each time.
        for i in 1..100 {
            see(if i % 10 == 0 { Look::Hidden } else { Look::Shown });
            assert_eq!(s.check(after(250 + i * 250)), Check::default(), "{i}");
        }
        // Kept covered: raised each time, then the session ends: at two seconds, or sooner, when a quarter of the looks in 10 s found it hidden.
        see(Look::Hidden);
        let mut ended = None;
        for ms in (30_000..32_500).step_by(250) {
            let c = s.check(after(ms));
            if !c.end.is_empty() {
                ended = Some((ms, c.end));
                break;
            }
        }
        let (ms, end) = ended.expect("it ends");
        assert!(ms <= 32_000, "{ms}");
        assert_eq!(end, [(id, true)]);
        assert_eq!(s.check(after(ms + 250)).end, [(id, false)], "said again, and logged once");
    }

    #[test]
    fn it_is_said_how_often_a_banner_was_hidden_and_for_how_many_looks() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let mut at = Instant::now();
        assert!(s.session_started([1; 16], notice()));
        let mut look = |looks: &str| {
            for c in looks.chars() {
                at += Duration::from_millis(250);
                *f.seen.lock().unwrap() = Some(if c == 'h' { Look::Hidden } else { Look::Shown });
                assert!(s.check(at).end.is_empty());
            }
            std::mem::take(&mut *f.missed.lock().unwrap())
        };
        assert_eq!(look("ssss"), []);
        assert_eq!(look("h"), [], "not over yet");
        assert_eq!(look("s"), [(1, 1, false)], "at once when it is no longer hidden");
        assert_eq!(look("hhs"), [], "within a second of the last");
        assert_eq!(look("hs"), [(2, 2, false)], "what came meanwhile is said then");
        assert_eq!(look("ssssss"), [], "once");
        assert_eq!(look("hshhh"), [(1, 1, false)]);
        s.session_ended([1; 16]);
        assert_eq!(*f.missed.lock().unwrap(), [(1, 3, true)], "and the last at the end");
        assert!(s.session_started([2; 16], notice()));
        s.session_ended([2; 16]);
        assert_eq!(f.missed.lock().unwrap().len(), 1, "nothing to say of one that was always seen");
        // Hidden, then gone: it is not back yet.
        assert!(s.session_started([3; 16], notice()));
        for look in [Look::Hidden, Look::Gone, Look::Gone] {
            at += Duration::from_millis(250);
            *f.seen.lock().unwrap() = Some(look);
            s.check(at);
        }
        assert_eq!(f.missed.lock().unwrap().len(), 1, "a banner that is gone can't be seen");
        *f.seen.lock().unwrap() = Some(Look::Shown);
        s.check(at + Duration::from_millis(250));
        assert_eq!(f.missed.lock().unwrap()[1..], [(1, 3, false)]);
    }

    /// Looks four times a second for `ms`, and says how long it took until the session was to end, if it was.
    fn look_for(s: &BannerSink<Fake>, from: &mut Instant, ms: u64) -> Option<u64> {
        (0..ms / 250).find_map(|i| {
            *from += Duration::from_millis(250);
            (!s.check(*from).end.is_empty()).then_some((i + 1) * 250)
        })
    }

    /// Someone with Control opens the secure desktop and closes it again and again over a notice that a window covers. Time on the secure
    /// desktop, and the looks just after it, neither repay the time it was unseen (a `Shown` look would) nor add to it: the session ends no
    /// later than for a window that stays over it, counting only the looks that found it hidden.
    #[test]
    fn a_loop_of_the_secure_desktop_over_a_covered_notice_gains_nothing() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let mut at = Instant::now();
        let id = [1; 16];
        assert!(s.session_started(id, notice()));
        let mut hidden_ms = 0;
        let mut ended = None;
        'cycles: for _ in 0..50 {
            // Four looks over the covered notice, then two on the secure desktop, then two just after it, still covered.
            for look in [Look::Hidden; 4].into_iter().chain([Look::Passing; 2]).chain([Look::Hidden; 2]) {
                *f.seen.lock().unwrap() = Some(look);
                at += Duration::from_millis(250);
                if look == Look::Hidden {
                    hidden_ms += 250;
                }
                if !s.check(at).end.is_empty() {
                    ended = Some(hidden_ms);
                    break 'cycles;
                }
            }
        }
        let ended = ended.expect("the session ends");
        assert!(ended <= 2_250, "ended after {ended} ms of looks that found it hidden");
    }

    /// When the session ends, counting looks 250 ms apart, for a run of looks (`None`: it never ends), under `rules`.
    fn ends_at(rules: Rules, looks: impl Iterator<Item = Look>) -> Option<usize> {
        let f = Fake::default();
        let s = BannerSink::with_rules(f.clone(), rules);
        let mut at = Instant::now();
        assert!(s.session_started([1; 16], notice()));
        for (i, look) in looks.enumerate() {
            *f.seen.lock().unwrap() = Some(look);
            at += Duration::from_millis(250);
            if !s.check(at).end.is_empty() {
                return Some(i);
            }
        }
        None
    }

    /// Every run of looks up to six long, repeated. The session never ends later than at f4553d66 (where a look on the secure desktop counted
    /// as seen, and a shown look repaid time one for one), and it ends for every one where a quarter or more of the looks that count (those not
    /// on the secure desktop) found the notice hidden, which f4553d66 did not for a cover that went away before each look.
    #[test]
    fn no_mix_of_looks_keeps_a_covered_notice_up_longer_than_before_and_a_quarter_hidden_always_ends() {
        use Look::{Hidden, Passing, Shown, Silent};
        let before = |l: Look| if l == Passing { Shown } else { l };
        let kinds = [Shown, Hidden, Passing, Silent];
        let (mut runs, mut newly) = (0, 0);
        for len in 1..=6u32 {
            for n in 0..4usize.pow(len) {
                let pattern: Vec<Look> = (0..len).map(|i| kinds[n / 4usize.pow(i) % 4]).collect();
                let now = ends_at(Rules::NOW, pattern.iter().cycle().take(300).copied());
                let old = ends_at(Rules::F4553D66, pattern.iter().cycle().take(300).map(|l| before(*l)));
                assert!(old.map_or(true, |o| now.is_some_and(|n| n <= o)), "{pattern:?}: now {now:?}, before {old:?}");
                let counted = pattern.iter().filter(|l| **l != Passing).count();
                let hidden = pattern.iter().filter(|l| **l == Hidden).count();
                if counted > 0 && hidden * 4 >= counted {
                    assert!(now.is_some(), "{pattern:?}: {hidden} of {counted} hidden, and it never ends");
                }
                newly += usize::from(now.is_some() && old.is_none());
                runs += 1;
            }
        }
        assert!(runs > 5_000 && newly > 50, "{runs} {newly}");
        // The cover that goes away before each look, and the secure desktop loops, end.
        assert!(ends_at(Rules::NOW, [Hidden, Shown].into_iter().cycle().take(300)).is_some());
        assert_eq!(ends_at(Rules::F4553D66, [Hidden, Shown].into_iter().cycle().take(300)), None, "which f4553d66 never ended");
        assert!(ends_at(Rules::NOW, [Passing, Hidden, Hidden].into_iter().cycle().take(300)).is_some());
        // A look on the secure desktop on its own never ends one.
        assert_eq!(ends_at(Rules::NOW, [Passing].into_iter().cycle().take(300)), None);
    }

    /// An honest session is not ended: one Ctrl+Alt+Del, a toast that covers it for a second, the Start menu opened once, a cover now and then.
    #[test]
    fn an_honest_session_is_not_ended() {
        use Look::{Hidden, Passing, Shown};
        let steady = || std::iter::repeat(Shown).take(40);
        let tail = || std::iter::repeat(Shown).take(200);
        let session = |event: Vec<Look>| steady().chain(event).chain(tail());
        assert_eq!(ends_at(Rules::NOW, session(vec![Passing; 8])), None, "one Ctrl+Alt+Del");
        assert_eq!(ends_at(Rules::NOW, session([vec![Passing; 2], vec![Hidden; 2]].concat())), None, "and its way back");
        assert_eq!(ends_at(Rules::NOW, session(vec![Hidden; 4])), None, "a toast");
        assert_eq!(ends_at(Rules::NOW, session(vec![Hidden; 3])), None, "the Start menu, once");
        let twice = steady().chain([Hidden; 3]).chain(steady()).chain([Hidden; 4]).chain(tail());
        assert_eq!(ends_at(Rules::NOW, twice), None, "two, a while apart");
        let now_and_then = (0..300).map(|i| if i % 10 == 9 { Hidden } else { Shown });
        assert_eq!(ends_at(Rules::NOW, now_and_then), None, "one look in ten");
    }

    /// The Player raises another window above the notice at most once every 10 s (one look in about 40): honest, and never ends a session.
    #[test]
    fn a_window_raised_above_the_notice_once_in_ten_seconds_never_ends_a_session() {
        use Look::{Hidden, Shown};
        for phase in 0..40 {
            let looks = (0..4000).map(|i| if i % 40 == phase { Hidden } else { Shown });
            assert_eq!(ends_at(Rules::NOW, looks), None, "phase {phase}");
        }
    }

    /// A window above the notice every fourth look (a raise about every second) ends it, and so does every cover that is up for a quarter of the
    /// looks or more, within 41 looks (10 s: the window has to fill first); one up for a fifth never does. Looks 250 ms apart.
    #[test]
    fn a_window_above_the_notice_every_fourth_look_ends_a_session_and_every_fifth_does_not() {
        use Look::{Hidden, Shown};
        let every = |n: usize, phase: usize| ends_at(Rules::NOW, (0..4000).map(move |i| if i % n == phase { Hidden } else { Shown }));
        for phase in 0..4 {
            let end = every(4, phase).expect("one in four ends");
            assert!(end <= 41, "one in four, phase {phase}: ended at look {end} (a look is 250 ms)");
        }
        for phase in 0..3 {
            let end = every(3, phase).expect("one in three ends");
            assert!(end <= 41, "one in three, phase {phase}: look {end}");
        }
        for phase in 0..5 {
            assert_eq!(every(5, phase), None, "one in five, phase {phase}");
        }
    }

    /// One honest cover is judged by the two-second rule and no sooner by the share, however early in the session: a 1.5 s cover at the start
    /// does not end it, and a display reset of one to three seconds ends it exactly when two seconds of hidden looks say so.
    #[test]
    fn one_cover_is_judged_by_the_two_second_rule_alone() {
        use Look::{Hidden, Shown};
        for start in 0..60 {
            for hidden in [4usize, 5, 6, 8, 9, 10, 12] {
                let looks = || (0..400).map(move |i| if (start..start + hidden).contains(&i) { Hidden } else { Shown });
                let with = ends_at(Rules::NOW, looks());
                assert_eq!(with, ends_at(Rules::NO_SHARE, looks()), "{hidden} hidden looks from {start}");
                assert_eq!(with.is_some(), hidden >= 9, "{hidden} looks (a second is four; the first one counts from the next look): {with:?}");
            }
        }
    }

    /// A fixed seeded source of the random numbers the host takes from the operating system.
    struct Seeded(u64);
    impl Seeded {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 16) as u32
        }
    }

    /// Whether a cover that knows the old fixed 250 ms timer, and uncovers the notice for 120 ms around each look it expects, is seen: the notice
    /// is hidden except from 20 ms before to 100 ms after each multiple of 250 ms. With fixed looks it is never seen hidden; with random looks it
    /// hides the notice about half of the time, and is ended.
    fn fighter_ends(random: Option<u64>) -> Option<usize> {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let t0 = Instant::now();
        let mut at = t0;
        let mut rng = Seeded(random.unwrap_or(1));
        assert!(s.session_started([1; 16], notice()));
        for i in 0..2000 {
            at += match random {
                Some(_) => look_interval(rng.next()),
                None => Duration::from_millis(250),
            };
            let phase = (at - t0).as_millis() % 250;
            let uncovered = !(20..230).contains(&phase);
            *f.seen.lock().unwrap() = Some(if uncovered { Look::Shown } else { Look::Hidden });
            if !s.check(at).end.is_empty() {
                return Some(i);
            }
        }
        None
    }

    /// A cover that flickers up for 100 to 300 ms and down for 250 to 700 ms (up about 0.3 of the time) over a host whose looks each take
    /// `extra_ms` more than [`look_interval`], as they do under churn on a real PC. Returns when the session ends, in ms from the cover's
    /// start, under the rules now and under the old count rule (a plain window of 10 s, judged at 20 looks; `None`: not within 40 s), and
    /// how many looks a second the host made before the first of them. The old rule is simulated here beside the real one: the two-second
    /// rule alone (a second sink) or a hidden look that the old share judges, whichever is first.
    fn flicker_ends(seed: u64, extra_ms: u64) -> (Option<u128>, Option<u128>, f64) {
        let (f, g) = (Fake::default(), Fake::default());
        let (s, two) = (BannerSink::with_rules(f.clone(), Rules::NOW), BannerSink::with_rules(g.clone(), Rules::NO_SHARE));
        let t0 = Instant::now();
        let mut rng = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..8 {
            rng.next();
        }
        assert!(s.session_started([1; 16], notice()) && two.session_started([1; 16], notice()));
        // The cover's bands: (start, end) of each time it is up, in ms.
        let mut bands = Vec::new();
        let mut t = 0u64;
        while t < 41_000 {
            t += 250 + u64::from(rng.next()) % 451;
            let up = 100 + u64::from(rng.next()) % 201;
            bands.push((t, t + up));
            t += up;
        }
        let (mut at, mut old_looks, mut looks) = (t0, VecDeque::<(Instant, bool)>::new(), 0u32);
        let (mut new_end, mut old_end, mut looks_at_end) = (None, None, 0u32);
        loop {
            at += look_interval(rng.next()) + Duration::from_millis(extra_ms);
            let ms = (at - t0).as_millis() as u64;
            if ms > 40_000 || (new_end.is_some() && old_end.is_some()) {
                break;
            }
            looks += 1;
            let covered = bands.iter().any(|(a, b)| (*a..*b).contains(&ms));
            let look = if covered { Look::Hidden } else { Look::Shown };
            *f.seen.lock().unwrap() = Some(look);
            *g.seen.lock().unwrap() = Some(look);
            old_looks.push_back((at, covered));
            while old_looks.front().is_some_and(|(t, _)| at - *t > SHARE_WINDOW) {
                old_looks.pop_front();
            }
            let n = old_looks.iter().filter(|(_, h)| *h).count();
            let span = at - old_looks.front().map_or(at, |(t, _)| *t);
            let old_share = covered && old_looks.len() >= 20 && span >= SHARE_SPAN && n * 4 >= old_looks.len();
            if new_end.is_none() && !s.check(at).end.is_empty() {
                new_end = Some(u128::from(ms));
                looks_at_end = looks;
            }
            if old_end.is_none() && (!two.check(at).end.is_empty() || old_share) {
                old_end = Some(u128::from(ms));
            }
        }
        let rate = f64::from(if new_end.is_some() { looks_at_end } else { looks }) * 1000.0 / new_end.unwrap_or(40_000) as f64;
        (new_end, old_end, rate)
    }

    /// Runs `flicker_ends` over 240 seeds at `extra_ms`: the times the session ends under the rule now (never: 99 999), how many seeds ended
    /// in 40 s under the old count rule, and the mean look rate.
    fn flicker_over_seeds(extra_ms: u64) -> (Vec<u128>, usize, f64) {
        let (mut ends, mut old_ended, mut rates) = (Vec::new(), 0, 0.0);
        for seed in 1..=240u64 {
            let (new, old, rate) = flicker_ends(seed, extra_ms);
            ends.push(new.unwrap_or(99_999));
            old_ended += usize::from(old.is_some());
            rates += rate / 240.0;
        }
        ends.sort_unstable();
        (ends, old_ended, rates)
    }

    /// A flickering cover (up 0.3 of the time) at 1.9 looks a second, where the real PC fell from 3.8 under such a cover: the share ends it in
    /// 10 s or so, the median at most 12 s and the 90th percentile at most 25 s, and every one of 240 seeds within 40 s. A share of about 20
    /// looks has a spread of 0.1 around the cover's 0.3, so some windows fall under a quarter by chance; that is the tail.
    #[test]
    fn a_flickering_cover_is_ended_by_the_share_at_1_9_looks_a_second() {
        let (ends, old_ended, rate) = flicker_over_seeds(280);
        assert!((rate - 1.9).abs() < 0.15, "{rate} looks a second");
        let (median, p90) = (ends[120], ends[216]);
        assert!(median <= 12_000 && p90 <= 25_000 && ends[239] <= 40_000, "median {median} ms, 90th {p90} ms, slowest {}", ends[239]);
        assert!(ends.iter().filter(|e| **e <= 40_000).count() >= old_ended, "old rule ended {old_ended}");
    }

    /// The same at 1.5 and 1.0 looks a second: slower looks make the stretched window of 20 looks longer (14 s, 20 s), and a cover at 0.3 stays
    /// under a quarter in some of them. At most 3 of 240 seeds at 1.5 and 12 at 1.0 are not ended in 40 s (2 and 10 measured), and the new
    /// rule ends at least as many as the old count rule in a plain window of 10 s, which judges almost never at these rates.
    #[test]
    fn a_flickering_cover_is_ended_by_the_share_at_1_5_and_1_looks_a_second() {
        for (extra, rate, never) in [(420u64, 1.5f64, 3usize), (753, 1.0, 12)] {
            let (ends, old_ended, mean) = flicker_over_seeds(extra);
            assert!((mean - rate).abs() < 0.2, "{mean} looks a second, not {rate}");
            let ended = ends.iter().filter(|e| **e <= 40_000).count();
            assert!(240 - ended <= never, "{rate} looks a second: {} of 240 not ended in 40 s", 240 - ended);
            assert!(ended >= old_ended, "{rate} looks a second: {ended} ended, the old rule {old_ended}");
        }
    }

    /// Whether the share alone ends a session (`NOW` ends it, the two-second rule alone does not) for random looks that take `extra_ms` more
    /// than [`look_interval`], one honest cover of 1.9 s from 12 s, and, with `later`, one look that finds it hidden again 2 to 8 s after.
    fn share_alone_ends(seed: u64, extra_ms: u64, later: bool) -> bool {
        let (f1, f2) = (Fake::default(), Fake::default());
        let (with, without) = (BannerSink::with_rules(f1.clone(), Rules::NOW), BannerSink::with_rules(f2.clone(), Rules::NO_SHARE));
        let mut rng = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        for _ in 0..8 {
            rng.next();
        }
        assert!(with.session_started([1; 16], notice()) && without.session_started([1; 16], notice()));
        let (t0, extra_look) = (Instant::now(), 2_000 + u64::from(rng.next()) % 6_001);
        let (mut at, mut single) = (t0, later);
        let mut ended = (false, false);
        while at < t0 + Duration::from_secs(40) {
            at += look_interval(rng.next()) + Duration::from_millis(extra_ms);
            let ms = (at - t0).as_millis() as u64;
            let mut hidden = (12_000..13_900).contains(&ms);
            if single && ms >= 13_900 + extra_look {
                single = false;
                hidden = true;
            }
            let look = if hidden { Look::Hidden } else { Look::Shown };
            *f1.seen.lock().unwrap() = Some(look);
            *f2.seen.lock().unwrap() = Some(look);
            ended.0 |= !with.check(at).end.is_empty();
            ended.1 |= !without.check(at).end.is_empty();
        }
        ended.0 && !ended.1
    }

    /// One honest cover of 1.9 s, alone or followed by one hidden look 2 to 8 s later, over 1000 random look sequences (the number of those the
    /// share ends and the two-second rule does not). At the normal rate (4 looks a second, no extra time) it is NOT 0: 125 and 280 of 1000. That is
    /// the old rule too (the window is the same there): a 1.9 s cover holds about 7.7 of 40 looks, and 10 end it, which random gaps give about
    /// one time in eight. The caps are 140 and 310. On a slow
    /// PC it is more so: the share keeps the last 20 looks, and a quarter of them is 5 looks, which a 1.9 s cover at 1.9 looks a second can hold. That
    /// is the cost of the stretched window on a slow PC: a session ends that the two-second rule would have kept. The caps are what was
    /// measured (61 and 407 at 1.9 a second, 0 and 158 at 1.5), with a little room.
    #[test]
    fn honest_covers_at_the_normal_rate_end_no_more_often_than_measured() {
        let trips = |extra: u64, later: bool| (1..=1000u64).filter(|seed| share_alone_ends(*seed, extra, later)).count();
        for (later, cap) in [(false, 140usize), (true, 310)] {
            let n = trips(0, later);
            assert!(n <= cap, "normal rate, with a later hidden look {later}: {n} of 1000");
        }
        for (extra, lone, with_later) in [(280u64, 80usize, 450usize), (420, 5, 190)] {
            let (a, b) = (trips(extra, false), trips(extra, true));
            assert!(a <= lone && b <= with_later, "extra {extra} ms: {a} lone, {b} with a later hidden look");
        }
    }

    /// A cover at a fifth of the time, at the slow look rate, does not trip the share.
    #[test]
    fn a_cover_at_a_fifth_of_the_time_is_not_ended_by_the_share_at_slow_look_rates() {
        use Look::{Hidden, Shown};
        for gap_ms in [520u64, 667] {
            for phase in 0..5usize {
                let f = Fake::default();
                let s = BannerSink::new(f.clone());
                let mut at = Instant::now();
                assert!(s.session_started([1; 16], notice()));
                for i in 0..400usize {
                    at += Duration::from_millis(gap_ms);
                    *f.seen.lock().unwrap() = Some(if (i + phase) % 5 == 0 { Hidden } else { Shown });
                    assert!(s.check(at).end.is_empty(), "gap {gap_ms} ms, phase {phase}: ended at look {i}");
                }
            }
        }
    }

    #[test]
    fn a_cover_that_knows_the_old_fixed_look_times_no_longer_keeps_the_notice_hidden() {
        assert_eq!(fighter_ends(None), None, "the fixed timer is learned, and the notice is hidden half the time without a hidden look");
        for seed in 1..=40u64 {
            let end = fighter_ends(Some(seed * 7919)).unwrap_or_else(|| panic!("seed {seed}: it is never ended"));
            assert!(end < 200, "seed {seed}: ended after {end} looks");
        }
        // The gaps are exponential: 20 ms at least, a second at most, about 247 ms on average, and memoryless (the share of gaps over 250 ms is the
        // same, whatever the gap before).
        let mut rng = Seeded(99);
        let ms: Vec<u128> = (0..40_000).map(|_| look_interval(rng.next()).as_millis()).collect();
        assert!(ms.iter().all(|m| (20..=1000).contains(m)));
        let mean = ms.iter().sum::<u128>() / 40_000;
        assert!((235..=260).contains(&mean), "{mean}");
        let over = |it: &mut dyn Iterator<Item = (&u128, &u128)>| {
            let (mut n, mut k) = (0, 0);
            for (a, b) in it {
                if *a > 250 {
                    n += 1;
                    k += usize::from(*b > 250);
                }
            }
            k as f64 / n as f64
        };
        let after_long = over(&mut ms.iter().zip(ms.iter().skip(1)));
        let overall = ms.iter().filter(|m| **m > 250).count() as f64 / ms.len() as f64;
        assert!((after_long - overall).abs() < 0.03, "{after_long} {overall}");
        assert_eq!((look_interval(0), look_interval(u32::MAX)), (Duration::from_millis(20), Duration::from_millis(1000)));
    }

    /// A cover that goes away just before each look shows in the log as a count that rises.
    #[test]
    fn a_banner_shown_again_just_after_a_hidden_look_is_counted() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let mut at = Instant::now();
        assert!(s.session_started([1; 16], notice()));
        for (i, look) in [Look::Hidden, Look::Shown, Look::Shown, Look::Hidden, Look::Shown].into_iter().enumerate() {
            *f.seen.lock().unwrap() = Some(look);
            at += Duration::from_millis(250);
            s.check(at);
            assert_eq!(*f.flickers.lock().unwrap(), [0, 1, 1, 1, 2][i], "{i}");
        }
        // A cover that is lifted a second later is none.
        *f.seen.lock().unwrap() = Some(Look::Hidden);
        at += Duration::from_millis(250);
        s.check(at);
        *f.seen.lock().unwrap() = Some(Look::Shown);
        at += Duration::from_millis(1_000);
        s.check(at);
        assert_eq!(*f.flickers.lock().unwrap(), 2);
    }

    #[test]
    fn a_banner_covered_at_the_foot_goes_to_the_top_and_back() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let mut at = Instant::now();
        let cover = |foot, top| *f.covered.lock().unwrap() = [foot, top];
        let top = || f.at_top(*f.made.lock().unwrap());
        assert!(s.session_started([1; 16], notice()));
        s.check(at);
        // The touch keyboard opens, and stays for 50 seconds.
        cover(true, false);
        assert_eq!((look_for(&s, &mut at, 500), top()), (None, false), "raising it is tried first");
        assert_eq!((look_for(&s, &mut at, 49_500), top()), (None, true));
        assert_eq!(f.top.lock().unwrap().1, 1, "it stays there");
        // One that has to start again comes up where the other was.
        f.live.lock().unwrap().clear();
        s.check(at);
        s.restart([1; 16]);
        assert!(top());
        // Closed: back, not at the first glance.
        cover(false, false);
        assert_eq!((look_for(&s, &mut at, 1_000), top()), (None, true));
        assert_eq!((look_for(&s, &mut at, 250), top()), (None, false));
        // Covered at the top as well: it ends, in the same two seconds.
        look_for(&s, &mut at, 60_000);
        cover(true, true);
        assert_eq!(look_for(&s, &mut at, 60_000), Some(2_250), "two seconds from the first look that missed it");
    }

    #[test]
    fn a_foot_that_only_seems_clear_is_tried_once_a_minute() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let mut at = Instant::now();
        assert!(s.session_started([1; 16], notice()));
        s.check(at);
        *f.covered.lock().unwrap() = [true, false];
        *f.seems_clear.lock().unwrap() = true;
        assert_eq!(look_for(&s, &mut at, 600_000), None);
        let moves = f.top.lock().unwrap().1;
        assert!((15..=25).contains(&moves), "{moves} moves in ten minutes");
    }

    #[test]
    fn a_look_that_comes_late_still_tries_the_top() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let at = Instant::now();
        assert!(s.session_started([1; 16], notice()));
        *f.covered.lock().unwrap() = [true, false];
        assert_eq!(s.check(at), Check::default());
        assert_eq!(s.check(at + Duration::from_secs(3)), Check::default());
        assert!(f.at_top(1));
        *f.covered.lock().unwrap() = [true, true];
        assert_eq!(s.check(at + Duration::from_millis(3_250)).end, [([1; 16], true)]);
    }

    #[test]
    fn a_banner_in_plain_sight_may_be_slow_but_not_for_long() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let mut at = Instant::now();
        let see = |l: Look| *f.seen.lock().unwrap() = Some(l);
        assert!(s.session_started([1; 16], notice()));
        s.check(at);
        // A busy PC: no answer for a while, and then one.
        see(Look::Silent);
        for _ in 0..12 {
            at += Duration::from_millis(250);
            assert_eq!(s.check(at), Check::default());
        }
        see(Look::Shown);
        assert_eq!(look_for(&s, &mut at, 60_000), None);
        // None at all: another takes its place after three seconds, and the session ends after ten.
        see(Look::Silent);
        let (mut restarts, mut ended) = (vec![], None);
        for i in 0..60 {
            at += Duration::from_millis(250);
            let c = s.check(at);
            if !c.restart.is_empty() {
                restarts.push(i * 250);
                s.restart([1; 16]);
            }
            if !c.end.is_empty() {
                ended = ended.or(Some(i * 250));
            }
        }
        assert_eq!((restarts[0], restarts[1], ended), (3_000, 6_250, Some(10_000)));
        assert!(restarts.len() <= 3);
    }

    #[test]
    fn end_now_is_heard_and_the_last_banner_says_the_session_has_ended() {
        let f = Fake::default();
        let s = BannerSink::new(f.clone());
        let live = || f.live.lock().unwrap().iter().map(|(id, _)| *id).collect::<Vec<_>>();
        assert!(s.session_started([1; 16], notice()) && s.session_started([2; 16], notice()));
        f.pressed.lock().unwrap().push(1);
        assert_eq!(s.check(Instant::now()), Check { pressed: vec![([1; 16], true)], ..Default::default() }, "that session and no other");
        assert_eq!(s.check(Instant::now()).pressed, [([1; 16], false)], "said again until it has ended, and logged once");
        s.session_ended([1; 16]);
        assert_eq!((live(), f.over.lock().unwrap().len()), (vec![2], 0), "somebody is still connected");
        s.session_ended([2; 16]);
        assert_eq!((live(), f.over.lock().unwrap().clone()), (vec![2], vec![2]));
        s.check(Instant::now());
        assert_eq!(live(), [2]);
        s.check(Instant::now() + ENDED_FOR + Duration::from_secs(2));
        assert!(live().is_empty(), "one that stays is taken down");
        // Another session: nothing may say that nobody is connected.
        assert!(s.session_started([3; 16], notice()));
        s.session_ended([3; 16]);
        assert!(s.session_started([4; 16], notice()));
        assert_eq!(live(), [4]);
    }

    #[test]
    fn what_windows_shows_decides_whether_a_banner_is_seen() {
        let seen = |f: &dyn Fn(&mut Seen, &mut Window)| {
            let mut w = Window { answers: true, visible: true, at: [0, 980, 1920, 1080], screen: [0, 0, 1920, 1080], above: vec![], painted: (30, 48), moved: false };
            let mut s = Seen { secure: false, running: true, lingering: false, window: None };
            f(&mut s, &mut w);
            s.window = Some(w);
            s.judge()
        };
        assert_eq!(seen(&|_, _| ()), Look::Shown);
        assert_eq!(seen(&|_, w| w.visible = false), Look::Hidden);
        assert_eq!(seen(&|_, w| w.at = [-32000, -32000, -31840, -31972]), Look::Hidden);
        assert_eq!(seen(&|_, w| w.at = [0, 1080, 1920, 1180]), Look::Hidden);
        assert_eq!(seen(&|_, w| w.at = [0, 980, 0, 980]), Look::Hidden);
        // The folded tag, on a wide and on a tall screen, and one that was made a dot or a line.
        assert_eq!(seen(&|_, w| w.at = [1500, 995, 1893, 1053]), Look::Shown);
        assert_eq!(seen(&|_, w| (w.screen, w.at) = ([0, 0, 1080, 1920], [33, 1816, 1047, 1887])), Look::Shown);
        assert_eq!(seen(&|_, w| w.at = [1910, 1070, 1915, 1075]), Look::Hidden);
        assert_eq!(seen(&|_, w| w.at = [0, 1070, 1920, 1080]), Look::Hidden);
        assert_eq!(seen(&|_, w| (w.at, w.answers) = ([1860, 980, 1920, 1080], false)), Look::Hidden, "frozen and made small");
        assert_eq!(seen(&|_, w| w.answers = false), Look::Silent);
        assert_eq!(seen(&|_, w| (w.answers, w.visible) = (false, false)), Look::Hidden, "slow is no excuse for one that can't be seen");
        assert_eq!(seen(&|s, _| s.running = false), Look::Gone);
        // Another window above: beside it, over it, and over it but with nothing drawn there.
        assert_eq!(seen(&|_, w| (w.above, w.painted) = (vec![[0, 0, 1920, 980]], (12, 48))), Look::Shown);
        assert_eq!(seen(&|_, w| (w.above, w.painted) = (vec![[0, 0, 1920, 1080]], (10, 48))), Look::Hidden);
        assert_eq!(seen(&|_, w| (w.above, w.painted) = (vec![[0, 0, 1920, 1080]], (30, 48))), Look::Shown);
        // Nothing above it, and blank.
        assert_eq!(seen(&|_, w| w.painted = (11, 48)), Look::Hidden);
        assert_eq!(seen(&|_, w| w.painted = (0, 48)), Look::Hidden);
        assert_eq!(seen(&|_, w| w.painted = (0, 0)), Look::Hidden, "it could not be looked at");
        // On Windows' own desktop: shown while it runs and has its window, else gone.
        assert_eq!(seen(&|s, w| (s.secure, w.visible, w.answers) = (true, false, false)), Look::Passing);
        assert_eq!(seen(&|s, w| (s.lingering, w.painted) = (true, (0, 48))), Look::Hidden, "just after it, blank");
        assert_eq!(seen(&|s, _| s.lingering = true), Look::Passing, "just after it, and fine");
        assert_eq!(seen(&|s, w| (s.lingering, w.answers) = (true, false)), Look::Silent, "just after it, and frozen: still counts toward its limit");
        assert_eq!(seen(&|s, _| (s.secure, s.running) = (true, false)), Look::Gone);
        assert_eq!(Seen { secure: false, running: true, lingering: false, window: None }.judge(), Look::Gone);
    }

    #[test]
    fn a_banner_that_is_blank_or_moves_is_looked_at_once_more() {
        // What each look sees: how much is painted, and whether it moved meanwhile. Then the verdict, and how many looks it took.
        let over = |above: &[Rect], looks: &[(usize, bool)]| {
            let mut n = 0;
            let seen = Seen::settled(|| {
                let (painted, moved) = looks[n];
                n += 1;
                let w = Window { answers: true, visible: true, at: [0, 980, 1920, 1080], screen: [0, 0, 1920, 1080], above: above.to_vec(), painted: (painted, 96), moved };
                Seen { secure: false, running: true, lingering: false, window: Some(w) }
            });
            (seen.judge(), n)
        };
        let look = |looks: &[(usize, bool)]| over(&[], looks);
        assert_eq!(look(&[(0, true), (60, false)]), (Look::Shown, 2), "drawn by the second look");
        assert_eq!(look(&[(0, true), (60, true)]), (Look::Shown, 2));
        assert_eq!(look(&[(0, false), (60, false)]), (Look::Shown, 2), "it had its new size before the first look");
        assert_eq!(look(&[(0, false), (0, false), (60, false)]), (Look::Hidden, 2), "blank where it is");
        let player = [0, 0, 1920, 1080];
        assert_eq!(over(&[player], &[(0, false), (60, false)]), (Look::Hidden, 1), "behind another window: no second chance");
        assert_eq!(over(&[player], &[(0, true), (60, false)]), (Look::Shown, 2), "unless it moved");
        assert_eq!(over(&[[0, 0, 1920, 980]], &[(0, false), (60, false)]), (Look::Shown, 2), "that window is beside it");
        assert_eq!(look(&[(0, true), (0, false), (60, false)]), (Look::Hidden, 2), "blank where it went");
        assert_eq!(look(&[(0, true), (0, true), (60, false)]), (Look::Hidden, 2), "it goes on moving");
        assert_eq!(look(&[(60, true), (0, false)]), (Look::Shown, 1), "seen, though it moved");
        // Gone is not hidden, and one that is gone by the second look is gone.
        let none = || Seen { secure: false, running: true, lingering: false, window: None };
        assert_eq!(Seen::settled(none).judge(), Look::Gone);
    }

    #[test]
    fn a_banner_has_started_once_it_is_painted() {
        let drawn = |secure, above, painted| {
            let w = Window { answers: true, visible: true, at: [0, 980, 1920, 1080], screen: [0, 0, 1920, 1080], above, painted, moved: false };
            Seen { secure, running: true, lingering: false, window: Some(w) }.drawn()
        };
        assert!(drawn(false, vec![], (30, 48)) && !drawn(false, vec![], (0, 48)));
        assert!(drawn(true, vec![], (0, 48)), "Windows shows its own desktop");
        assert!(drawn(false, vec![[0, 0, 1920, 1080]], (0, 48)), "covered: it is moved later");
        assert!(!Seen { secure: false, running: true, lingering: false, window: None }.drawn());
    }

    #[test]
    fn the_foot_is_clear_when_nothing_lies_where_the_banner_would_be() {
        let clear = |at: Rect, above: Vec<Rect>| {
            let w = Window { answers: true, visible: true, at, screen: [0, 0, 1920, 1080], above, painted: (0, 0), moved: false };
            Seen { secure: false, running: true, lingering: false, window: Some(w) }.foot_clear()
        };
        let (band, tag, keyboard, clock) = ([0, 0, 1920, 100], [20, 20, 420, 80], [300, 700, 1600, 1080], [1500, 900, 1920, 1080]);
        assert!(clear(band, vec![]) && clear(band, vec![[0, 0, 1920, 100]]));
        assert!(!clear(band, vec![keyboard]));
        assert!(!clear(tag, vec![clock]), "the tag goes back to the right");
        assert!(clear(tag, vec![[0, 900, 400, 1080]]));
    }

    #[test]
    fn nobody_passes_for_mestras_staff_by_a_name_that_cant_be_read() {
        let who = |name: &str, org: &str| {
            let f = Who { name: name.into(), org: org.into(), ..Default::default() }.encode();
            Who::decode([&f[0], &f[1], &f[2]]).unwrap()
        };
        assert_eq!(headline(true, &who("Mestra support", "...")), "Mestra support from another organisation is controlling this screen");
        assert_eq!(headline(true, &who("Mestra support", "\u{115f}\u{1160}\u{ffa0}")), "Mestra support from another organisation is controlling this screen");
        assert_eq!(headline(false, &who("...", "Harbour")), "Someone from Harbour is viewing this screen");
        assert_eq!(headline(false, &who("Mestra support", "")), "Mestra support is viewing this screen");
        assert_eq!(clean("\u{115f}\u{1160}\u{ffa0}\u{2800}\u{34f}", 9), "");
    }

    #[test]
    fn mestra_can_only_shorten_a_session() {
        let mut n = notice();
        let later = n.started + Duration::from_secs(100);
        n.describe(who("A"), 60, later);
        assert_eq!(n.lasts, 160);
        n.describe(who("B"), u32::MAX, later);
        assert_eq!(n.lasts, 160);
    }

    #[test]
    fn text_is_one_plain_line_of_limited_length() {
        for (raw, want) in [
            ("  Priya\tNair\r\n", "Priya Nair"),
            ("Priya \u{202e}riaN\u{202c}\u{2066}x\u{2069}\u{200f}", "Priya riaNx"),
            ("a\0b\u{7f}c\u{85}d\u{2028}e", "a b c d e"),
            ("\u{200b}\u{feff}\u{2060} \u{3164}", ""),
            ("...", ""),
            ("Harbour & Vine", "Harbour & Vine"),
            ("\u{5d3}\u{5e0}\u{5d4} \u{5db}\u{5d4}\u{5df}", "\u{5d3}\u{5e0}\u{5d4} \u{5db}\u{5d4}\u{5df}"),
            ("\u{738b}\u{5c0f}\u{660e}", "\u{738b}\u{5c0f}\u{660e}"),
        ] {
            assert_eq!(clean(raw, 40), want, "{raw:?}");
        }
        assert_eq!(clean(&"\u{e9}".repeat(41), 40), format!("{}\u{2026}", "\u{e9}".repeat(39)));
        assert_eq!(clean(&"b".repeat(40), 40).len(), 40);
    }

    #[test]
    fn who_goes_there_and_back_and_never_looks_like_an_option() {
        let w = Who {
            name: "Zo\u{eb} \u{ffff}".into(),
            org: String::new(),
            note: "Questions? Call 02 5550 0142.".into(),
        };
        let e = w.encode();
        assert_eq!(e[1], "-");
        assert!(e.iter().all(|f| f == "-" || !f.starts_with('-')));
        assert_eq!(Who::decode([&e[0], &e[1], &e[2]]), Some(w));
        for bad in ["", "a", "a b", "QQ==", "/+8", "_w"] {
            assert_eq!(Who::decode([bad, "-", "-"]), None, "{bad:?}");
        }
    }

    #[test]
    fn the_banner_says_who_for_whom_and_until_when() {
        let w = |name: &str, org: &str| Who { name: name.into(), org: org.into(), ..Default::default() };
        for (controlling, who, want) in [
            (false, w("Olive Owner", "Harbour & Vine Outdoor"), "Olive Owner from Harbour & Vine Outdoor is viewing this screen"),
            (true, w("Mestra support", ""), "Mestra support is controlling this screen"),
            (true, w("", "Harbour"), "Someone from Harbour is controlling this screen"),
            (true, w("", ""), "Someone is connected remotely"),
        ] {
            assert_eq!(headline(controlling, &who), want);
        }
        assert_eq!(tag(true, &w("Priya Nair", "Harbour"), false), "Priya Nair is controlling this screen");
        assert_eq!(tag(true, &w("Priya Nair", "Harbour"), true), "Priya Nair is connected");
        assert_eq!(tag(true, &w("", ""), true), "Someone is connected remotely");
        let times = [(0, "less than a minute"), (59, "less than a minute"), (60, "1 minute"), (119, "1 minute"), (252, "4 minutes"), (3600, "1 hour"), (3661, "1 hour 1 minute"), (7500, "2 hours 5 minutes")];
        assert!(times.iter().all(|(secs, text)| ran(*secs) == *text));
        assert_eq!(detail_within(8, 3592, ""), "Connected less than a minute \u{b7} ends within 1 hour");
        assert_eq!(detail_within(252, 61, "Call us."), "Connected 4 minutes \u{b7} ends within 2 minutes \u{b7} Call us.");
        assert_eq!(detail_within(252, 0, ""), "Connected 4 minutes \u{b7} ends within 1 minute");
        assert_eq!(detail(8, "4:10 pm", ""), "Connected less than a minute \u{b7} ends by 4:10 pm");
        assert_eq!(detail(8, "4:10 pm", "Call us."), "Connected less than a minute \u{b7} ends by 4:10 pm \u{b7} Call us.");
    }
}
