//! Single-use nonces. A ticket is redeemed once: its nonce is recorded durably *before* the session is let in, so a crash
//! between the two cannot open a replay.
//!
//! * Bounded: at most `cap` live nonces. When full, new tickets are refused; an unexpired nonce is never evicted, because
//!   forgetting it would reopen replay.
//! * Pruned: an entry is dropped once no ticket carrying it could still pass the time check (`expires + retain_skew <= now`),
//!   and only inside `redeem`, with the time of a ticket that already passed that check (never at open, when the clock may be wrong).
//! * Persistent: [`FileNonceStore`] appends 24-byte records (nonce, expires) and `fsync`s before returning. Compaction replaces the file
//!   by rename without syncing the directory, so a power cut during compaction can lose the rename (the old, longer file survives). The
//!   store lets go of its own handle on the file before the rename (Windows will not replace a file that is open, whatever the sharing), and
//!   opens it again after. Compaction only tidies: the ticket's record is on disk before it starts, so a compaction that fails does not fail
//!   the ticket, and is tried again at the next redeem. The file must be
//!   writable by SYSTEM only (it sits beside the host's other state under `%ProgramData%`).
//! * Fail closed: any write error refuses the ticket; an unreadable or corrupt file is set aside and the store refuses
//!   everything for `QUARANTINE_SECS`, the longest a ticket may live.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The longest a ticket may live (`expires - not_before`), and so how long a lost store must refuse.
pub const MAX_TICKET_LIFETIME: i64 = 3600;
const MAGIC: &[u8; 4] = b"MRN1";
const REC: usize = 24;

#[derive(Debug)]
pub enum NonceError {
    Replayed,
    Full,
    /// The store lost its record recently and is refusing everything until tickets from before the loss have expired.
    Quarantined,
    Io(io::Error),
}

impl fmt::Display for NonceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Replayed => f.write_str("ticket was already used"),
            Self::Full => f.write_str("too many live tickets"),
            Self::Quarantined => {
                f.write_str("ticket record was reset, waiting for old tickets to expire")
            }
            Self::Io(e) => write!(f, "ticket record write failed: {e}"),
        }
    }
}
impl std::error::Error for NonceError {}

pub trait NonceStore {
    /// Record `nonce` (of a ticket expiring at `expires`) as used at `now`, or say why not. `Ok` means it is durable.
    fn redeem(&mut self, nonce: &[u8; 16], expires: i64, now: i64) -> Result<(), NonceError>;
}

#[derive(Debug)]
pub struct MemNonceStore {
    cap: usize,
    retain_skew: i64,
    refuse_until: i64,
    live: BTreeMap<[u8; 16], i64>,
}

impl MemNonceStore {
    /// `retain_skew` must be at least the widest skew the verifier ever allows.
    pub fn new(cap: usize, retain_skew: i64) -> Self {
        Self {
            cap,
            retain_skew,
            refuse_until: i64::MIN,
            live: BTreeMap::new(),
        }
    }
    pub fn len(&self) -> usize {
        self.live.len()
    }
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }
    /// Drops what can no longer matter; true if anything went.
    fn prune(&mut self, now: i64) -> bool {
        let skew = self.retain_skew;
        let before = self.live.len();
        self.live.retain(|_, exp| now < exp.saturating_add(skew));
        self.live.len() != before
    }
    /// Checks and inserts in memory only. Returns whether pruning happened.
    fn admit(&mut self, nonce: &[u8; 16], expires: i64, now: i64) -> Result<bool, NonceError> {
        if now < self.refuse_until {
            return Err(NonceError::Quarantined);
        }
        let pruned = self.prune(now);
        if self.live.contains_key(nonce) {
            return Err(NonceError::Replayed);
        }
        if self.live.len() >= self.cap {
            return Err(NonceError::Full);
        }
        self.live.insert(*nonce, expires);
        Ok(pruned)
    }
}

impl NonceStore for MemNonceStore {
    fn redeem(&mut self, nonce: &[u8; 16], expires: i64, now: i64) -> Result<(), NonceError> {
        self.admit(nonce, expires, now).map(|_| ())
    }
}

#[derive(Debug)]
pub struct FileNonceStore {
    mem: MemNonceStore,
    path: PathBuf,
    /// Open for append; `None` while the file is being replaced, or when it could not be opened again (the next redeem tries).
    file: Option<File>,
    /// A compaction is owed: entries were pruned from memory and the file still holds them.
    compact_due: bool,
}

/// Opens the record for append. In tests, the next opens can be refused.
fn open_append(path: &Path) -> io::Result<File> {
    #[cfg(test)]
    if FAIL_OPENS.with(|n| n.get()) > 0 {
        FAIL_OPENS.with(|n| n.set(n.get() - 1));
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "open refused"));
    }
    OpenOptions::new().append(true).open(path)
}

fn write_all_records(f: &mut File, live: &BTreeMap<[u8; 16], i64>) -> io::Result<()> {
    f.write_all(MAGIC)?;
    for (n, e) in live {
        f.write_all(n)?;
        f.write_all(&e.to_be_bytes())?;
    }
    f.sync_all()
}

impl FileNonceStore {
    /// Opens (creating if absent) the record at `path`. A partial last record is dropped (a crash while appending: that
    /// ticket was never let in, because the append is synced before `redeem` returns). A file that is not ours is moved
    /// to `<path>.bad` and the store refuses everything until `now + MAX_TICKET_LIFETIME + retain_skew`.
    pub fn open(path: &Path, cap: usize, retain_skew: i64, now: i64) -> io::Result<Self> {
        let mut mem = MemNonceStore::new(cap, retain_skew);
        let mut dirty = false;
        match fs::read(path) {
            Ok(bytes) if bytes.is_empty() => dirty = true,
            Ok(bytes) if bytes.len() >= 4 && &bytes[..4] == MAGIC => {
                let body = &bytes[4..];
                if body.len() % REC != 0 {
                    dirty = true;
                }
                for r in body.chunks_exact(REC) {
                    let n: [u8; 16] = r[..16].try_into().expect("16 bytes");
                    let e = i64::from_be_bytes(r[16..].try_into().expect("8 bytes"));
                    mem.live.insert(n, e);
                }
            }
            Ok(_) => {
                let mut bad = path.as_os_str().to_owned();
                bad.push(".bad");
                fs::rename(path, PathBuf::from(bad))?;
                mem.refuse_until = now
                    .saturating_add(MAX_TICKET_LIFETIME)
                    .saturating_add(retain_skew);
                dirty = true;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => dirty = true,
            Err(e) => return Err(e),
        }
        // No pruning here: at start the clock may be the device's own and wrong (no Mestra offset yet), and a fast clock would
        // drop live nonces and reopen replay. Entries are pruned in `redeem`, by the time of a ticket that has passed its time check.
        let file = Self::rewrite(path, &mem, dirty)?;
        Ok(Self {
            mem,
            path: path.to_owned(),
            file: Some(file),
            compact_due: false,
        })
    }

    /// Writes the live set to `<path>.tmp` and renames it over `path` (when `dirty`), then opens for append.
    fn rewrite(path: &Path, mem: &MemNonceStore, dirty: bool) -> io::Result<File> {
        if dirty {
            let mut tmp = path.as_os_str().to_owned();
            tmp.push(".tmp");
            let tmp = PathBuf::from(tmp);
            let mut f = File::create(&tmp)?;
            write_all_records(&mut f, &mem.live)?;
            drop(f);
            #[cfg(test)]
            if FAIL_REPLACES.with(|n| n.get()) > 0 {
                FAIL_REPLACES.with(|n| n.set(n.get() - 1));
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "replace refused"));
            }
            fs::rename(&tmp, path)?;
        }
        open_append(path)
    }

    pub fn len(&self) -> usize {
        self.mem.len()
    }
    pub fn is_empty(&self) -> bool {
        self.mem.is_empty()
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
thread_local! {
    /// Replacements, and opens for append, to refuse, in tests.
    static FAIL_REPLACES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static FAIL_OPENS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// For tests: the next `n` replacements of the file are refused.
#[cfg(test)]
pub(crate) fn refuse_replaces(n: u32) {
    FAIL_REPLACES.with(|c| c.set(n));
}

/// For tests: the next `n` opens of the record for append are refused.
#[cfg(test)]
pub(crate) fn refuse_opens(n: u32) {
    FAIL_OPENS.with(|c| c.set(n));
}

impl FileNonceStore {
    /// Rewrites the file with the live set, if owed. Housekeeping: the records it keeps are on disk already, so a failure is only owed again.
    fn compact(&mut self) {
        // Let go of the handle first: Windows will not rename over a file that is open. The file on disk is whole all the while, and the
        // new one is complete and synced before it replaces the old.
        self.file = None;
        match Self::rewrite(&self.path, &self.mem, true) {
            Ok(f) => {
                self.file = Some(f);
                self.compact_due = false;
            }
            Err(_) => {
                self.compact_due = true;
                self.file = open_append(&self.path).ok();
            }
        }
    }
}

impl NonceStore for FileNonceStore {
    fn redeem(&mut self, nonce: &[u8; 16], expires: i64, now: i64) -> Result<(), NonceError> {
        let pruned = self.mem.admit(nonce, expires, now)?;
        self.compact_due |= pruned;
        let result = (|| -> io::Result<()> {
            // Append and sync the record first, so that a power cut during compaction (rename without a directory sync)
            // leaves the old, longer file WITH this nonce in it. Only then compact.
            let mut rec = [0u8; REC];
            rec[..16].copy_from_slice(nonce);
            rec[16..].copy_from_slice(&expires.to_be_bytes());
            if self.file.is_none() {
                self.file = Some(open_append(&self.path)?);
            }
            let file = self.file.as_mut().expect("opened above");
            file.write_all(&rec)?;
            file.sync_all()
        })();
        if let Err(e) = result {
            self.mem.live.remove(nonce);
            return Err(NonceError::Io(e));
        }
        if self.compact_due {
            self.compact();
        }
        Ok(())
    }
}

impl<T: NonceStore + ?Sized> NonceStore for &mut T {
    fn redeem(&mut self, nonce: &[u8; 16], expires: i64, now: i64) -> Result<(), NonceError> {
        (**self).redeem(nonce, expires, now)
    }
}
