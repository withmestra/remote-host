// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! Crashes with an encoder open, in a session or in the probe, remembered across restarts in a small file. A GPU driver can take the
//! whole host down and every connection with it, or Windows itself, which would otherwise probe it again at every start. So each
//! crash holds H.264 back for twice as long as the last. The file is on the disk, flushed, before the driver is touched.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DAY: u64 = 24 * 3600;
/// After the first crash; doubles with each further one, and from [`DAY_LONG`] crashes on from a day.
const FIRST_WAIT: u64 = 5 * 60;
const DAY_LONG: u32 = 9;
/// Long, as each try may drop every connection.
const LONGEST_WAIT: u64 = 7 * DAY;
/// Crashes are forgotten after this much time without one.
const FORGET: u64 = 30 * DAY;
/// Most time that one start of the host is believed to be after the one before: enough to end any wait, and not to forget anything.
const MOST_APART: u64 = LONGEST_WAIT;
/// A clock that has moved on by more was wrong before or is now, so it says nothing.
const WRONG_CLOCK: u64 = 90 * DAY;

/// Reads of the file before it counts as damaged, and the pause between them: a virus scanner or a backup may have it.
const READS: u32 = 10;
const READ_PAUSE: Duration = Duration::from_millis(50);

/// What is open now, and so what a crash would be blamed on. In the order of how much that holds H.264 back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Open {
    #[default]
    Nothing,
    Session,
    /// It runs at every start, with nobody asking for it, so that a driver which takes Windows down in it would do so again and
    /// again. One crash is enough for a day's wait.
    Probe,
}

/// The file: these four numbers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Entry {
    open: Open,
    crashes: u32,
    /// Seconds without a crash, as far as the clock can be believed.
    clean: u64,
    /// When `clean` was last brought up to date (Unix seconds).
    seen: u64,
}

impl Entry {
    /// No file is a clean record. `None` is one that says nothing or cannot be read: something went wrong.
    fn read(path: &Path) -> Option<Self> {
        Self::read_with(|| std::fs::read(path), || std::thread::sleep(READ_PAUSE))
    }

    fn read_with(mut read: impl FnMut() -> std::io::Result<Vec<u8>>, mut pause: impl FnMut()) -> Option<Self> {
        for _ in 0..READS {
            match read() {
                Ok(bytes) => return Self::parse(&String::from_utf8_lossy(&bytes)),
                Err(e) if e.kind() == ErrorKind::NotFound => return Some(Self::default()),
                Err(_) => pause(),
            }
        }
        None
    }

    fn parse(text: &str) -> Option<Self> {
        let numbers: Vec<u64> = text.strip_suffix('\n')?.split(' ').map(|w| w.parse().ok()).collect::<Option<_>>()?;
        let [open, crashes, clean, seen] = numbers[..] else { return None };
        let open = match open {
            0 => Open::Nothing,
            1 => Open::Session,
            2 => Open::Probe,
            _ => return None,
        };
        Some(Self { open, crashes: crashes.try_into().ok()?, clean, seen })
    }

    /// The host starts at `now`: brings `clean` up to date, and counts what was left open as a crash.
    fn start(&mut self, now: u64) {
        let apart = now.saturating_sub(self.seen); // a clock that has gone back says nothing either
        if apart <= WRONG_CLOCK {
            self.clean = self.clean.saturating_add(apart.min(MOST_APART));
        }
        if self.clean >= FORGET {
            self.crashes = 0;
        }
        let least = match std::mem::take(&mut self.open) {
            Open::Nothing => None,
            Open::Session => Some(0),
            Open::Probe => Some(DAY_LONG),
        };
        if let Some(least) = least {
            self.crashes = self.crashes.saturating_add(1).max(least);
            self.clean = 0;
        }
        self.seen = now;
        if self.crashes == 0 {
            *self = Self::default();
        }
    }

    /// How much longer to do without H.264.
    fn wait(&self) -> u64 {
        let wait = match self.crashes {
            0 => 0,
            n @ 1..=8 => FIRST_WAIT << (n - 1),
            n => DAY << (n - DAY_LONG).min(20),
        };
        wait.min(LONGEST_WAIT).saturating_sub(self.clean)
    }

    /// A power cut or a blue screen at any moment leaves the old file or the new one, and after this returns, the new one.
    fn write(&self, path: &Path) -> std::io::Result<()> {
        let new = path.with_extension("new");
        let mut file = std::fs::File::create(&new)?;
        writeln!(file, "{} {} {} {}", self.open as u8, self.crashes, self.clean, self.seen)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&new, path)?;
        // The rename too: flushing a file writes out what the disk has yet to learn about it.
        std::fs::OpenOptions::new().write(true).open(path)?.sync_all()
    }
}

/// The host process's own view: one per process.
#[derive(Debug, Default)]
pub struct History {
    path: Option<PathBuf>,
    entry: Entry,
    sessions: u32,
    probes: u32,
}

impl History {
    pub const fn new() -> Self {
        Self { path: None, entry: Entry { open: Open::Nothing, crashes: 0, clean: 0, seen: 0 }, sessions: 0, probes: 0 }
    }

    /// Reads the file and counts the crash it may tell of. Returns the crashes and how much longer to do without H.264.
    /// Until this is called nothing is written.
    pub fn load(&mut self, path: PathBuf, now: u64) -> std::io::Result<(u32, Duration)> {
        let found = Entry::read(&path);
        // A damaged file may have held more, or nothing.
        self.entry = found.clone().unwrap_or(Entry { open: Open::Nothing, crashes: DAY_LONG, clean: 0, seen: now });
        self.entry.start(now);
        let written = if found.as_ref() == Some(&self.entry) { Ok(()) } else { self.entry.write(&path) };
        self.path = Some(path);
        written.map(|()| (self.entry.crashes, Duration::from_secs(self.entry.wait())))
    }

    /// Before a driver is touched. If this fails nothing would be remembered, so do not touch it.
    pub fn opened(&mut self, what: Open) -> std::io::Result<()> {
        *self.count(what) += 1;
        self.note().map_err(|e| {
            *self.count(what) -= 1;
            self.entry.open = self.now_open();
            e
        })
    }

    /// `what` as given to [`History::opened`].
    pub fn closed(&mut self, what: Open) -> std::io::Result<()> {
        *self.count(what) -= 1;
        self.note()
    }

    fn count(&mut self, what: Open) -> &mut u32 {
        if what == Open::Probe { &mut self.probes } else { &mut self.sessions }
    }

    pub fn now_open(&self) -> Open {
        match (self.probes, self.sessions) {
            (0, 0) => Open::Nothing,
            (0, _) => Open::Session,
            _ => Open::Probe,
        }
    }

    /// This process is about to end because it was told to: whatever is open now is no crash.
    pub fn stop(&mut self) -> std::io::Result<()> {
        self.entry.open = Open::Nothing;
        self.path.take().map_or(Ok(()), |p| self.entry.write(&p))
    }

    fn note(&mut self) -> std::io::Result<()> {
        let open = self.now_open();
        match &self.path {
            Some(path) if open != self.entry.open => {
                self.entry.open = open;
                self.entry.write(path)
            }
            _ => Ok(()),
        }
    }
}

/// For the process that watches the host: it ended with this exit code. Signing out, or ending it in Task Manager, kills it in
/// mid-session as a crash does, but says nothing about the driver.
pub fn ended(path: &Path, exit_code: u32) -> std::io::Result<()> {
    match Entry::read(path) {
        Some(mut entry) if entry.open != Open::Nothing && !is_crash(exit_code) => {
            entry.open = Open::Nothing;
            entry.write(path)
        }
        _ => Ok(()), // a damaged file is for the host to judge
    }
}

/// Anything but the known ways of being ended from outside. So 0 is one, as RustDesk's signal handler ends a crashed host with it
/// (`breakdown_signal_handler`); an orderly end calls [`History::stop`] first, whatever its code.
fn is_crash(exit_code: u32) -> bool {
    !matches!(
        exit_code,
        0x4001_0004     // Windows ended it: the session was closing
        | 0xC000_013A   // closed with its console, Ctrl+C
        | 0xC000_0142   // refused to start, as the session was closing
        | 1             // Task Manager, taskkill
        | u32::MAX // the host's own -1, PowerShell's Stop-Process
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct File(PathBuf);

    impl File {
        fn new(name: &str) -> Self {
            let f = Self(std::env::temp_dir().join(format!("mestra-h264-{}-{name}", std::process::id())));
            std::fs::remove_file(&f.0).ok();
            f
        }
        /// A host process starts: crashes so far, and the wait in seconds.
        fn start(&self, now: u64) -> (History, u32, u64) {
            let mut h = History::new();
            let (crashes, wait) = h.load(self.0.clone(), now).unwrap();
            (h, crashes, wait.as_secs())
        }
        fn crash(&self, now: u64) {
            self.start(now).0.opened(Open::Session).unwrap();
        }
    }

    impl Drop for File {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    #[test]
    fn each_crash_holds_h264_back_for_longer_across_restarts() {
        let f = File::new("crash");
        let (mut now, mut waits) = (1_000_000, Vec::new());
        for _ in 0..13 {
            f.crash(now);
            let (_, _, wait) = f.start(now);
            assert_eq!(f.start(now + 60).2, wait - 60, "a restart during the wait neither counts nor starts it again");
            waits.push(wait / 300);
            now += wait;
        }
        let days = [1, 2, 4, 7, 7].map(|d| d * DAY / 300);
        assert_eq!(waits, [&[1, 2, 4, 8, 16, 32, 64, 128][..], &days].concat());
        // It takes a month without one to forget them, however seldom the host starts.
        assert_eq!(f.start(now + 7 * DAY).1, 13);
        assert_eq!(f.start(now + 28 * DAY).1, 13);
        for day in (29..70).step_by(7) {
            f.start(now + day * DAY);
        }
        let (_, crashes, wait) = f.start(now + 70 * DAY);
        assert_eq!((crashes, wait), (0, 0));
    }

    /// A blue screen in the probe would come again at the next start, with nobody there.
    #[test]
    fn a_crash_in_the_probe_waits_a_day_at_once() {
        let f = File::new("probe");
        f.start(5).0.opened(Open::Probe).unwrap();
        assert_eq!(f.start(5).2, DAY);
        f.start(5 + DAY).0.opened(Open::Probe).unwrap();
        assert_eq!(f.start(5 + DAY).2, 2 * DAY);
        // With an encoder of a session open too, it is still the probe's.
        let f = File::new("both");
        let mut h = f.start(5).0;
        h.opened(Open::Probe).unwrap();
        h.opened(Open::Session).unwrap();
        assert_eq!(Entry::read(&f.0).unwrap().open, Open::Probe);
        h.closed(Open::Probe).unwrap();
        assert_eq!(Entry::read(&f.0).unwrap().open, Open::Session);
        assert_eq!(f.start(5).2, 300);
    }

    #[test]
    fn an_orderly_end_is_no_crash() {
        let f = File::new("orderly");
        let (mut h, ..) = f.start(5);
        h.opened(Open::Session).unwrap();
        h.opened(Open::Session).unwrap();
        h.closed(Open::Session).unwrap();
        assert_eq!(Entry::read(&f.0).unwrap().open, Open::Session);
        h.closed(Open::Session).unwrap();
        assert_eq!(Entry::read(&f.0).unwrap().open, Open::Nothing);
        h.opened(Open::Session).unwrap();
        h.stop().unwrap(); // told to end in mid-session
        h.opened(Open::Session).unwrap(); // a session that was just starting
        assert_eq!(f.start(6).1, 0);
    }

    #[test]
    fn the_exit_code_tells_a_crash_from_a_kill() {
        let crashes = [0xC000_0005, 0xC000_0409, 0xE06D_7363, 3, 0, 0xDEAD].map(|code| (code, 1));
        let kills = [0x4001_0004, 0xC000_013A, 0xC000_0142, 1, u32::MAX].map(|code| (code, 0));
        for (code, crashes) in crashes.into_iter().chain(kills) {
            let f = File::new(&format!("exit-{code:x}"));
            f.crash(5);
            ended(&f.0, code).unwrap();
            assert_eq!(f.start(6).1, crashes, "{code:x}");
            ended(&f.0, code).unwrap(); // nothing open: the count stays
            assert_eq!(f.start(7).1, crashes);
        }
    }

    #[test]
    fn a_damaged_file_is_a_reason_to_wait() {
        let f = File::new("damaged");
        for text in ["", "1 2", "what", "0 0 0 x\n", "7 0 0 0\n", "0 0 0 1", "0 0 0\n", "\0\0\0\0\0\0"] {
            std::fs::write(&f.0, text).unwrap();
            let (_, crashes, wait) = f.start(5);
            assert_eq!((crashes, wait), (DAY_LONG, DAY), "{text:?}");
            assert_eq!(f.start(65).2, wait - 60, "and the wait runs out");
        }
    }

    /// The machine goes down while the file is being replaced: whatever is in the half-written one, the old one stands.
    #[test]
    fn a_write_cut_short_leaves_the_old_record() {
        let f = File::new("cut");
        (0..3).for_each(|_| f.crash(5));
        assert_eq!(f.start(5).1, 3);
        let half = f.0.with_extension("new");
        std::fs::write(&half, "").unwrap();
        assert_eq!(f.start(5).1, 3);
        // A folder in its place makes every write fail before the record is touched.
        std::fs::remove_file(&half).ok();
        std::fs::create_dir(&half).unwrap();
        let (mut h, crashes, _) = f.start(5);
        let opened = h.opened(Open::Session);
        std::fs::remove_dir(&half).unwrap();
        assert!(crashes == 3 && opened.is_err() && h.now_open() == Open::Nothing, "not noted, so not to be opened");
        assert_eq!(f.start(5).1, 3);
    }

    /// A crash noted while the clock was ten years ahead.
    #[test]
    fn a_clock_once_far_ahead_does_not_switch_h264_off_for_ever() {
        let f = File::new("clock");
        let now = 1_000_000;
        for _ in 0..12 {
            f.crash(now + 3650 * DAY);
        }
        f.start(now + 3650 * DAY);
        let (_, crashes, wait) = f.start(now);
        assert_eq!((crashes, wait), (12, 7 * DAY));
        for day in 1..=7 {
            assert_eq!(f.start(now + day * DAY).2, (7 - day) * DAY, "every day's restart brings the end nearer");
        }
        assert_eq!(f.start(now + 8 * DAY).1, 12);
    }

    /// A flat battery: the clock starts years or weeks back, and is put right before the host starts again.
    #[test]
    fn a_clock_behind_at_the_start_does_not_make_crashes_be_forgotten() {
        let now = 1_000_000_000;
        for behind in [3650 * DAY, 60 * DAY] {
            // Either the crash itself is found with the clock behind, or an earlier one is looked up with it.
            for found in [now - behind, now - DAY] {
                let f = File::new(&format!("behind-{behind}-{found}"));
                (0..12).for_each(|_| f.crash(found));
                f.start(found);
                assert_eq!(f.start(now - behind).1, 12);
                assert_eq!(f.start(now).1, 12, "{behind} {found}");
                assert_eq!(f.start(now + 1).1, 12);
            }
        }
        // Where the jump is plainly one, it does not end the wait either.
        let f = File::new("behind-wait");
        f.start(now - 3650 * DAY).0.opened(Open::Probe).unwrap();
        f.start(now - 3650 * DAY);
        assert_eq!(f.start(now).2, DAY);
    }

    #[test]
    fn a_file_that_is_busy_for_a_moment_is_not_damaged() {
        let busy = || Err(std::io::Error::from(ErrorKind::PermissionDenied));
        for failures in [0, 1, READS - 1, READS] {
            let (mut reads, mut pauses) = (0, 0);
            let read = || {
                reads += 1;
                if reads <= failures { busy() } else { Ok(b"0 3 60 5\n".to_vec()) }
            };
            let entry = Entry::read_with(read, || pauses += 1);
            assert_eq!(entry.map(|e| e.crashes), (failures < READS).then_some(3), "{failures}");
            assert_eq!(pauses, failures);
        }
        // One that is not there is not waited for.
        assert!(Entry::read_with(|| Err(ErrorKind::NotFound.into()), || panic!("waited")).is_some());
    }
}
