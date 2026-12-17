//! The host's public key, left for the Player at `%ProgramData%\\Mestra\\Remote\\host.pub` so that Mestra can pin it: the viewer is
//! then told which key to expect by Mestra and not by the relay. It is the public
//! half of the Ed25519 identity key the host signs its session keys with; nothing secret is ever written here.
//!
//! The file is one line: the 32 bytes as base64url without padding (43 characters) and a newline.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use std::io;
use std::path::Path;

pub const FILE: &str = "host.pub";

/// The file's content, or `None` for anything that is not a 32-byte key (all zeros included).
pub fn encode(pk: &[u8]) -> Option<String> {
    (pk.len() == 32 && pk.iter().any(|&b| b != 0)).then(|| format!("{}\n", URL_SAFE_NO_PAD.encode(pk)))
}

/// Write the file in `dir`, whole or not at all: the Player never reads half a key.
pub fn write(dir: &Path, pk: &[u8]) -> io::Result<()> {
    let text = encode(pk).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a 32-byte public key"))?;
    let tmp = dir.join("host.pub.tmp");
    std::fs::write(&tmp, text)?;
    // The Player may have the old file open for a moment, and Windows then refuses the rename: tried again.
    crate::pids::retry(crate::pids::TRIES, || std::fs::rename(&tmp, dir.join(FILE)), || std::thread::sleep(crate::pids::PAUSE))
}
