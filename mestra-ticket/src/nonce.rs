//! Single-use nonces. A ticket is redeemed once: its nonce is recorded durably *before* the session is let in, so a crash
//! between the two cannot open a replay.
//!
//! * Bounded: at most `cap` live nonces. When full, new tickets are refused; an unexpired nonce is never evicted, because
//!   forgetting it would reopen replay.
//! * Pruned: an entry is dropped once no ticket carrying it could still pass the time check (`expires + retain_skew <= now`),
//!   and only inside `redeem`, with the time of a ticket that already passed that check (never at open, when the clock may be wrong).
//! * Persistent: [`FileNonceStore`] appends 24-byte records (nonce, expires) and `fsync`s before returning. Compaction replaces the file
//!   by rename without syncing the directory, so a power cut during compaction can lose the rename (the old, longer file survives). The file must be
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
    file: File,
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
            file,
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
            fs::rename(&tmp, path)?;
        }
        OpenOptions::new().append(true).open(path)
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

impl NonceStore for FileNonceStore {
    fn redeem(&mut self, nonce: &[u8; 16], expires: i64, now: i64) -> Result<(), NonceError> {
        let pruned = self.mem.admit(nonce, expires, now)?;
        let result = (|| -> io::Result<()> {
            // Append and sync the record first, so that a power cut during compaction (rename without a directory sync)
            // leaves the old, longer file WITH this nonce in it. Only then compact.
            let mut rec = [0u8; REC];
            rec[..16].copy_from_slice(nonce);
            rec[16..].copy_from_slice(&expires.to_be_bytes());
            self.file.write_all(&rec)?;
            self.file.sync_all()?;
            if pruned {
                self.file = Self::rewrite(&self.path, &self.mem, true)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            self.mem.live.remove(nonce);
            return Err(NonceError::Io(e));
        }
        Ok(())
    }
}

impl<T: NonceStore + ?Sized> NonceStore for &mut T {
    fn redeem(&mut self, nonce: &[u8; 16], expires: i64, now: i64) -> Result<(), NonceError> {
        (**self).redeem(nonce, expires, now)
    }
}
