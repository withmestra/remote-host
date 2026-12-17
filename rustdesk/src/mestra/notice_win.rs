//! The "being viewed" notice. Two halves:
//!
//! * [`ProcessNotice`] (in the `--server` process, a SYSTEM token in the console session) is the `NoticeSink`: it starts
//!   `mestra-remote.exe --notice` as the console user for each session (`child_win`), waits until that process shows its window, and tells it
//!   what to say through a pipe. A banner that does not come up refuses the session. Several times a second it looks whether the banner can
//!   really be seen, puts it back on top, sends it to the top edge of the primary screen or starts it again, and ends the session when none of
//!   that works within two seconds (`mestra::watch_sessions`).
//! * [`run`] is the `--notice` process: one topmost, never-focused band across the foot of the primary screen with the texts of
//!   `mestra_host::notice` and an "End now" button, which ends that session and does nothing else. After ten seconds it folds to a small
//!   corner tag; a touch opens it again. When the last session has ended it says so for five seconds. A screen with no mouse or touch
//!   gets no button.

use mestra_host::notice::{self, detail, headline, tag, BannerLauncher, BannerSink, Look, Missed, Notice, Rect, Seen, Window, FOLD_AFTER_SECS};
use hbb_common::chrono;
use super::child_win::{self, Child};
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("MestraRemoteNotice");
/// How long the helper may take to show its window (a cold start can include a virus scan of the executable).
const SHOW_TIMEOUT: Duration = Duration::from_secs(8);

pub type ProcessNotice = BannerSink<WinLauncher>;

/// Once, before any session: a banner an earlier host left says that someone is connected when nobody is.
pub fn sink() -> ProcessNotice {
    child_win::clear_old(notice::ARG);
    BannerSink::new(WinLauncher)
}

pub struct WinLauncher;

impl BannerLauncher for WinLauncher {
    type Banner = Child;

    fn launch(&self, n: &Notice) -> Option<Child> {
        let banner = match child_win::start(notice::ARG) {
            Ok(c) => c,
            Err(e) => {
                hbb_common::log::error!("mestra notice: could not start: {e}");
                return None;
            }
        };
        if !banner.write(&n.line(Instant::now())) {
            hbb_common::log::error!("mestra notice: the banner process took no text");
            return None;
        }
        let start = Instant::now();
        while start.elapsed() < SHOW_TIMEOUT {
            if on_desktop(|| is_up(&banner)) {
                hbb_common::log::info!("mestra notice: up after {} ms", start.elapsed().as_millis());
                return Some(banner);
            }
            if banner.has_exited() {
                hbb_common::log::error!("mestra notice: the banner process ended before showing");
                return None;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        hbb_common::log::error!("mestra notice: not shown after {SHOW_TIMEOUT:?}: {}", on_desktop(|| said(&see(&banner))));
        None
    }

    fn say(&self, banner: &Child, n: &Notice) {
        banner.write(&n.line(Instant::now()));
    }

    fn look(&self, banner: &Child) -> Look {
        let seen = on_desktop(|| look_again(|| see(banner)));
        let look = seen.judge();
        // On the secure desktop (`Passing`) there is nothing to say. A look just after it that found the notice hidden is a hidden look, and said so.
        if !matches!(look, Look::Shown | Look::Passing) {
            hbb_common::throttled_log!(Duration::from_secs(1), warn, "mestra notice: {look:?}: {}", said(&seen));
        }
        look
    }

    fn raise(&self, banner: &Child) {
        on_desktop(|| {
            // SAFETY: the window may be gone by now, and then these do nothing. Neither waits for the window's thread.
            unsafe {
                if let Some(hwnd) = window_of(banner) {
                    let _ = ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
                    let how = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, how);
                }
            }
        });
    }

    fn place(&self, banner: &Child, top: bool) {
        banner.write(if top { notice::TOP } else { notice::FOOT });
    }

    fn foot_clear(&self, banner: &Child) -> bool {
        on_desktop(|| see(banner)).foot_clear()
    }

    fn pressed(&self, banner: &Child) -> bool {
        banner.has_written() // it writes nothing else
    }

    fn over(&self, banner: &Child) {
        banner.write(notice::OVER);
    }

    fn flicker(&self, times: u32) {
        // A cover that goes away just before each look: the count keeps rising.
        hbb_common::throttled_log!(Duration::from_secs(5), warn, "mestra notice: shown again within 300 ms of a hidden look, {times} times");
    }

    fn missed(&self, m: Missed) {
        hbb_common::log::warn!("mestra notice: {}", told(m));
    }
}

type Job = Box<dyn FnOnce() + Send + 'static>;

/// Whether this thread is on the desktop named `Default`, the user's.
fn on_default_desktop() -> bool {
    // SAFETY: the buffer and its length are ours; the thread's desktop is not ours to close.
    unsafe {
        let Ok(d) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let mut name = [0u16; 64];
        let size = std::mem::size_of_val(&name) as u32;
        if GetUserObjectInformationW(HANDLE(d.0), UOI_NAME, Some(name.as_mut_ptr() as *mut _), size, None).is_err() {
            return false;
        }
        let len = name.iter().position(|c| *c == 0).unwrap_or(0);
        String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("Default")
    }
}

/// Puts this thread on the user's desktop, if it is not there. False when it can't be.
fn to_default_desktop() -> bool {
    if on_default_desktop() {
        return true;
    }
    // SAFETY: a thread with no window can change desktop; the one it changes to is kept open for as long as the thread lives (a thread-local).
    unsafe {
        thread_local! { static HELD: std::cell::Cell<Option<HDESK>> = const { std::cell::Cell::new(None) }; }
        let desk = match OpenDesktopW(w!("Default"), DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS.0 | DESKTOP_ENUMERATE.0 | DESKTOP_WRITEOBJECTS.0) {
            Ok(d) => d,
            Err(e) => {
                hbb_common::log::warn!("mestra notice: the user's desktop can't be opened: {e}");
                return false;
            }
        };
        if let Err(e) = SetThreadDesktop(desk) {
            hbb_common::log::warn!("mestra notice: the user's desktop: {e}");
            let _ = CloseDesktop(desk);
            return false;
        }
        if let Some(old) = HELD.with(|h| h.replace(Some(desk))) {
            let _ = CloseDesktop(old);
        }
    }
    on_default_desktop()
}

/// The one thread that looks at the desktop, for the life of the process, on the user's desktop. A thread for every look could be seen from outside
/// (a process's threads are listed), and whoever covers the notice could lift the cover as a look begins; with this one the host's threads do not
/// change when it looks. It checks before every job that it is on the user's desktop, and puts itself there if not. If it can't, it does the job
/// (which finds no window and says so, and the session is refused or ended: safe) and then ends, so that the next look makes a new thread.
fn look_thread() -> std::sync::mpsc::Sender<Job> {
    let (tx, rx) = std::sync::mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name(LOOK_THREAD.into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                let there = to_default_desktop();
                job();
                if !there {
                    return; // the receiver is dropped: the next send fails, and a new thread is made
                }
            }
        })
        .expect("the look thread");
    tx
}

const LOOK_THREAD: &str = "mestra-look";

/// Runs `f` on the look thread ([`look_thread`]), on the user's desktop, where the banner is: a thread finds and reaches only the windows of
/// its own desktop. Waits for it, so `f` may borrow. One thread serves every banner, so one look that hangs (a display driver that is resetting)
/// holds up the others, and the launch of a banner for a new session, which is then refused: safe. A job must not call this.
///
/// `f` is `Copy`, so it has nothing to drop (a closure of shared references only), and `T` is `'static`: with those, what the job borrows can't be
/// used by the look thread after this function returns, whichever way the job ends (run, or dropped unrun with the thread).
fn on_desktop<T: Send + 'static, F: FnOnce() -> T + Send + Copy>(f: F) -> T {
    debug_assert!(std::thread::current().name() != Some(LOOK_THREAD), "a look at the desktop asked for another");
    static THREAD: Mutex<Option<std::sync::mpsc::Sender<Job>>> = Mutex::new(None);
    loop {
        let (done, result) = std::sync::mpsc::sync_channel(1);
        let job: Box<dyn FnOnce() + Send + '_> = Box::new(move || {
            let _ = done.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)));
        });
        // SAFETY: this function does not return until the job has run and sent its result, or has been dropped unrun; `F: Copy` and `T: 'static`
        // leave nothing for the look thread to do with what the job borrows after that.
        let mut job: Job = unsafe { std::mem::transmute(job) };
        loop {
            let mut thread = THREAD.lock().unwrap();
            let tx = thread.get_or_insert_with(look_thread);
            match tx.send(job) {
                Ok(()) => break,
                Err(std::sync::mpsc::SendError(back)) => {
                    // The thread is gone: another is made, and the job goes to it.
                    job = back;
                    *thread = None;
                }
            }
        }
        match result.recv() {
            Ok(Ok(out)) => return out,
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            // The thread ended (it could not get to the user's desktop) with this job still queued, and dropped it unrun. `f` is `Copy`, so it
            // is made again and sent again, to a new thread. A dropped job must not panic: that would end the host and every session.
            Err(_) => continue,
        }
    }
}

/// Windows shows its own desktop: the lock screen, the sign-in screen or an administrator's prompt. Any other that is not the user's, such
/// as one a program made to hide everything, is not that.
fn is_secure() -> bool {
    // SAFETY: the buffer and its length are ours; the desktop is closed here.
    unsafe {
        let d = match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            Ok(d) => d,
            Err(e) => {
                // Windows refuses this while it switches desktop; if it is refused for good, a visit's log says so.
                hbb_common::throttled_log!(Duration::from_secs(10), warn, "mestra notice: the input desktop can't be opened: {e}");
                return false;
            }
        };
        let mut name = [0u16; 64];
        let size = std::mem::size_of_val(&name) as u32;
        let ok = GetUserObjectInformationW(HANDLE(d.0), UOI_NAME, Some(name.as_mut_ptr() as *mut _), size, None).is_ok();
        let _ = CloseDesktop(d);
        let len = name.iter().position(|c| *c == 0).unwrap_or(0);
        ok && String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("Winlogon")
    }
}

/// Whether the desktop the banner is on is the one that is shown.
fn is_input_desktop() -> bool {
    // SAFETY: as above.
    unsafe {
        let Ok(d) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let mut shown = windows::core::BOOL(0);
        let size = std::mem::size_of_val(&shown) as u32;
        GetUserObjectInformationW(HANDLE(d.0), UOI_IO, Some(&mut shown as *mut _ as *mut _), size, None).is_ok() && shown.as_bool()
    }
}

/// The banner process's own window (any other process can register the same class).
unsafe fn window_of(b: &Child) -> Option<HWND> {
    let want = b.id();
    let mut after = None;
    while let Ok(hwnd) = FindWindowExW(None, after, CLASS, PCWSTR::null()) {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if want != 0 && pid == want {
            return Some(hwnd);
        }
        after = Some(hwnd);
    }
    None
}

unsafe fn rect_of(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    GetWindowRect(hwnd, &mut r).ok()?;
    Some([r.left, r.top, r.right, r.bottom])
}

/// Windows keeps some windows "visible" and draws nothing of them (a closed Start menu, another virtual desktop's).
unsafe fn is_cloaked(hwnd: HWND) -> bool {
    let mut c = 0u32;
    DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut c as *mut _ as *mut _, 4).is_ok() && c != 0
}

/// What was seen of a banner, for the log: numbers only, and none of its text.
fn said(seen: &Seen) -> String {
    let w = match &seen.window {
        Some(w) => format!(
            "painted {} of {}, at {:?}, screen {:?}, visible {}, answers {}, windows above {}, moved {}, covered {}",
            w.painted.0,
            w.painted.1,
            w.at,
            w.screen,
            w.visible,
            w.answers,
            w.above.len(),
            w.moved,
            w.covered()
        ),
        None => "no window".to_owned(),
    };
    let near = if seen.lingering { " (just left it)" } else { "" };
    format!("secure desktop {}{near}, running {}, {w}", seen.secure, seen.running)
}

fn told(m: Missed) -> String {
    let now = if m.to_the_end { "to the session's end" } else { "no longer hidden" };
    format!("was hidden {} times, {} looks in a row at most, {now}", m.times, m.in_a_row)
}

/// Longer than a window that is well takes to answer; `mestra_host::notice` allows for a busy PC.
const ANSWER_MS: u32 = 150;

/// Before the second look: its drawing, and the next picture of a slow screen (33 ms at 30 Hz). The sink's lock is held meanwhile, so a session's
/// end or a new text waits for it. A session's input and pictures take no such lock.
const REDRAWN: Duration = Duration::from_millis(100);

/// [`Seen::settled`], with that wait.
fn look_again(mut see: impl FnMut() -> Seen) -> Seen {
    let mut again = false;
    Seen::settled(|| {
        if std::mem::replace(&mut again, true) {
            std::thread::sleep(REDRAWN);
        }
        see()
    })
}

/// The banner has its window up and has painted it, whatever may lie over it.
fn is_up(b: &Child) -> bool {
    // SAFETY: plain queries.
    unsafe { window_of(b).is_some_and(|h| IsWindowVisible(h).as_bool()) && see(b).drawn() }
}

/// On the banner's desktop ([`on_desktop`]). The pixels are read first of all ([`look_at`]), and the question of the secure desktop comes straight
/// after: the windows, the z-order and the answer of the banner take longer, and come last.
fn see(b: &Child) -> Seen {
    let mut seen = Seen { secure: false, lingering: false, running: !b.has_exited(), window: None };
    let mut before = None;
    if seen.running {
        // SAFETY: plain queries of windows, which may go away at any time: each then fails by itself.
        unsafe {
            seen.window = window_of(b).map(|h| {
                look_at(h, |at| {
                    let read = painted(at);
                    before = Some(is_secure());
                    read
                })
            });
        }
    }
    let before = before.unwrap_or_else(is_secure);
    // Asked again at the end: the desktop can switch while the windows and pixels are read.
    (seen.secure, seen.lingering) = secure_now(before, is_secure());
    seen
}

/// [`SecureSeen::judge`] for the look that has just been made.
fn secure_now(before: bool, after: bool) -> (bool, bool) {
    static SEEN: OnceLock<Mutex<notice::SecureSeen>> = OnceLock::new();
    let on = SEEN.get_or_init(Default::default).lock().unwrap().judge(before, after, Instant::now());
    (on == notice::Desktop::Secure, on == notice::Desktop::Lingering)
}

/// `read` counts the points of that part of the screen that have the banner's colour ([`painted`]).
unsafe fn look_at(hwnd: HWND, read: impl FnOnce(Rect) -> (usize, usize)) -> Window {
    // The pixels first of all: whoever covers the notice may lift the cover the moment a look begins, and what the rest of the look does (the
    // windows above, the answer of the banner, up to 150 ms) is slower than lifting it again.
    let at = rect_of(hwnd).unwrap_or_default();
    let painted = read(at);
    let (mut alpha, mut how) = (0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS::default());
    let opaque = GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut how)).is_ok() && how == LWA_ALPHA && alpha == 255;
    let mut above = vec![];
    let mut next = GetWindow(hwnd, GW_HWNDPREV).ok();
    // Bounded: the order can change under the walk.
    for _ in 0..1000 {
        let Some(h) = next else { break };
        if IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() && !is_cloaked(h) {
            above.extend(rect_of(h));
        }
        next = GetWindow(h, GW_HWNDPREV).ok();
    }
    // Windows may leave its own surfaces (the Start menu, the touch keyboard) out of that order: ask what a touch here would reach.
    const POINTS: i32 = 16;
    for i in 0..POINTS {
        let p = POINT { x: at[0] + (at[2] - at[0]) * (2 * i + 1) / (2 * POINTS), y: (at[1] + at[3]) / 2 };
        let h = GetAncestor(WindowFromPoint(p), GA_ROOT);
        if !h.is_invalid() && h != hwnd {
            above.extend(rect_of(h));
        }
    }
    let answers = SendMessageTimeoutW(hwnd, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, ANSWER_MS, None).0 != 0;
    Window {
        answers,
        visible: IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() && !is_cloaked(hwnd) && opaque && is_input_desktop(),
        at,
        screen: [0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)],
        painted,
        above,
        moved: rect_of(hwnd) != Some(at),
    }
}

/// How many points of a grid over this part of the screen have the banner's colour, as the screen shows it, and how many there are.
unsafe fn painted(at: Rect) -> (usize, usize) {
    let screen = GetDC(None);
    let n = painted_on(screen, at);
    ReleaseDC(None, screen);
    n
}

unsafe fn painted_on(screen: HDC, at: Rect) -> (usize, usize) {
    const ACROSS: i32 = 16;
    const DOWN: i32 = 6;
    let mem = CreateCompatibleDC(Some(screen));
    let bmp = CreateCompatibleBitmap(screen, ACROSS, DOWN);
    let old = SelectObject(mem, bmp.into());
    SetStretchBltMode(mem, COLORONCOLOR); // one pixel for each point, not a mix
    let (w, h) = (at[2] - at[0], at[3] - at[1]);
    let got = StretchBlt(mem, 0, 0, ACROSS, DOWN, Some(screen), at[0], at[1], w, h, SRCCOPY | CAPTUREBLT).as_bool();
    let near = |c: COLORREF| (0..3).all(|i| ((c.0 >> (8 * i)) as u8).abs_diff((BAND.0 >> (8 * i)) as u8) <= 16);
    let n = if got {
        (0..ACROSS * DOWN).filter(|i| near(GetPixel(mem, i % ACROSS, i / ACROSS))).count()
    } else {
        0
    };
    SelectObject(mem, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
    (n, (ACROSS * DOWN) as usize)
}

/// What the `--notice` process shows.
struct View {
    about: Mutex<notice::Banner>,
    folded: AtomicBool,
    /// The session has ended, and no other is open.
    over: AtomicBool,
    /// It is at the top edge of the screen: something covers it at the foot.
    top: AtomicBool,
    /// The button, while it is held down. Until it is let go the window stays as it is, or the press would miss.
    held: Mutex<Option<RECT>>,
    /// The rounded tag's size, while the window is cut to it.
    cut: Mutex<Option<(i32, i32)>>,
    /// What was last drawn, and when; nothing if that failed.
    drawn: Mutex<Option<(Drawn, Instant)>>,
}

/// Everything the picture depends on.
#[derive(Clone, Debug, PartialEq)]
struct Drawn {
    lines: (String, String),
    size: (i32, i32),
    folded: bool,
    over: bool,
    top: bool,
    button: bool,
}

/// It is drawn again after this long even if it would look the same: a picture can be lost without a word. The same picture again
/// starts no sharpening (`Change::None`), so it costs the viewer one tiny frame.
const DRAW_AGAIN: Duration = Duration::from_secs(10);

/// The primary screen's width and height.
fn screen() -> (i32, i32) {
    #[cfg(test)]
    if let Some((w, h, _)) = tests::PC.get() {
        return (w, h);
    }
    // SAFETY: plain queries.
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

/// Whether there is a mouse or a touch screen.
fn has_pointer() -> bool {
    #[cfg(test)]
    if let Some((_, _, pointer)) = tests::PC.get() {
        return pointer;
    }
    // SAFETY: plain queries.
    unsafe { GetSystemMetrics(SM_MOUSEPRESENT) != 0 || GetSystemMetrics(SM_MAXIMUMTOUCHES) > 0 }
}

static VIEW: OnceLock<View> = OnceLock::new();

impl View {
    /// The band's two lines, or the tag's one and its time.
    fn lines(&self, narrow: bool) -> (String, String) {
        if self.over.load(SeqCst) {
            return (notice::ENDED[0].to_owned(), notice::ENDED[1].to_owned());
        }
        let (b, now) = (self.about.lock().unwrap(), Instant::now());
        if self.folded.load(SeqCst) {
            return (tag(b.controlling, &b.who, narrow), notice::ran(b.secs(now)));
        }
        let ends = chrono::Local::now() + chrono::Duration::from_std(b.left(now)).unwrap_or_default();
        let ends = ends.format("%-I:%M %P").to_string();
        (headline(b.controlling, &b.who), detail(b.secs(now), &ends, &b.who.note))
    }

    /// Whether there is anything to end, and anything to press a button with.
    fn has_button(&self) -> bool {
        has_pointer() && !self.over.load(SeqCst) && self.about.lock().unwrap().button
    }
}

// The band's colours (the design tokens `band`, `band-ink`, `band-muted` and `glow`), as Windows has them: blue, green, red.
const BAND: COLORREF = COLORREF(0x0031_3A1F);
const INK: COLORREF = COLORREF(0x00EE_F6F2);
const MUTED: COLORREF = COLORREF(0x00BA_C6B4);
const GLOW: COLORREF = COLORREF(0x006B_F2C6);
const EDGE: COLORREF = COLORREF(0x004E_5A3C);

/// Where everything goes, in pixels. One unit is a hundredth of the screen's width, and 2.2 times that on a portrait screen, so
/// that the text can be read from where people stand.
struct Layout {
    window: RECT,
    dot: RECT,
    first: RECT,
    second: RECT,
    /// The "End now" button, empty when there is none.
    button: RECT,
    /// The line along the band's top.
    edge: i32,
    /// The fonts' heights.
    big: i32,
    small: i32,
    label: i32,
    /// How round the tag and the button are.
    round: i32,
    button_round: i32,
}

fn px(unit: f64, n: f64) -> i32 {
    (unit * n).round() as i32
}

/// How `text` is drawn. No prefix: an ampersand in a name is an ampersand.
const WRAP: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_WORDBREAK.0 | DT_EDITCONTROL.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0);
const LINE: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_SINGLELINE.0 | DT_VCENTER.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0);

/// Runs `f` with a font of the given height selected. It is told whether Windows had that font to give: without, the one there was stays.
unsafe fn with_font<T>(hdc: HDC, height: i32, weight: i32, f: impl FnOnce(bool) -> T) -> T {
    let font = CreateFontW(
        -height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        0,
        w!("Segoe UI"),
    );
    let old = SelectObject(hdc, font.into());
    let out = f(!font.is_invalid());
    SelectObject(hdc, old);
    let _ = DeleteObject(font.into());
    out
}

/// The size `text` takes in `width`.
unsafe fn measure(hdc: HDC, text: &str, width: i32, how: DRAW_TEXT_FORMAT) -> (i32, i32) {
    let mut t: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT { right: width, ..Default::default() };
    if !t.is_empty() {
        DrawTextW(hdc, &mut t, &mut rc, how | DT_CALCRECT);
    }
    (rc.right.min(width), rc.bottom)
}

unsafe fn layout(hdc: HDC, v: &View) -> Layout {
    let (sw, sh) = screen();
    let narrow = sh > sw;
    let unit = notice::unit(sw, sh);
    let (first, second) = v.lines(narrow);
    let (button, up) = (v.has_button(), v.top.load(SeqCst));
    if v.folded.load(SeqCst) {
        let (gap, dot, pad, big, edge) = (px(unit, 0.8), px(unit, 0.8), px(unit, 1.1), px(unit, 1.15), px(unit, 1.4));
        let after = if button { px(unit, 0.5) } else { pad };
        let (bw, bh) = if button {
            (with_font(hdc, big, 700, |_| measure(hdc, notice::END_NOW, sw, LINE).0) + 2 * px(unit, 1.2), px(unit, 3.))
        } else {
            (0, 0)
        };
        let time = with_font(hdc, big, 500, |_| measure(hdc, &second, sw, LINE).0);
        let around = pad + dot + gap + gap + time + if button { gap + bw } else { 0 } + after;
        let most = sw - 2 * edge - around;
        let wide = if narrow { most } else { with_font(hdc, big, 500, |_| measure(hdc, &first, most, LINE).0) };
        let (w, h) = (wide + around, if button { bh + 2 * after } else { px(unit, 3.) });
        let x = pad + dot + gap;
        let t = x + wide + gap;
        // At the top it is on the left: what Windows opens over the foot's right corner can be as high as the screen.
        let (left, above) = if up { (edge, edge) } else { (sw - edge - w, sh - edge - h) };
        return Layout {
            window: RECT { left, top: above, right: left + w, bottom: above + h },
            dot: RECT { left: pad, top: (h - dot) / 2, right: pad + dot, bottom: (h + dot) / 2 },
            first: RECT { left: x, top: 0, right: x + wide, bottom: h },
            second: RECT { left: t, top: 0, right: t + time, bottom: h },
            button: RECT { left: w - after - bw, top: (h - bh) / 2, right: w - after, bottom: (h + bh) / 2 },
            edge: 0,
            big,
            small: big,
            label: big,
            round: px(unit, 1.1),
            button_round: px(unit, 0.7),
        };
    }
    let (side, top, dot, gap, apart) = (px(unit, 2.), px(unit, 1.3), px(unit, 1.), px(unit, 0.3), px(unit, 1.4));
    let (big, small, label) = (px(unit, 1.75), px(unit, 1.2), px(unit, 1.6));
    let x = side + dot + apart;
    let bh = if button { px(unit, 4.4) } else { 0 };
    let bw = match (button, narrow) {
        (false, _) => 0,
        // On a portrait screen it has a row of its own, where it is easy to reach.
        (true, true) => sw - 2 * side,
        (true, false) => px(unit, 11.).max(with_font(hdc, label, 700, |_| measure(hdc, notice::END_NOW, sw, LINE).0) + 2 * px(unit, 1.8)),
    };
    let beside = button && !narrow;
    let width = sw - side - x - if beside { apart + bw } else { 0 };
    let h1 = with_font(hdc, big, 600, |_| measure(hdc, &first, width, WRAP).1);
    let h2 = with_font(hdc, small, 400, |_| measure(hdc, &second, width, WRAP).1);
    let below = if button && narrow { apart + bh } else { 0 };
    // The longest texts may take half of the screen; more is cut, and never the button.
    let words = (h1 + gap + h2).min(sh / 2 - 2 * top - below);
    let row = words.max(if beside { bh } else { 0 });
    let h = top + row + below + top;
    let y1 = top + (row - words) / 2;
    let y2 = y1 + h1 + gap;
    let by = if beside { top + (row - bh) / 2 } else { top + row + apart };
    Layout {
        window: if up { RECT { left: 0, top: 0, right: sw, bottom: h } } else { RECT { left: 0, top: sh - h, right: sw, bottom: sh } },
        dot: RECT { left: side, top: top + (row - dot) / 2, right: side + dot, bottom: top + (row + dot) / 2 },
        first: RECT { left: x, top: y1, right: x + width, bottom: (y1 + h1).min(y1 + words) },
        second: RECT { left: x, top: y2, right: x + width, bottom: y1 + words },
        button: RECT { left: sw - side - bw, top: by, right: sw - side, bottom: by + bh },
        edge: px(unit, 0.12).max(1),
        big,
        small,
        label,
        round: 0,
        button_round: px(unit, 0.9),
    }
}

/// Fills a shape of one colour, with no outline. False if it failed.
unsafe fn fill(hdc: HDC, colour: COLORREF, shape: impl FnOnce() -> bool) -> bool {
    let b = CreateSolidBrush(colour);
    let (pen, brush) = (SelectObject(hdc, GetStockObject(NULL_PEN)), SelectObject(hdc, b.into()));
    let done = shape() && !b.is_invalid();
    SelectObject(hdc, brush);
    SelectObject(hdc, pen);
    let _ = DeleteObject(b.into());
    done
}

/// False if any of it failed, as when Windows is out of drawing handles.
unsafe fn paint(hdc: HDC, v: &View, whole: &RECT) -> bool {
    let mut done = true;
    let l = layout(hdc, v);
    // The line is on the side of the screen's middle.
    let line = if v.top.load(SeqCst) { RECT { top: whole.bottom - l.edge, ..*whole } } else { RECT { bottom: l.edge, ..*whole } };
    for (colour, rc) in [(BAND, *whole), (EDGE, line)] {
        let b = CreateSolidBrush(colour);
        done &= !b.is_invalid() && FillRect(hdc, &rc, b) != 0;
        let _ = DeleteObject(b.into());
    }
    done &= fill(hdc, if v.over.load(SeqCst) { MUTED } else { GLOW }, || Ellipse(hdc, l.dot.left, l.dot.top, l.dot.right, l.dot.bottom).as_bool());
    SetBkMode(hdc, TRANSPARENT);
    let folded = v.folded.load(SeqCst);
    let (sw, sh) = screen();
    let (first, second) = v.lines(sh > sw);
    let draw = |text: &str, rc: &RECT, colour, how| {
        let (mut t, mut rc): (Vec<u16>, RECT) = (text.encode_utf16().collect(), *rc);
        // A line that has no room left is cut, and has not failed.
        let fits = rc.right > rc.left && rc.bottom - rc.top >= measure(hdc, "X", sw, LINE).1;
        if t.is_empty() {
            return true;
        }
        SetTextColor(hdc, colour);
        DrawTextW(hdc, &mut t, &mut rc, how) != 0 || !fits
    };
    let how = if folded { LINE } else { WRAP };
    done &= with_font(hdc, l.big, if folded { 500 } else { 600 }, |font| font & draw(&first, &l.first, INK, how));
    done &= with_font(hdc, l.small, if folded { 500 } else { 400 }, |font| font & draw(&second, &l.second, MUTED, how));
    if l.button.right > l.button.left {
        let b = l.button;
        done &= fill(hdc, INK, || RoundRect(hdc, b.left, b.top, b.right, b.bottom, 2 * l.button_round, 2 * l.button_round).as_bool());
        done &= with_font(hdc, l.label, 700, |font| font & draw(notice::END_NOW, &b, BAND, LINE | DT_CENTER));
    }
    done
}

/// Paints the whole window, or nothing of it and says false: the host must see that it is blank.
unsafe fn draw(hdc: HDC, v: &View, whole: &RECT) -> bool {
    // Drawn aside first, so that a screen with moving content behind it shows no flicker.
    let (mem, bmp) = (CreateCompatibleDC(Some(hdc)), CreateCompatibleBitmap(hdc, whole.right, whole.bottom));
    let old = SelectObject(mem, bmp.into());
    let ready = !mem.is_invalid() && !bmp.is_invalid() && !old.is_invalid() && paint(mem, v, whole);
    let done = ready && BitBlt(hdc, 0, 0, whole.right, whole.bottom, Some(mem), 0, 0, SRCCOPY).is_ok();
    SelectObject(mem, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem);
    done
}

/// Puts the window where its text needs it, on top of the others, and draws it again if it would look different, the last drawing
/// failed or it is old: each drawing is a new picture to send to the viewer. While the button is held it waits: letting go places it.
unsafe fn place(hwnd: HWND, v: &View) {
    if v.held.lock().unwrap().is_some() {
        return;
    }
    let hdc = GetDC(Some(hwnd));
    let l = layout(hdc, v);
    ReleaseDC(Some(hwnd), hdc);
    let (r, size) = (l.window, (l.window.right - l.window.left, l.window.bottom - l.window.top));
    let want = (l.round > 0).then_some(size);
    let mut cut = v.cut.lock().unwrap();
    if *cut != want {
        *cut = want;
        // The window owns the region from here.
        let shape = want.map(|(w, h)| CreateRoundRectRgn(0, 0, w + 1, h + 1, 2 * l.round, 2 * l.round));
        SetWindowRgn(hwnd, shape, false);
    }
    drop(cut);
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top, size.0, size.1, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    let (sw, sh) = screen();
    let now = Drawn { lines: v.lines(sh > sw), size, folded: v.folded.load(SeqCst), over: v.over.load(SeqCst), top: v.top.load(SeqCst), button: v.has_button() };
    let mut drawn = v.drawn.lock().unwrap();
    if !drawn.as_ref().is_some_and(|(was, at)| *was == now && at.elapsed() < DRAW_AGAIN) {
        *drawn = Some((now, Instant::now()));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Shows the whole band, and folds it again after a while.
unsafe fn unfold(hwnd: HWND, v: &View) {
    v.folded.store(false, SeqCst);
    SetTimer(Some(hwnd), TIMER_FOLD, FOLD_AFTER_SECS * 1000, None);
    place(hwnd, v);
}

unsafe fn button_of(hwnd: HWND, v: &View) -> RECT {
    let hdc = GetDC(Some(hwnd));
    let b = layout(hdc, v).button;
    ReleaseDC(Some(hwnd), hdc);
    b
}

/// Whether a mouse message (a touch comes as one) is on the button.
fn is_on(b: &RECT, lp: LPARAM) -> bool {
    let (x, y) = (i32::from(lp.0 as i16), i32::from((lp.0 >> 16) as i16));
    x >= b.left && x < b.right && y >= b.top && y < b.bottom
}

const TIMER_FOLD: usize = 1;
const TIMER_SECOND: usize = 2;
const TIMER_OVER: usize = 3;
/// The host said something new.
const WM_SAID: u32 = WM_APP + 1;
/// The host sent it to the top edge (1) or the foot (0).
const WM_MOVED: u32 = WM_APP + 2;
/// `WM_POINTERACTIVATE` and `PA_NOACTIVATE` of winuser.h: a touch must not take the focus either.
const POINTER_ACTIVATE: u32 = 0x024B;
/// `WM_TABLET_QUERYSYSTEMGESTURESTATUS` and `TABLET_DISABLE_PRESSANDHOLD` of tpcshrd.h: a finger that stays on the button is a press, not the
/// right click Windows makes of it.
const GESTURES: u32 = 0x02CC;
const NO_PRESS_AND_HOLD: isize = 1;
const NO_ACTIVATE: isize = 3;

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(v) = VIEW.get() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_ERASEBKGND => LRESULT(1), // paint covers all of it
        WM_PAINT => {
            #[cfg(test)]
            if tests::not_drawn_yet() {
                return LRESULT(0); // Windows asks again at once
            }
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            if !draw(hdc, v, &rc) {
                *v.drawn.lock().unwrap() = None; // the next second draws it again
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_OVER || v.about.lock().unwrap().over(Instant::now()) {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            if wp.0 == TIMER_FOLD {
                v.folded.store(true, SeqCst);
                let _ = KillTimer(Some(hwnd), TIMER_FOLD);
            }
            place(hwnd, v);
            LRESULT(0)
        }
        WM_SAID => {
            // Who is there is shown at once, whoever holds the button. The press goes on, on the button where it is now.
            let held = v.held.lock().unwrap().take();
            unfold(hwnd, v);
            if held.is_some() {
                *v.held.lock().unwrap() = Some(button_of(hwnd, v));
            }
            if v.over.load(SeqCst) {
                let _ = KillTimer(Some(hwnd), TIMER_FOLD);
                SetTimer(Some(hwnd), TIMER_OVER, notice::ENDED_FOR.as_millis() as u32, None);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let button = button_of(hwnd, v);
            if is_on(&button, lp) {
                *v.held.lock().unwrap() = Some(button);
                SetCapture(hwnd);
            } else if v.folded.load(SeqCst) {
                unfold(hwnd, v);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let held = v.held.lock().unwrap().take();
            let _ = ReleaseCapture();
            if held.is_some_and(|b| is_on(&b, lp)) {
                // The host reads it within a quarter of a second, ends this session, and says when it is over.
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(b"end\n").and_then(|_| out.flush());
            }
            place(hwnd, v); // what waited for it
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if v.held.lock().unwrap().take().is_some() {
                place(hwnd, v);
            }
            LRESULT(0)
        }
        GESTURES => LRESULT(NO_PRESS_AND_HOLD),
        WM_MOVED => {
            v.top.store(wp.0 != 0, SeqCst);
            place(hwnd, v);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            *v.drawn.lock().unwrap() = None;
            place(hwnd, v);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        POINTER_ACTIVATE => LRESULT(NO_ACTIVATE),
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

enum Said {
    About(notice::Banner),
    Over,
    Top(bool),
}

/// The next thing the host says; nothing once the host has gone.
fn hear() -> Option<Said> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    match line.trim_end() {
        notice::OVER => return Some(Said::Over),
        notice::TOP => return Some(Said::Top(true)),
        notice::FOOT => return Some(Said::Top(false)),
        _ => {}
    }
    notice::Banner::parse(&line, Instant::now()).map(Said::About)
}

/// The window, still without a size and not shown.
unsafe fn open() -> Option<HWND> {
    let inst = GetModuleHandleW(PCWSTR::null()).ok()?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: inst.into(),
        lpszClassName: CLASS,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    };
    if RegisterClassW(&wc) == 0 {
        return None;
    }
    // Topmost, never focused, not in the task switcher. It takes the touches on it: what is under it can't be seen.
    let ex = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED;
    let hwnd = CreateWindowExW(ex, CLASS, w!("Mestra Remote"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst.into()), None).ok()?;
    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
    Some(hwnd)
}

/// Entry point of `--notice`.
pub fn run() {
    let Some(Said::About(about)) = hear() else {
        return; // no window, so the session is refused
    };
    let v = VIEW.get_or_init(|| View {
        about: Mutex::new(about),
        folded: AtomicBool::new(false),
        over: AtomicBool::new(false),
        top: AtomicBool::new(false),
        held: Mutex::new(None),
        cut: Mutex::new(None),
        drawn: Mutex::new(None),
    });
    // SAFETY: one window on this thread, with its own class; every handle made is released where it is made.
    unsafe {
        let Some(hwnd) = open() else {
            return;
        };
        place(hwnd, v);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(Some(hwnd), TIMER_FOLD, FOLD_AFTER_SECS * 1000, None);
        SetTimer(Some(hwnd), TIMER_SECOND, 1000, None);
        let to = hwnd.0 as usize;
        std::thread::spawn(move || loop {
            match hear() {
                Some(Said::About(about)) => *v.about.lock().unwrap() = about,
                Some(Said::Over) => v.over.store(true, SeqCst),
                Some(Said::Top(top)) => {
                    let _ = PostMessageW(Some(HWND(to as *mut _)), WM_MOVED, WPARAM(top.into()), LPARAM(0));
                    continue;
                }
                None => std::process::exit(0), // the host ended, so the session did
            }
            let _ = PostMessageW(Some(HWND(to as *mut _)), WM_SAID, WPARAM(0), LPARAM(0));
        });
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mestra_host::notice::Who;
    use std::cell::Cell;

    thread_local! {
        /// The screen's size and whether there is a pointer, in place of this PC's own.
        pub static PC: Cell<Option<(i32, i32, bool)>> = const { Cell::new(None) };
    }

    /// While set, the notice's window has its new size and is not drawn.
    static UNDRAWN: AtomicBool = AtomicBool::new(false);

    pub fn not_drawn_yet() -> bool {
        let wait = UNDRAWN.load(SeqCst);
        if wait {
            std::thread::sleep(Duration::from_millis(1));
        }
        wait
    }

    /// There is one [`VIEW`] and one class.
    static ONE: Mutex<()> = Mutex::new(());

    /// The window as it starts, over black.
    unsafe fn start(v: &View) -> HWND {
        v.folded.store(false, SeqCst);
        v.over.store(false, SeqCst);
        *v.drawn.lock().unwrap() = None;
        let hwnd = open().expect("a window");
        place(hwnd, v);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        hwnd
    }

    unsafe fn close(hwnd: HWND) {
        let _ = DestroyWindow(hwnd);
        UnregisterClassW(CLASS, GetModuleHandleW(PCWSTR::null()).ok().map(Into::into)).expect("the class to go");
    }

    unsafe fn second(hwnd: HWND) {
        SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_SECOND)), Some(LPARAM(0)));
    }

    /// Takes every drawing handle Windows gives a process (10,000) but `spare` while `f` runs.
    unsafe fn with_handles<T>(spare: usize, f: impl FnOnce() -> T) -> T {
        let mut all = vec![];
        loop {
            let b = CreateSolidBrush(COLORREF(all.len() as u32 + 1));
            if b.is_invalid() {
                break;
            }
            all.push(b);
            assert!(all.len() < 100_000, "Windows never ran out");
        }
        for b in all.split_off(all.len() - spare) {
            let _ = DeleteObject(b.into());
        }
        let _ = GdiFlush(); // Windows gathers those up before it does them
        let out = f();
        for b in all {
            let _ = DeleteObject(b.into());
        }
        out
    }

    /// A painting really fails here. That the host reads the screen is all this can show of it: a build service's desktop is not the one on the
    /// screen, and nothing can be read from it. What the host makes of what it reads is `mestra_host::notice`'s.
    #[test]
    fn a_painting_that_fails_is_made_good_within_a_second() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let line = format!("0 1 0 3600 7200 {}", Who::default().encode().join(" "));
        unsafe {
            to_the_screen();
            let v = view(&line, Instant::now());
            let hwnd = start(v);
            let known = || v.drawn.lock().unwrap().is_some();
            let waits = || GetUpdateRect(hwnd, None, false).as_bool();
            assert_eq!(look_at(hwnd, |at| painted(at)).painted.1, 96, "the host looks, also with nothing above it");
            let _ = UpdateWindow(hwnd);
            assert_eq!((known(), waits()), (true, false));

            with_handles(0, || {
                let _ = InvalidateRect(Some(hwnd), None, false);
                let _ = UpdateWindow(hwnd);
            });
            assert_eq!((known(), waits()), (false, false), "it knows that it failed");
            second(hwnd);
            assert!(waits(), "the next second draws it again");
            let _ = UpdateWindow(hwnd);
            assert_eq!((known(), waits()), (true, false));

            // A picture that was lost without a word comes back when the last drawing is ten seconds old, and only then.
            let age = |secs| v.drawn.lock().unwrap().as_mut().unwrap().1 = Instant::now().checked_sub(Duration::from_secs(secs)).unwrap();
            age(8);
            second(hwnd);
            assert!(!waits());
            age(10);
            second(hwnd);
            assert!(waits());
            let _ = UpdateWindow(hwnd);
            second(hwnd);
            assert!(!waits(), "once");
            close(hwnd);

            // What a failed painting leaves: nothing of it, which the host takes for blank. With handles again it is all there.
            let dc = GetDC(None);
            let (mem, whole) = (CreateCompatibleDC(Some(dc)), RECT { left: 0, top: 0, right: 1024, bottom: 69 });
            let bmp = CreateCompatibleBitmap(dc, whole.right, whole.bottom);
            let old = SelectObject(mem, bmp.into());
            let picture = || (0..1024 * 69).step_by(7).map(|i| GetPixel(mem, i % 1024, i / 1024).0).collect::<Vec<_>>();
            let black = picture();
            assert!(draw(mem, v, &whole));
            let good = picture();
            assert!(good != black);
            // With a few handles it begins, and fails on the way: at a brush or a font. All or nothing, and it knows which.
            let done: Vec<bool> = (0..20)
                .chain([1000])
                .map(|spare| {
                    let _ = PatBlt(mem, 0, 0, whole.right, whole.bottom, BLACKNESS);
                    let done = with_handles(spare, || draw(mem, v, &whole));
                    assert!(picture() == if done { &good[..] } else { &black[..] }, "{spare} handles, said {done}");
                    done
                })
                .collect();
            assert_eq!((done[0], done[20]), (false, true), "{done:?}");
            println!("\nLEAST HANDLES {done:?}");
            assert!(draw(mem, v, &whole));
            assert!(painted_on(mem, [0, 0, 1024, 69]).0 >= 48);
            SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, dc);
        }
    }

    #[test]
    fn the_log_says_what_was_seen_in_numbers() {
        let at = |x| Window { answers: true, visible: false, at: [0, 699, 1024, 768], screen: [0, 0, 1024, 768], above: vec![[0, 0, 9, 9]; 2], painted: (x, 96), moved: true };
        assert_eq!(
            said(&Seen { secure: false, running: true, lingering: false, window: Some(at(7)) }),
            "secure desktop false, running true, painted 7 of 96, at [0, 699, 1024, 768], screen [0, 0, 1024, 768], visible false, answers true, windows above 2, moved true, covered false"
        );
        let behind = Window { above: vec![[0, 0, 1024, 700]], ..at(7) };
        assert!(said(&Seen { secure: false, running: true, lingering: false, window: Some(behind) }).ends_with("windows above 1, moved true, covered true"));
        assert_eq!(said(&Seen { secure: true, running: false, lingering: false, window: None }), "secure desktop true, running false, no window");
        let m = Missed { times: 2, in_a_row: 1, to_the_end: false };
        assert_eq!(told(m), "was hidden 2 times, 1 looks in a row at most, no longer hidden");
        assert_eq!(told(Missed { to_the_end: true, ..m }), "was hidden 2 times, 1 looks in a row at most, to the session's end");
    }

    /// The host must never take a notice that is painted for a blank one: it would end the session. Every shape of it, with no text and with
    /// the longest there are: at worst half of the points.
    #[test]
    fn every_notice_that_is_painted_counts_as_painted() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let long = |c: &str| Who { name: c.repeat(80), org: c.repeat(120), note: c.repeat(300) };
        let mut least = (usize::MAX, String::new());
        for (what, who) in [("nobody", Who::default()), ("M", long("M")), ("words", long("n ")), ("Chinese", long("\u{56fd}"))] {
            let line = format!("1 1 5000 8000 9000 {}", who.encode().join(" "));
            let v = view(&line, Instant::now());
            for (w, h) in [(1920, 1080), (1080, 1920), (1024, 768), (768, 1024), (3840, 2160), (2160, 3840), (1366, 768), (1920, 540), (800, 600)] {
                for (button, folded, over) in [(true, false, false), (false, false, false), (true, true, false), (false, true, false), (false, false, true)] {
                    PC.set(Some((w, h, button)));
                    v.folded.store(folded, SeqCst);
                    v.over.store(over, SeqCst);
                    // SAFETY: every handle made is released here.
                    unsafe {
                        let dc = GetDC(None);
                        let mem = CreateCompatibleDC(Some(dc));
                        let at = layout(mem, v).window;
                        let (wide, high) = (at.right - at.left, at.bottom - at.top);
                        let bmp = CreateCompatibleBitmap(dc, wide, high);
                        let old = SelectObject(mem, bmp.into());
                        let shape = format!("{what} {w}x{h} button {button} folded {folded} over {over}");
                        assert!(paint(mem, v, &RECT { left: 0, top: 0, right: wide, bottom: high }), "{shape}");
                        let (n, of) = painted_on(mem, [0, 0, wide, high]);
                        SelectObject(mem, old);
                        let _ = DeleteObject(bmp.into());
                        let _ = DeleteDC(mem);
                        ReleaseDC(None, dc);
                        assert_eq!(of, 96);
                        if n < least.0 {
                            least = (n, shape);
                        }
                    }
                }
            }
        }
        PC.set(None);
        println!("\nLEAST PAINTED {} of 96: {}", least.0, least.1);
        // A quarter is asked for.
        assert!(least.0 >= 36, "{least:?}");
    }

    fn view(line: &str, began: Instant) -> &'static View {
        let about = notice::Banner::parse(line, began).unwrap();
        let v = VIEW.get_or_init(|| View {
            about: Mutex::new(notice::Banner::parse(line, began).unwrap()),
            folded: AtomicBool::new(false),
            over: AtomicBool::new(false),
            top: AtomicBool::new(false),
            held: Mutex::new(None),
            cut: Mutex::new(None),
            drawn: Mutex::new(None),
        });
        *v.about.lock().unwrap() = about;
        v
    }

    /// The desktop of the screen. A build service's own has no screen: no window is ever visible there, and none ever needs drawing.
    unsafe fn to_the_screen() {
        const ALL: u32 = 0x0200_0000; // MAXIMUM_ALLOWED
        let station = OpenWindowStationW(w!("WinSta0"), false, ALL).expect("WinSta0");
        SetProcessWindowStation(station).expect("the station");
        let desktop = OpenDesktopW(w!("Default"), Default::default(), false, ALL).expect("its desktop");
        SetThreadDesktop(desktop).expect("the desktop");
    }

    /// The real window on a thread of its own, as in its process. `f` gets it folded and drawn.
    unsafe fn while_it_runs(f: impl FnOnce(HWND, &'static View)) {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        to_the_screen();
        UNDRAWN.store(false, SeqCst);
        let v = view(&format!("0 1 0 3600 7200 {}", Who { name: "A Person With A Name".repeat(3), ..Default::default() }.encode().join(" ")), Instant::now());
        let (tx, rx) = std::sync::mpsc::channel();
        let window = std::thread::spawn(move || unsafe {
            to_the_screen();
            let hwnd = start(v);
            tx.send(hwnd.0 as usize).unwrap();
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {
                DispatchMessageW(&m);
            }
            let _ = UnregisterClassW(CLASS, GetModuleHandleW(PCWSTR::null()).ok().map(Into::into));
        });
        let hwnd = HWND(rx.recv().unwrap() as *mut _);
        turn(hwnd, true);
        drawn(hwnd);
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(hwnd, v)));
        UNDRAWN.store(false, SeqCst);
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        window.join().unwrap();
        if let Err(e) = done {
            std::panic::resume_unwind(e);
        }
    }

    /// Folds it or opens it, and waits until it has its new size.
    unsafe fn turn(hwnd: HWND, fold: bool) {
        let was = rect_of(hwnd);
        post(hwnd, fold);
        wait_for("its new size", || rect_of(hwnd) != was);
    }

    unsafe fn post(hwnd: HWND, fold: bool) {
        let (msg, wp) = if fold { (WM_TIMER, TIMER_FOLD) } else { (WM_SAID, 0) };
        PostMessageW(Some(hwnd), msg, WPARAM(wp), LPARAM(0)).unwrap();
    }

    unsafe fn drawn(hwnd: HWND) {
        wait_for("a drawing", || !GetUpdateRect(hwnd, None, false).as_bool());
        SendMessageW(hwnd, WM_NULL, None, None); // and its end
    }

    fn wait_for(what: &str, f: impl Fn() -> bool) {
        for _ in 0..5000 {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("never {what}");
    }

    /// A service's desktop is never the one that is shown: only there it counts as shown.
    fn sight(mut window: Window) -> Seen {
        window.visible |= !is_input_desktop();
        Seen { secure: false, running: true, lingering: false, window: Some(window) }
    }

    /// The notice opens for a new text just before a look or between its two halves. A single look can take it for blank.
    /// `read` is what the screen shows at a place.
    unsafe fn opens_during_a_look(hwnd: HWND, read: &dyn Fn(Rect) -> (usize, usize)) {
        // The notice opens once the look has its place, or just `before` it, and is drawn after `undrawn` looks have read the screen.
        let look = |undrawn: usize, again: bool, before: bool| {
            turn_back(hwnd);
            UNDRAWN.store(true, SeqCst);
            if before {
                turn(hwnd, false);
            }
            let mut read_at: Vec<Instant> = vec![];
            let (n, mut seen) = (Cell::new(0), vec![]);
            let mut see = || {
                let w = look_at(hwnd, |at| {
                    n.set(n.get() + 1);
                    if let Some(first) = read_at.last() {
                        assert!(first.elapsed() >= REDRAWN, "the screen has had time for a new picture");
                    }
                    if n.get() == 1 && !before {
                        turn(hwnd, false);
                    }
                    let got = read(at);
                    if n.get() == undrawn {
                        UNDRAWN.store(false, SeqCst);
                    }
                    read_at.push(Instant::now());
                    got
                });
                seen.push((w.painted.0, w.moved, w.answers));
                sight(w)
            };
            let began = Instant::now();
            let judged = if again { look_again(see) } else { see() }.judge();
            UNDRAWN.store(false, SeqCst);
            println!("\nLOOK undrawn for {undrawn}, again {again}, opened before {before}: {judged:?} {seen:?} in {:?}", began.elapsed());
            assert_eq!(seen[0].1, !before, "the look says whether it moved");
            (judged, seen.len())
        };
        assert_eq!(look(1, false, false).0, Look::Hidden, "one look takes it for blank");
        assert_eq!(look(1, true, false), (Look::Shown, 2), "the second look finds it drawn");
        assert_eq!(look(1, true, true), (Look::Shown, 2), "also when it had its new size before the look, and did not move");
        assert_eq!(look(usize::MAX, true, false), (Look::Hidden, 2), "one that stays blank is hidden");

        // It folds and opens at every look, and is never drawn.
        turn_back(hwnd);
        UNDRAWN.store(true, SeqCst);
        let mut n = 0;
        let judged = look_again(|| {
            n += 1;
            sight(look_at(hwnd, |at| {
                turn(hwnd, n % 2 == 0);
                read(at)
            }))
        })
        .judge();
        assert_eq!((judged, n), (Look::Hidden, 2), "one that goes on moving is hidden");
        UNDRAWN.store(false, SeqCst);
    }

    /// Folded and drawn, whatever it was.
    unsafe fn turn_back(hwnd: HWND) {
        UNDRAWN.store(false, SeqCst);
        if !VIEW.get().unwrap().folded.load(SeqCst) {
            turn(hwnd, true);
        }
        drawn(hwnd);
        std::thread::sleep(Duration::from_millis(60)); // and on the screen
    }

    /// The window, its messages and its drawing are real. The screen isn't, as a build service has none: here a window shows its picture once it
    /// is drawn, and nothing of it before.
    #[test]
    fn a_notice_that_opens_during_a_look_is_not_taken_for_blank() {
        unsafe {
            while_it_runs(|hwnd, v| {
                opens_during_a_look(hwnd, &|at| {
                    if rect_of(hwnd) != Some(at) || GetUpdateRect(hwnd, None, false).as_bool() {
                        return (0, 96);
                    }
                    let dc = GetDC(None);
                    let (mem, whole) = (CreateCompatibleDC(Some(dc)), RECT { left: 0, top: 0, right: at[2] - at[0], bottom: at[3] - at[1] });
                    let bmp = CreateCompatibleBitmap(dc, whole.right, whole.bottom);
                    let old = SelectObject(mem, bmp.into());
                    assert!(draw(mem, v, &whole));
                    let n = painted_on(mem, [0, 0, whole.right, whole.bottom]);
                    SelectObject(mem, old);
                    let _ = DeleteObject(bmp.into());
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, dc);
                    n
                })
            })
        }
    }

    unsafe fn on_top(hwnd: HWND) -> bool {
        GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0
    }

    /// The real window, ticked by hand. Each tick must put it back on top and in its place, and only a new text may draw it again.
    #[test]
    fn it_draws_a_new_text_only_and_goes_back_on_top_every_second() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        // Nobody named; it ran 0 s, may run an hour, and is up for two at most.
        let line = format!("0 1 0 3600 7200 {}", Who::default().encode().join(" "));
        let began = Instant::now();
        unsafe {
            to_the_screen();
            let v = view(&line, began);
            let hwnd = start(v);
            let tick = || {
                // Something got above it and moved it, and it hears of neither.
                let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 5, 5, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                assert!(!on_top(hwnd));
                let _ = ValidateRect(Some(hwnd), None);
                SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_SECOND)), Some(LPARAM(0)));
                let at = rect_of(hwnd).unwrap();
                assert_eq!((on_top(hwnd), IsWindowVisible(hwnd).as_bool()), (true, true), "on top, visible");
                assert_eq!((at[0], at[3]), (0, GetSystemMetrics(SM_CYSCREEN)), "at the foot");
                GetUpdateRect(hwnd, None, false).as_bool()
            };
            tick();
            let drawn: Vec<bool> = (0..20).map(|_| tick()).collect();
            assert!(!drawn.contains(&true), "the same text was drawn again: {drawn:?}");
            // A minute on. The time of day it ends by moves with it here, so the text is new for certain.
            view(&line.replacen("0 1 0 ", "0 1 60 ", 1), began);
            assert_eq!((tick(), tick()), (true, false));
            assert!(v.lines(false).1.starts_with("Connected 1 minute "), "{}", v.lines(false).1);
            // Folded, it is another picture, and then the same one again.
            let at = || rect_of(hwnd).unwrap();
            let open = at();
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_FOLD)), Some(LPARAM(0)));
            assert!(GetUpdateRect(hwnd, None, false).as_bool() && at()[2] - at()[0] < open[2] - open[0]);
            let _ = ValidateRect(Some(hwnd), None);
            SendMessageW(hwnd, WM_TIMER, Some(WPARAM(TIMER_SECOND)), Some(LPARAM(0)));
            assert!(!GetUpdateRect(hwnd, None, false).as_bool());
            assert_eq!(v.lines(false).1, "1 minute");
            // Another display mode draws it whatever it shows.
            SendMessageW(hwnd, WM_DISPLAYCHANGE, Some(WPARAM(32)), Some(LPARAM(0)));
            assert!(GetUpdateRect(hwnd, None, false).as_bool());
            close(hwnd);
        }
    }
}
