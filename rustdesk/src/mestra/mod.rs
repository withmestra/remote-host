//! Mestra Remote glue inside the RustDesk process. All decisions live in the `mestra-host` and `mestra-ticket` crates
//! (pure, tested on their own); this file holds the process-wide state and reads the files.
//!
//! Fail closed: until [`init`] has loaded a valid signed config and opened the nonce store, [`login`] refuses everything, and
//! [`is_ready`] is false, which keeps the rendezvous mediator from registering with any server at all.

use hbb_common::{bail, ResultType};
use mestra_host::config::{self, HostConfig};
use mestra_host::control::{self, Details, Host};
use mestra_host::hostkey;
use mestra_host::login::{why, Admission, Declined, Gate, LoginInput};
use mestra_host::notice::{NoNotice, Notice, NoticeSink};
use mestra_host::sessions;
use mestra_host::state::{self, StateFacts, Verdict};
use mestra_host::watch::{Alone, Watch};
use mestra_ticket::clock::{judged_now, system_unix, Offset};
use mestra_ticket::nonce::MAX_TICKET_LIFETIME;
use mestra_ticket::{FileNonceStore, SessionKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[cfg(windows)]
mod child_win;
#[cfg(windows)]
pub mod notice_win;
pub mod ending;
#[cfg(test)]
pub mod ending_test;
pub mod pace;
#[cfg(windows)]
pub mod pipe;
pub mod signal;

/// How long a Player-reported clock offset is trusted (seconds).
const MAX_OFFSET_AGE: u64 = 300;
const NONCE_CAP: usize = 4096;

static GATE: Mutex<Option<Gate<FileNonceStore>>> = Mutex::new(None);
static OFFSET: Mutex<Option<(i64, Instant)>> = Mutex::new(None);
static NOTICE: OnceLock<Box<dyn NoticeSink>> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);
/// Kill switch from the Player, kept here as well as in the gate so it survives a gate that is not open yet.
static HOLD_UNTIL: Mutex<i64> = Mutex::new(0);
/// When the Player was last heard.
static WATCH: Mutex<Watch> = Mutex::new(Watch::new());
/// What [`init`] decided. It runs before the log file is open, so the mediator logs this later.
static INIT_NOTE: Mutex<String> = Mutex::new(String::new());

/// `%ProgramData%\Mestra\Remote` (ACL: SYSTEM only, set by the installer).
pub fn state_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
    PathBuf::from(base).join("Mestra").join("Remote")
}

/// True once a signed config has been loaded and pinned. Nothing registers or listens before this.
pub fn is_ready() -> bool {
    READY.load(Ordering::SeqCst)
}

fn read_i64(p: &Path) -> Option<i64> {
    std::fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn facts(dir: &Path) -> StateFacts {
    StateFacts {
        nonces_len: std::fs::metadata(dir.join("nonces")).ok().map(|m| m.len()),
        serial: read_i64(&dir.join("host.serial")).and_then(|v| u64::try_from(v).ok()),
        install_ok: dir.join("install.ok").is_file(),
        hold_until: read_i64(&dir.join("hold-until")),
        quarantine_until: read_i64(&dir.join("quarantine-until")),
    }
}

/// Load the signed config, pin its options, and (in the `--server` process only) open the nonce store and the gate.
/// Any failure leaves the host closed: not ready, no registration, every login refused.
pub fn init() -> ResultType<()> {
    let r = init_();
    *INIT_NOTE.lock().unwrap() = match &r {
        Ok(note) => note.clone(),
        Err(e) => e.to_string(),
    };
    r.map(|_| ())
}

pub fn init_note() -> String {
    INIT_NOTE.lock().unwrap().clone()
}

fn init_() -> ResultType<String> {
    let mut note = "host config loaded".to_owned();
    READY.store(false, Ordering::SeqCst);
    let Some(key) = config::pinned_key() else {
        bail!("this build has no Mestra key");
    };
    let dir = state_dir();
    let text = std::fs::read_to_string(dir.join("host.conf"))?;
    let serial_path = dir.join("host.serial");
    let last = read_i64(&serial_path)
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(0);
    let cfg: HostConfig = config::load(&key, &text, last)?;
    // Options first: nothing that reads a server or an id may run before they are pinned.
    apply_locked_options(&cfg);
    hbb_common::config::Config::set_id(&cfg.screen_id_text);
    // Only the process that serves sessions (`--server`) owns the nonce record; the SCM service process must not touch it.
    let serve = std::env::args().any(|a| a == "--server");
    if serve {
        let now = system_unix();
        let f = facts(&dir);
        let verdict = state::judge(&f, now);
        let store = FileNonceStore::open(
            &dir.join("nonces"),
            NONCE_CAP,
            MAX_TICKET_LIFETIME + 120,
            now,
        )?;
        let mut gate = Gate::new(cfg.clone(), key, store);
        match verdict {
            Verdict::Ready { consume_install_ok } => {
                if cfg.serial != last || f.serial.is_none() {
                    std::fs::write(&serial_path, cfg.serial.to_string())?;
                }
                if consume_install_ok {
                    let _ = std::fs::remove_file(dir.join("install.ok"));
                }
            }
            Verdict::Quarantine { until, persist } => {
                if persist {
                    std::fs::write(dir.join("quarantine-until"), until.to_string())?;
                }
                // The new serial is recorded so the config is not lost, but logins stay refused until `until`.
                std::fs::write(&serial_path, cfg.serial.to_string())?;
                gate.quarantine_until(until);
                note = format!("host config loaded; state record lost or held, refusing logins until {until}");
            }
        }
        let hold = *HOLD_UNTIL.lock().unwrap();
        gate.set_hold_until(hold);
        *GATE.lock().unwrap() = Some(gate);
    }
    READY.store(true, Ordering::SeqCst);
    Ok(note)
}

fn apply_locked_options(cfg: &HostConfig) {
    let mut overwrite = hbb_common::config::OVERWRITE_SETTINGS.write().unwrap();
    let mut hard = hbb_common::config::HARD_SETTINGS.write().unwrap();
    // Anything a custom-client or IPC path put there before is replaced, not merged.
    overwrite.clear();
    hard.clear();
    for (k, v) in cfg.locked_options() {
        overwrite.insert(k.to_owned(), v.clone());
        hard.insert(k.to_owned(), v);
    }
}

/// Leave this host's public key for the Player (`host.pub`), which hands it to Mestra to pin. Only the `--server` process calls it,
/// before it registers with the relay. RustDesk stores a newly made pair from a thread of its own, so the file is written only once
/// the pair on disk is the one in use: a key pinned before that could be another one after a restart.
pub fn publish_host_key() -> ResultType<()> {
    use hbb_common::config::Config;
    let pk = Config::get_key_pair().1;
    for _ in 0..100 {
        if Config::stored_public_key() == pk {
            hostkey::write(&state_dir(), &pk)?;
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    bail!("the host's key pair was not stored");
}

/// The Player's heartbeat reports server time less device time (seconds). Out-of-range values are refused upstream
/// (`mestra_host::control`).
pub fn set_clock_offset(secs: i64) {
    *OFFSET.lock().unwrap() = Some((secs, Instant::now()));
}

/// `(now, skew)` to judge a ticket by.
pub fn now_and_skew() -> (i64, i64) {
    let off = OFFSET.lock().unwrap().map(|(secs, at)| Offset {
        secs,
        age_secs: at.elapsed().as_secs(),
    });
    judged_now(system_unix(), off, MAX_OFFSET_AGE)
}

/// Register the platform notice window. Until one is registered, a login that needs the notice is refused.
pub fn set_notice_sink(sink: Box<dyn NoticeSink>) {
    let _ = NOTICE.set(sink);
}

fn sink() -> &'static dyn NoticeSink {
    NOTICE.get_or_init(|| Box::new(NoNotice)).as_ref()
}

/// False when a session that needs the notice could not show it.
pub fn notice_available() -> bool {
    sink().available()
}

/// Blocks until the notice is on the screen. False: it is not, and the session must not go on.
#[must_use]
pub fn show_notice(session_id: [u8; 16], n: Notice) -> bool {
    sink().session_started(session_id, n)
}

/// The kill switch is on. A login that passed the gate just before a HOLD checks this after it has registered.
pub fn is_held() -> bool {
    system_unix() < *HOLD_UNTIL.lock().unwrap()
}

pub fn hide_notice(session_id: [u8; 16]) {
    sink().session_ended(session_id);
}

/// The reason for a screen that cannot run a session: with nobody signed in at the PC there is no desktop to show and no Player, so say
/// that; otherwise `else_`. `--server` runs in the console session, so it can tell (the logon screen has no user).
pub fn no_screen_reason(else_: &'static str) -> &'static str {
    if crate::platform::is_prelogin() {
        why::NOUSER
    } else {
        else_
    }
}

/// The only way a session is admitted. `Err` carries the words for the log and the reason the viewer is told (`mestra_host::login::why`).
pub fn login(
    username: &str,
    password: &[u8],
    kind: SessionKind,
    stream_secured: bool,
) -> Result<Admission, Declined> {
    if !WATCH.lock().unwrap().fresh(Instant::now()) {
        return Err(Declined::new(
            no_screen_reason(why::NOPLAYER),
            "the Player was not heard just now, so nobody could end the session",
        ));
    }
    let (now, skew) = now_and_skew();
    let mut guard = GATE.lock().unwrap();
    let Some(gate) = guard.as_mut() else {
        return Err(Declined::new(why::HOLD, "host not configured"));
    };
    let adm = gate
        .login(&LoginInput {
            username,
            password,
            kind,
            stream_secured,
            now,
            skew,
        })
        .map_err(|r| Declined::new(r.reason(), format!("{r:?}")))?;
    // A session whose config or ticket asks for the notice never runs unannounced.
    if adm.notice.is_some() && !notice_available() {
        return Err(Declined::new(
            no_screen_reason(why::NONOTICE),
            "notice required but no notice window is available",
        ));
    }
    Ok(adm)
}

/// What the Player's commands do to this process.
pub struct LiveHost;

impl Host for LiveHost {
    fn end_session(&self, session_id: &[u8; 16], why: &'static str) {
        signal::end_session(session_id, why);
    }
    fn end_all(&self, why: &'static str) {
        signal::end_all(why);
    }
    fn set_clock_offset(&self, secs: i64) {
        set_clock_offset(secs);
    }
    fn hold_until(&self, t: i64) {
        *HOLD_UNTIL.lock().unwrap() = t;
        if let Some(g) = GATE.lock().unwrap().as_mut() {
            g.set_hold_until(t);
        }
    }
    fn describe(&self, session_id: [u8; 16], d: Details) {
        signal::set_idle(&session_id, d.idle);
        sink().describe(session_id, d.who, d.left);
    }
    fn sessions(&self) -> Vec<[u8; 16]> {
        signal::sessions()
    }
    fn ended(&self) -> Vec<([u8; 16], &'static str)> {
        signal::take_ended()
    }
}

/// One line from the control pipe. The pipe is SYSTEM-only; the lines are still parsed strictly.
pub fn answer_control_line(line: &str) -> String {
    let answer = control::answer(line, system_unix(), &LiveHost);
    WATCH.lock().unwrap().answered(&answer, Instant::now());
    answer
}

/// Start to end what must end without being told: every session while the Player is silent (`mestra_host::watch`), one that
/// nobody uses, one whose notice can't be shown, and one someone at the screen ends. And the host itself, after seven days with no
/// Player. Once, before registering.
pub fn watch_sessions() {
    std::thread::spawn(|| {
        let mut was = true; // nobody has spoken yet
        let alone_path = state_dir().join("alone");
        let kept = read_i64(&alone_path).and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
        let mut alone = Alone::new(std::time::Duration::from_secs(kept));
        let mut kept_min = kept / 60;
        loop {
            // At a random time, from the operating system's source: a cover that learned when the looks come would uncover the notice just for each.
            let random = {
                use hbb_common::rand::RngCore as _;
                hbb_common::rand::rngs::OsRng.next_u32()
            };
            std::thread::sleep(mestra_host::notice::look_interval(random));
            let notices = sink().check(Instant::now());
            for (id, first) in notices.pressed {
                if first {
                    hbb_common::log::info!("mestra remote: End now was pressed at the screen");
                }
                signal::end_session(&id, sessions::SCREEN);
            }
            for id in notices.restart {
                hbb_common::log::warn!("mestra remote: a session's notice went away: putting it back");
                std::thread::spawn(move || sink().restart(id)); // it waits for the window
            }
            for (id, first) in notices.end {
                if first {
                    hbb_common::log::error!("mestra remote: a session's notice can't be shown: ending the session");
                }
                signal::end_session(&id, sessions::LOST);
            }
            let heard = WATCH.lock().unwrap().fresh(Instant::now());
            #[cfg(windows)]
            let listening = pipe::listening();
            #[cfg(not(windows))]
            let listening = true;
            let off = alone.tick(heard, listening, Instant::now());
            let min = alone.ran().as_secs() / 60;
            // A start takes a moment to hear the Player, so it is kept by the ten minutes and a write is rare.
            if min >= kept_min + 10 || min < kept_min {
                kept_min = min;
                if let Err(e) = std::fs::write(&alone_path, alone.ran().as_secs().to_string()) {
                    hbb_common::log::warn!("mestra remote: time without a Player not kept: {e}");
                }
            }
            if off {
                turn_off();
            }
            let silent = WATCH.lock().unwrap().silent(Instant::now());
            if silent {
                signal::end_all(sessions::LOST);
            }
            signal::end_idle();
            if silent != was {
                was = silent;
                let how = if silent { "silent: ending every session" } else { "there" };
                hbb_common::log::warn!("mestra remote: the Player is {how}");
            }
        }
    });
}

/// Nobody looks after this host any more: its service is disabled and stopped, so it is off the relay and stays off over a restart. The
/// files stay; an install puts it back to work.
fn turn_off() {
    hbb_common::log::error!("mestra remote: no Player for seven days: turning this host off");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let sc = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join("sc.exe");
        for args in [&["config", SERVICE, "start=", "disabled"][..], &["stop", SERVICE][..]] {
            match std::process::Command::new(&sc).args(args).creation_flags(CREATE_NO_WINDOW).status() {
                Ok(s) if s.success() => {}
                r => hbb_common::log::error!("mestra remote: sc {args:?}: {r:?}"),
            }
        }
        // Stopping the service ends this process. If it could not be stopped, it would only start another.
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

/// The service's name (deploy/install-mestra-remote.ps1).
#[cfg(windows)]
const SERVICE: &str = "MestraRemote";

/// `mestra-build-commit=<40 hex digits or "uncommitted">`, in one piece in the exe: Mestra's build script looks for it there.
#[used]
static BUILD_STAMP: &str = concat!("mestra-build-commit=", env!("MESTRA_BUILD_COMMIT"));

/// The commit this host was built from, or "uncommitted".
pub fn build_commit() -> &'static str {
    mestra_host::commit::reported(BUILD_STAMP.split_once('=').map_or("", |s| s.1))
}
