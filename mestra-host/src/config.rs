//! The signed host configuration. The Mestra service signs it with the same Ed25519 key that signs tickets (a different
//! domain string, so a ticket never parses as a config or the other way round) and the Player writes it to
//! `%ProgramData%\Mestra\Remote\host.conf` (SYSTEM-only ACL). The host verifies it against [`PINNED_KEY`], a build-time
//! constant, and refuses to register or serve when the file is missing, unsigned, malformed or older than the last one seen.
//! There is no default for any field.
//!
//! Format, one `key=value` per line, `\n` endings, every key exactly once, `sig` last:
//! ```text
//! mestra-remote-config 1
//! serial=7
//! screen_id=0b0c...-...        (device UUID, lowercase, hyphenated)
//! relay=relay.example.com:443  (host:port, WSS only)
//! relay_key=<the relay's public key>
//! notice=off|always|notice-only
//! max_session_secs=3600        (1..=14400; the host-local backstop beside the ticket)
//! sig=<base64url, 64 bytes>    (over DOMAIN + every byte before the "sig=" line)
//! ```

use crate::notice::NoticeMode;
use crate::uuid;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};

pub const DOMAIN: &[u8] = b"mestra-remote-config-v1\0";
pub const MAX_SESSION_CEILING: u32 = 4 * 3600;

/// The Mestra verifying key (base64url, 32 bytes), fixed when the host is built: `MESTRA_PINNED_KEY_B64=... cargo build`.
/// Unset, the host has no key and refuses everything.
pub const PINNED_KEY_B64: Option<&str> = option_env!("MESTRA_PINNED_KEY_B64");

/// The pinned key, or `None` when the build has none or it is not a valid key (including all zeros).
pub fn pinned_key() -> Option<VerifyingKey> {
    key_from_b64(PINNED_KEY_B64?)
}

pub fn key_from_b64(s: &str) -> Option<VerifyingKey> {
    let raw: [u8; 32] = URL_SAFE_NO_PAD.decode(s).ok()?.try_into().ok()?;
    if raw == [0u8; 32] {
        return None;
    }
    VerifyingKey::from_bytes(&raw).ok()
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct HostConfig {
    pub serial: u64,
    pub screen_id: [u8; 16],
    /// Canonical text of `screen_id`: what `LoginRequest.username` must equal.
    pub screen_id_text: String,
    pub relay: String,
    pub relay_key: String,
    pub notice: NoticeMode,
    pub max_session_secs: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfigError {
    Malformed,
    Signature,
    /// `serial` is lower than the last config accepted (rollback).
    Rollback,
    /// A relay that is not ours: any rustdesk.com host, an IP address, or not `host:port`.
    Relay,
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "host config is malformed",
            Self::Signature => "host config signature is wrong",
            Self::Rollback => "host config is older than the current one",
            Self::Relay => "host config names a relay that is not allowed",
        })
    }
}
impl std::error::Error for ConfigError {}

/// Verify and parse `text`. `last_serial` is the highest serial this host has accepted (0 if none).
pub fn load(key: &VerifyingKey, text: &str, last_serial: u64) -> Result<HostConfig, ConfigError> {
    let cut = text.rfind("sig=").ok_or(ConfigError::Malformed)?;
    if cut != 0 && text.as_bytes()[cut - 1] != b'\n' {
        return Err(ConfigError::Malformed);
    }
    let (body, tail) = text.split_at(cut);
    let sig_text = tail
        .strip_prefix("sig=")
        .and_then(|s| s.strip_suffix('\n'))
        .ok_or(ConfigError::Malformed)?;
    let raw = URL_SAFE_NO_PAD
        .decode(sig_text)
        .map_err(|_| ConfigError::Malformed)?;
    let sig: [u8; 64] = raw.try_into().map_err(|_| ConfigError::Malformed)?;
    let mut msg = Vec::with_capacity(DOMAIN.len() + body.len());
    msg.extend_from_slice(DOMAIN);
    msg.extend_from_slice(body.as_bytes());
    key.verify_strict(&msg, &Signature::from_bytes(&sig))
        .map_err(|_| ConfigError::Signature)?;
    let cfg = parse_body(body)?;
    if cfg.serial < last_serial {
        return Err(ConfigError::Rollback);
    }
    Ok(cfg)
}

fn parse_body(body: &str) -> Result<HostConfig, ConfigError> {
    let mut lines = body.split('\n');
    if lines.next() != Some("mestra-remote-config 1") {
        return Err(ConfigError::Malformed);
    }
    let (mut serial, mut screen, mut relay, mut relay_key, mut notice, mut max) =
        (None, None, None, None, None, None);
    let mut rest: Vec<&str> = lines.collect();
    if rest.pop() != Some("") {
        return Err(ConfigError::Malformed); // body must end with a newline
    }
    for line in rest {
        let (k, v) = line.split_once('=').ok_or(ConfigError::Malformed)?;
        if v.is_empty() || v.contains(['\r', '\0']) {
            return Err(ConfigError::Malformed);
        }
        let slot = match k {
            "serial" => &mut serial,
            "screen_id" => &mut screen,
            "relay" => &mut relay,
            "relay_key" => &mut relay_key,
            "notice" => &mut notice,
            "max_session_secs" => &mut max,
            _ => return Err(ConfigError::Malformed),
        };
        if slot.replace(v).is_some() {
            return Err(ConfigError::Malformed);
        }
    }
    let screen = need(screen)?;
    let relay = need(relay)?;
    check_relay(relay)?;
    let max_session_secs: u32 = need(max)?.parse().map_err(|_| ConfigError::Malformed)?;
    if max_session_secs == 0 || max_session_secs > MAX_SESSION_CEILING {
        return Err(ConfigError::Malformed);
    }
    Ok(HostConfig {
        serial: need(serial)?.parse().map_err(|_| ConfigError::Malformed)?,
        screen_id: uuid::parse(screen).ok_or(ConfigError::Malformed)?,
        screen_id_text: screen.to_string(),
        relay: relay.to_string(),
        relay_key: need(relay_key)?.to_string(),
        notice: NoticeMode::parse(need(notice)?).ok_or(ConfigError::Malformed)?,
        max_session_secs,
    })
}

impl HostConfig {
    /// The options the host pins (RustDesk `OVERWRITE_SETTINGS`), so that nothing local or remote can change them.
    /// One `relay` serves rendezvous and relay: Mestra fronts both on one WSS endpoint. RustDesk tells the two apart by port
    /// (`check_ws`: rendezvous port gives `/ws/id`, relay port `/ws/relay`), so both names go in without one and the real port
    /// goes in `websocket-port`. With `host:443` in both, the relay socket was opened on `/ws/id`.
    pub fn locked_options(&self) -> Vec<(&'static str, String)> {
        let n = |k| (k, "N".to_string());
        // `check_relay` admitted only `host:port`.
        let (host, port) = self.relay.rsplit_once(':').unwrap_or((&self.relay, "443"));
        vec![
            ("custom-rendezvous-server", host.to_string()),
            ("relay-server", host.to_string()),
            ("websocket-port", port.to_string()),
            ("key", self.relay_key.clone()),
            ("api-server", String::new()),
            ("allow-websocket", "Y".into()),
            ("disable-udp", "Y".into()),
            ("force-always-relay", "Y".into()),
            ("whitelist", String::new()),
            n("direct-server"),
            n("enable-lan-discovery"),
            n("allow-remote-config-modification"),
            n("enable-terminal"),
            n("enable-file-transfer"),
            n("enable-clipboard"),
            n("enable-audio"),
            n("enable-camera"),
            n("enable-tunnel"),
            n("enable-remote-restart"),
            n("enable-record-session"),
            n("enable-block-input"),
            n("enable-privacy-mode"),
            n("enable-remote-printer"),
            n("allow-auto-update"),
            n("enable-check-update"),
            n("allow-insecure-tls-fallback"),
        ]
    }
}

fn need(o: Option<&str>) -> Result<&str, ConfigError> {
    o.ok_or(ConfigError::Malformed)
}

fn check_relay(r: &str) -> Result<(), ConfigError> {
    let (host, port) = r.rsplit_once(':').ok_or(ConfigError::Relay)?;
    let host = host.to_ascii_lowercase();
    let ok_host = !host.is_empty()
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-');
    // WSS needs a name to check the certificate against; RustDesk dials an IP address over plain `ws://`.
    let named = host.parse::<std::net::IpAddr>().is_err()
        && host.rsplit('.').next().is_some_and(|l| l.bytes().any(|c| c.is_ascii_alphabetic()));
    let ours = !(host == "rustdesk.com" || host.ends_with(".rustdesk.com"));
    if ok_host && named && ours && port.parse::<u16>().is_ok_and(|p| p != 0) {
        Ok(())
    } else {
        Err(ConfigError::Relay)
    }
}
