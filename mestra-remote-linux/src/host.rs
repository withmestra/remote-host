// SPDX-License-Identifier: AGPL-3.0-only
//! The host's process-wide state: the login gate, who is connected, the notice, the Player's heartbeat. The decisions are
//! `mestra-host`'s and `mestra-ticket`'s (the same code the Windows host runs); this ties them to Linux: a state folder, the screen's
//! notice band, a control socket instead of a named pipe, and no GUI thread. It follows `rustdesk/src/mestra/mod.rs`.

use crate::encode::Factory;
use crate::frame::Hub;
use crate::launcher::LinuxLauncher;
use crate::screen::{InputSink, Overlay};
use ed25519_dalek::{SigningKey, VerifyingKey};
use mestra_host::config::{self, HostConfig};
use mestra_host::control::{self, Details};
use mestra_host::login::{why, Admission, Declined, Gate, LoginInput};
use mestra_host::notice::{BannerSink, NoticeSink};
use mestra_host::pacing::Pacer;
use mestra_host::sessions::{self, Registry, CLOSED, IDLE, LIMIT};
use mestra_host::state::{self, StateFacts, Verdict};
use mestra_host::watch::{Alone, Watch};
use mestra_host::{hostkey, uuid};
use mestra_ticket::clock::{judged_now, system_unix, Offset};
use mestra_ticket::nonce::MAX_TICKET_LIFETIME;
use mestra_ticket::{FileNonceStore, SessionKind};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a Player-reported clock offset is trusted (seconds).
const MAX_OFFSET_AGE: u64 = 300;
const NONCE_CAP: usize = 4096;

/// The screen the host runs on.
pub struct Screen {
    pub hub: Arc<Hub>,
    pub input: Arc<dyn InputSink>,
    pub overlay: Arc<dyn Overlay>,
    /// The output's size in pixels.
    pub size: (u32, u32),
}

pub struct Host {
    pub cfg: HostConfig,
    pub screen: Screen,
    pub encoder: Arc<Factory>,
    pub state_dir: PathBuf,
    /// The key this host signs its identity with (its public half is what Mestra pins, from `host.pub`).
    pub identity: SigningKey,
    /// What the relay keeps this host's registration by.
    pub reg_uuid: [u8; 16],
    pub commit: String,
    key: VerifyingKey,
    gate: Mutex<Gate<FileNonceStore>>,
    registry: Mutex<Registry>,
    pacers: Mutex<HashMap<i32, Pacer>>,
    offset: Mutex<Option<(i64, Instant)>>,
    hold_until: Mutex<i64>,
    watch: Mutex<Watch>,
    notice: Box<dyn NoticeSink>,
    next_conn: AtomicI32,
    /// The connection that may send input, if there is one: at most one at a time, because all of them play into one virtual keyboard.
    controller: Mutex<Option<i32>>,
    /// Set once the host should stop (a signal, or seven days without a Player).
    pub stopping: AtomicBool,
    /// What `init` decided, for the log.
    pub note: String,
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

/// The identity key and registration uuid, made once and kept (0600) in the state folder.
fn identity(dir: &Path) -> std::io::Result<(SigningKey, [u8; 16])> {
    use std::os::unix::fs::OpenOptionsExt;
    let make = |path: PathBuf, n: usize| -> std::io::Result<Vec<u8>> {
        if let Ok(b) = std::fs::read(&path) {
            if b.len() == n {
                return Ok(b);
            }
        }
        let mut b = vec![0u8; n];
        getrandom::getrandom(&mut b).map_err(|e| std::io::Error::other(e.to_string()))?;
        let tmp = path.with_extension("tmp");
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
            f.write_all(&b)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(b)
    };
    let seed: [u8; 32] = make(dir.join("host.key"), 32)?.try_into().expect("32 bytes");
    let reg: [u8; 16] = make(dir.join("host.uuid"), 16)?.try_into().expect("16 bytes");
    Ok((SigningKey::from_bytes(&seed), reg))
}

impl Host {
    /// Loads the signed config, opens the nonce record and builds the gate. Any failure leaves nothing to serve with: the caller exits
    /// and the relay never hears of this screen.
    pub fn open(dir: &Path, key: VerifyingKey, screen: Screen, encoder: Arc<Factory>, commit: &str, overlay_enabled: bool) -> Result<Arc<Self>, String> {
        let text = std::fs::read_to_string(dir.join("host.conf")).map_err(|e| format!("host.conf: {e}"))?;
        let serial_path = dir.join("host.serial");
        let last = read_i64(&serial_path).and_then(|v| u64::try_from(v).ok()).unwrap_or(0);
        let cfg = config::load(&key, &text, last).map_err(|e| e.to_string())?;
        let (identity, reg_uuid) = identity(dir).map_err(|e| format!("identity: {e}"))?;
        hostkey::write(dir, identity.verifying_key().as_bytes()).map_err(|e| format!("host.pub: {e}"))?;
        let now = system_unix();
        let f = facts(dir);
        let verdict = state::judge(&f, now);
        let store = FileNonceStore::open(&dir.join("nonces"), NONCE_CAP, MAX_TICKET_LIFETIME + 120, now).map_err(|e| format!("nonces: {e}"))?;
        let mut gate = Gate::new(cfg.clone(), key, store);
        let mut note = "host config loaded".to_owned();
        match verdict {
            Verdict::Ready { consume_install_ok } => {
                if cfg.serial != last || f.serial.is_none() {
                    std::fs::write(&serial_path, cfg.serial.to_string()).map_err(|e| e.to_string())?;
                }
                if consume_install_ok {
                    let _ = std::fs::remove_file(dir.join("install.ok"));
                }
            }
            Verdict::Quarantine { until, persist } => {
                if persist {
                    std::fs::write(dir.join("quarantine-until"), until.to_string()).map_err(|e| e.to_string())?;
                }
                std::fs::write(&serial_path, cfg.serial.to_string()).map_err(|e| e.to_string())?;
                gate.quarantine_until(until);
                note = format!("host config loaded; state record lost or held, refusing logins until {until}");
            }
        }
        let launcher = LinuxLauncher::new(screen.overlay.clone(), screen.hub.clone(), screen.size);
        let notice: Box<dyn NoticeSink> = if overlay_enabled { Box::new(BannerSink::new(launcher)) } else { Box::new(mestra_host::notice::NoNotice) };
        Ok(Arc::new(Self {
            cfg,
            screen,
            encoder,
            state_dir: dir.to_owned(),
            identity,
            reg_uuid,
            commit: mestra_host::commit::reported(commit).to_owned(),
            key,
            gate: Mutex::new(gate),
            registry: Mutex::default(),
            pacers: Mutex::default(),
            offset: Mutex::new(None),
            hold_until: Mutex::new(0),
            watch: Mutex::new(Watch::new()),
            notice,
            controller: Mutex::new(None),
            next_conn: AtomicI32::new(1),
            stopping: AtomicBool::new(false),
            note,
        }))
    }

    /// Takes the one place for input. False when another connection has it.
    pub fn claim_control(&self, conn: i32) -> bool {
        let mut c = self.controller.lock().unwrap();
        if c.is_some() {
            return false;
        }
        *c = Some(conn);
        true
    }

    pub fn release_control(&self, conn: i32) {
        let mut c = self.controller.lock().unwrap();
        if *c == Some(conn) {
            *c = None;
        }
    }

    pub fn hostname(&self) -> String {
        std::fs::read_to_string("/proc/sys/kernel/hostname").or_else(|_| std::fs::read_to_string("/etc/hostname")).map(|s| s.trim().to_owned()).unwrap_or_default()
    }

    pub fn new_conn_id(&self) -> i32 {
        self.next_conn.fetch_add(1, Ordering::SeqCst)
    }

    fn now_and_skew(&self) -> (i64, i64) {
        let off = self.offset.lock().unwrap().map(|(secs, at)| Offset { secs, age_secs: at.elapsed().as_secs() });
        judged_now(system_unix(), off, MAX_OFFSET_AGE)
    }

    pub fn is_held(&self) -> bool {
        system_unix() < *self.hold_until.lock().unwrap()
    }

    /// The only way a session is admitted. `Err` carries the words for the log and the reason the viewer is told (`mestra_host::login::why`).
    pub fn login(&self, username: &str, password: &[u8], kind: SessionKind, stream_secured: bool) -> Result<Admission, Declined> {
        if !self.watch.lock().unwrap().fresh(Instant::now()) {
            return Err(Declined::new(why::NOPLAYER, "the Player was not heard just now, so nobody could end the session"));
        }
        // Before the ticket is looked at, so none is spent on a screen that cannot show what it is asked to: no capture left, or no overlay
        // for a configuration that needs the notice.
        if self.screen.hub.is_closed() {
            return Err(Declined::new(why::NOPLAYER, "the screen's capture has ended"));
        }
        if self.cfg.notice != mestra_host::notice::NoticeMode::Off && !self.notice.available() {
            return Err(Declined::new(why::NONOTICE, "the notice is required and this screen cannot show it"));
        }
        let (now, skew) = self.now_and_skew();
        // A good ticket to control a screen that someone else is controlling is not spent: it still works once they have gone.
        if !self.is_held() && stream_secured && self.controller.lock().unwrap().is_some() {
            let ticket = mestra_ticket::parse_password(password).and_then(|t| mestra_ticket::verify_at(&self.key, t));
            let good = |t: &mestra_ticket::Ticket| t.screen_id == self.cfg.screen_id && now + skew >= t.not_before && now - skew < t.expires;
            if ticket.is_ok_and(|t| good(&t) && t.perms.has(mestra_ticket::Perms::CONTROL)) {
                return Err(Declined::new(why::BUSY, "another session has the keyboard"));
            }
        }
        let adm = self.gate.lock().unwrap().login(&LoginInput { username, password, kind, stream_secured, now, skew }).map_err(|r| Declined::new(r.reason(), format!("{r:?}")))?;
        if adm.notice.is_some() && !self.notice.available() {
            return Err(Declined::new(why::NONOTICE, "notice required but no notice is available"));
        }
        Ok(adm)
    }

    /// Blocks until the notice is on the screen. False: it is not, and the session must not go on.
    #[must_use]
    pub fn show_notice(&self, session: [u8; 16], n: mestra_host::notice::Notice) -> bool {
        self.notice.session_started(session, n)
    }

    pub fn hide_notice(&self, session: [u8; 16]) {
        self.notice.session_ended(session);
    }

    // ---- who is connected ----

    /// Every connection here carries the screen, so its viewer closing it is the viewer ending the session.
    pub fn register(&self, session: [u8; 16], conn: i32) {
        let mut r = self.registry.lock().unwrap();
        r.register(session, conn, Instant::now());
        r.is_main(conn);
    }

    /// The viewer sent its close reason: it ended the session, which is not a link that dropped.
    pub fn viewer_closed(&self, conn: i32) {
        self.registry.lock().unwrap().viewer_closed(conn);
    }

    pub fn controls(&self, session: &[u8; 16]) {
        self.registry.lock().unwrap().controls(session, Instant::now());
    }

    pub fn touch(&self, session: &[u8; 16]) {
        self.registry.lock().unwrap().touch(session, Instant::now());
    }

    pub fn unregister(&self, session: &[u8; 16], conn: i32) {
        self.registry.lock().unwrap().unregister(session, conn);
        self.pacers.lock().unwrap().remove(&conn);
    }

    /// What the viewer is told when this connection has to close; `None` while it may go on.
    pub fn closed(&self, conn: i32) -> Option<String> {
        self.registry.lock().unwrap().why(conn).map(|why| format!("{CLOSED}{why}"))
    }

    pub fn end_at_limit(&self, conn: i32) {
        self.registry.lock().unwrap().end_conn(conn, LIMIT);
    }

    pub fn sessions_open(&self) -> usize {
        self.registry.lock().unwrap().list().len()
    }

    // ---- pacing ----

    pub fn paced_send(&self, conn: i32) -> i64 {
        self.pacers.lock().unwrap().entry(conn).or_default().sent(Instant::now())
    }

    pub fn echoed(&self, conn: i32, seq: i64) {
        if let Some(p) = self.pacers.lock().unwrap().get_mut(&conn) {
            p.echoed(seq, Instant::now());
        }
    }

    pub fn has_room(&self, conn: i32) -> bool {
        self.pacers.lock().unwrap().get_mut(&conn).is_none_or(|p| p.has_room(Instant::now()))
    }

    // ---- the Player ----

    /// One line from the control socket.
    pub fn answer_control_line(&self, line: &str) -> String {
        let answer = control::answer(line, system_unix(), &Live(self));
        self.watch.lock().unwrap().answered(&answer, Instant::now());
        answer
    }

    /// Ends what must end without being told: every session while the Player is silent, one nobody uses, one whose notice can't be
    /// shown, one someone at the screen ends. Runs until the host stops. Returns the thread.
    pub fn watch_sessions(self: &Arc<Self>) -> std::thread::JoinHandle<()> {
        let me = self.clone();
        std::thread::spawn(move || {
            let mut was = true;
            let alone_path = me.state_dir.join("alone");
            let kept = read_i64(&alone_path).and_then(|s| u64::try_from(s).ok()).unwrap_or(0);
            let mut alone = Alone::new(Duration::from_secs(kept));
            let mut kept_min = kept / 60;
            while !me.stopping.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
                me.tick(&mut was, &mut alone, &mut kept_min, &alone_path, Instant::now());
            }
        })
    }

    /// One round of [`watch_sessions`](Self::watch_sessions), with the time given, so a test can drive it.
    pub fn tick(self: &Arc<Self>, was_silent: &mut bool, alone: &mut Alone, kept_min: &mut u64, alone_path: &Path, now: Instant) {
        let notices = self.notice.check(now);
        for (id, first) in notices.pressed {
            if first {
                eprintln!("mestra remote: End now was pressed at the screen");
            }
            self.end_session(&id, sessions::SCREEN);
        }
        for id in notices.restart {
            eprintln!("mestra remote: a session's notice went away: putting it back");
            // `restart` waits for the screen, so it is not done on this thread.
            let me = self.clone();
            std::thread::spawn(move || me.notice.restart(id));
        }
        for (id, first) in notices.end {
            if first {
                eprintln!("mestra remote: a session's notice can't be shown: ending the session");
            }
            self.end_session(&id, sessions::LOST);
        }
        let heard = self.watch.lock().unwrap().fresh(now);
        let off = alone.tick(heard, true, now);
        let min = alone.ran().as_secs() / 60;
        if min >= *kept_min + 10 || min < *kept_min {
            *kept_min = min;
            let _ = std::fs::write(alone_path, alone.ran().as_secs().to_string());
        }
        if off {
            eprintln!("mestra remote: no Player for seven days: stopping");
            self.stopping.store(true, Ordering::SeqCst);
        }
        let silent = self.watch.lock().unwrap().silent(now);
        if silent {
            self.end_all(sessions::LOST);
        }
        let idle = self.registry.lock().unwrap().idle(now);
        for s in idle {
            self.end_session(&s, IDLE);
        }
        if silent != *was_silent {
            *was_silent = silent;
            eprintln!("mestra remote: the Player is {}", if silent { "silent: ending every session" } else { "there" });
        }
    }

    pub fn end_session(&self, session: &[u8; 16], why: &'static str) {
        self.registry.lock().unwrap().end(session, why);
    }

    pub fn end_all(&self, why: &'static str) {
        self.registry.lock().unwrap().end_all(why);
    }
}

/// What the Player's commands do to this process.
struct Live<'a>(&'a Host);

impl control::Host for Live<'_> {
    fn end_session(&self, session_id: &[u8; 16], why: &'static str) {
        self.0.end_session(session_id, why);
    }
    fn end_all(&self, why: &'static str) {
        self.0.end_all(why);
    }
    fn set_clock_offset(&self, secs: i64) {
        *self.0.offset.lock().unwrap() = Some((secs, Instant::now()));
    }
    fn hold_until(&self, t: i64) {
        *self.0.hold_until.lock().unwrap() = t;
        self.0.gate.lock().unwrap().set_hold_until(t);
    }
    fn describe(&self, session_id: [u8; 16], d: Details) {
        self.0.registry.lock().unwrap().set_idle(&session_id, Duration::from_secs(d.idle.into()));
        self.0.notice.describe(session_id, d.who, d.left);
    }
    fn sessions(&self) -> Vec<[u8; 16]> {
        self.0.registry.lock().unwrap().list()
    }
    fn ended(&self) -> Vec<([u8; 16], &'static str)> {
        self.0.registry.lock().unwrap().take_ended()
    }
}

pub fn session_text(id: &[u8; 16]) -> String {
    uuid::text(id)
}
