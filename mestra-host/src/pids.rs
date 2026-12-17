//! The banners this host started, for the standby to tell them from any other window of the same name. The host writes one line for each live
//! banner process to `notice-pids` in its state folder (`%ProgramData%\Mestra\Remote`, which only SYSTEM and Administrators can change, set by the
//! installer), and the standby (SYSTEM) leaves above it only a window of one of those processes.
//!
//! Format: UTF-8 text, one banner per line, `<process id> <creation time>\n`, both decimal. The creation time is the process's `CreationTime`
//! as a Windows FILETIME (100 ns ticks since 1601, as one number), so that a process id that Windows has given to another program since is
//! not taken for a banner: the standby compares both. Lines are in ascending order of process id. An empty file means no banner. A line that
//! does not read as two numbers is to be ignored.
//!
//! The file is written whole to `notice-pids.tmp` and renamed over `notice-pids`, so a reader sees one list or the other and never half of one.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

pub const FILE: &str = "notice-pids";

/// The live banners: process id and creation time.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Banners(BTreeMap<u32, u64>);

impl Banners {
    pub fn add(&mut self, pid: u32, created: u64) {
        self.0.insert(pid, created);
    }

    pub fn remove(&mut self, pid: u32) {
        self.0.remove(&pid);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// The file's text.
    pub fn render(&self) -> String {
        self.0.iter().map(|(p, c)| format!("{p} {c}\n")).collect()
    }

    /// What a reader makes of the file's text: lines that don't read as two numbers are left out.
    pub fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .filter_map(|l| {
                    let (p, c) = l.split_once(' ')?;
                    Some((p.parse().ok()?, c.parse().ok()?))
                })
                .collect(),
        )
    }

    pub fn contains(&self, pid: u32, created: u64) -> bool {
        self.0.get(&pid) == Some(&created)
    }
}

/// How often a write is tried, and how long to wait between tries. The standby reads the file about once a second without letting it be
/// replaced, so the rename can fail for the few milliseconds it holds it open.
pub const TRIES: u32 = 5;
pub const PAUSE: std::time::Duration = std::time::Duration::from_millis(20);

/// Does `op` until it works, at most `tries` times, calling `pause` between tries; the last error if none did.
pub fn retry<E>(tries: u32, mut op: impl FnMut() -> Result<(), E>, mut pause: impl FnMut()) -> Result<(), E> {
    let mut last = op();
    for _ in 1..tries {
        if last.is_ok() {
            break;
        }
        pause();
        last = op();
    }
    last
}

/// [`write_atomic`], tried [`TRIES`] times [`PAUSE`] apart.
pub fn write_atomic_retried(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    retry(TRIES, || write_atomic(dir, name, text), || std::thread::sleep(PAUSE))
}

/// Writes `text` to `dir/name` whole or not at all: to a temporary file in the same folder, then renamed over it.
pub fn write_atomic(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, dir.join(name))
}
