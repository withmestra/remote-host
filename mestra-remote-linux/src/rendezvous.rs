// SPDX-License-Identifier: AGPL-3.0-only
//! The host's standing connection to the id server (`/ws/id`): it registers this screen's key, and when a viewer is sent here it dials
//! the relay for it. Only the relay in the signed config is ever dialled, whatever a request says; there is no UDP, no direct
//! server, no LAN discovery.

use crate::host::Host;
use mestra_host::uuid;
use crate::net::Conn;
use crate::session;
use crate::wire::{self, rendezvous as rz, RendezvousMessage};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// RustDesk's own: how often a key not yet confirmed is sent again.
const REG_INTERVAL: Duration = Duration::from_secs(12);
const DEFAULT_KEEP_ALIVE: Duration = Duration::from_secs(60);
const RECONNECT: Duration = Duration::from_secs(3);
/// More sessions than a screen is ever asked for at once: a viewer that floods the relay with requests cannot make threads without end.
const MAX_SETUPS: usize = 8;
/// The id server sends small messages.
const ID_FRAME_MAX: usize = 64 * 1024;

pub struct Urls {
    pub id: String,
    pub relay: String,
}

impl Urls {
    /// `relay=host:port` in the signed config: Mestra fronts both on one WSS endpoint, told apart by path.
    pub fn from_relay(relay: &str) -> Self {
        Self { id: format!("wss://{relay}/ws/id"), relay: format!("wss://{relay}/ws/relay") }
    }
}

/// What the relay's own `check_relay_uuid` allows.
pub fn uuid_ok(u: &str) -> bool {
    !u.is_empty() && u.len() <= 128 && u.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn register_pk(host: &Host) -> Vec<u8> {
    let mut m = RendezvousMessage::new();
    m.set_register_pk(rz::RegisterPk { id: host.cfg.screen_id_text.clone(), uuid: host.reg_uuid.to_vec(), pk: host.identity.verifying_key().as_bytes().to_vec(), ..Default::default() });
    wire::encode(&m)
}

/// Runs until the host stops: connect, register, serve requests, and again after a drop.
pub fn run(host: Arc<Host>, urls: Urls) {
    let setups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    while !host.stopping.load(Ordering::SeqCst) {
        match once(&host, &urls, &setups) {
            Ok(()) => {}
            Err(e) => eprintln!("mestra remote: id server: {e}"),
        }
        let until = Instant::now() + RECONNECT;
        while Instant::now() < until && !host.stopping.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn once(host: &Arc<Host>, urls: &Urls, setups: &Arc<std::sync::atomic::AtomicUsize>) -> Result<(), String> {
    let mut c = Conn::connect(&urls.id, ID_FRAME_MAX).map_err(|e| e.to_string())?;
    c.set_read_timeout(Some(Duration::from_millis(500)));
    c.send(register_pk(host)).map_err(|e| e.to_string())?;
    let mut confirmed = false;
    let mut last_sent = Instant::now();
    let mut keep_alive = DEFAULT_KEEP_ALIVE;
    let mut last_heard = Instant::now();
    while !host.stopping.load(Ordering::SeqCst) {
        match c.recv().map_err(|e| e.to_string())? {
            None => {
                if last_heard.elapsed() > keep_alive * 3 / 2 {
                    return Err("the id server went quiet".into());
                }
            }
            Some(bytes) => {
                last_heard = Instant::now();
                if bytes.is_empty() {
                    c.send(Vec::new()).map_err(|e| e.to_string())?; // heartbeat
                    continue;
                }
                let Some(m) = wire::decode_rendezvous(&bytes) else { continue };
                match m.union {
                    Some(rz::rendezvous_message::Union::RegisterPeerResponse(r)) if r.request_pk => {
                        c.send(register_pk(host)).map_err(|e| e.to_string())?;
                    }
                    Some(rz::rendezvous_message::Union::RegisterPkResponse(r)) => {
                        if r.result.enum_value() == Ok(rz::register_pk_response::Result::OK) {
                            confirmed = true;
                        } else {
                            eprintln!("mestra remote: the id server did not take this screen's key: {:?}", r.result);
                        }
                        if r.keep_alive > 0 {
                            keep_alive = Duration::from_secs(r.keep_alive as u64);
                        }
                    }
                    // The id server asks this host to open a relay for a viewer. A viewer that forces the relay (all of Mestra's do: they are
                    // browsers) arrives as a PunchHole: the host makes the session's uuid and says it; a RequestRelay carries the server's own.
                    Some(rz::rendezvous_message::Union::PunchHole(ph)) => {
                        let uuid = uuid::text(&v4());
                        let mut out = RendezvousMessage::new();
                        out.set_relay_response(rz::RelayResponse {
                            socket_addr: ph.socket_addr.clone(),
                            version: session::version().to_owned(),
                            uuid: uuid.clone(),
                            relay_server: host.cfg.relay.clone(),
                            union: Some(rz::relay_response::Union::Id(host.cfg.screen_id_text.clone())),
                            ..Default::default()
                        });
                        setup(host, urls, setups, &mut c, out, uuid)?;
                    }
                    Some(rz::rendezvous_message::Union::RequestRelay(rr)) => {
                        if !uuid_ok(&rr.uuid) {
                            eprintln!("mestra remote: ignored a relay request with a bad uuid");
                            continue;
                        }
                        let mut out = RendezvousMessage::new();
                        out.set_relay_response(rz::RelayResponse { socket_addr: rr.socket_addr.clone(), version: session::version().to_owned(), ..Default::default() });
                        setup(host, urls, setups, &mut c, out, rr.uuid.clone())?;
                    }
                    Some(other) => eprintln!("mestra remote: id server sent {} (not served)", kind(&other)),
                    None => {}
                }
            }
        }
        if !confirmed && last_sent.elapsed() >= REG_INTERVAL {
            c.send(register_pk(host)).map_err(|e| e.to_string())?;
            last_sent = Instant::now();
        }
    }
    c.close();
    Ok(())
}

/// Which message it was, for the log (never its contents).
fn kind(u: &rz::rendezvous_message::Union) -> &'static str {
    use rz::rendezvous_message::Union as U;
    match u {
        U::PunchHole(_) => "PunchHole",
        U::FetchLocalAddr(_) => "FetchLocalAddr",
        U::ConfigureUpdate(_) => "ConfigureUpdate",
        U::SoftwareUpdate(_) => "SoftwareUpdate",
        U::KeyExchange(_) => "KeyExchange",
        U::IceCandidate(_) => "IceCandidate",
        _ => "another message",
    }
}

fn v4() -> [u8; 16] {
    let mut u = crate::kx::random::<16>();
    u[6] = u[6] & 0x0f | 0x40;
    u[8] = u[8] & 0x3f | 0x80;
    u
}

/// Answers on the connection the server already has, so the viewer hears at once, and starts the session's own relay connection.
fn setup(host: &Arc<Host>, urls: &Urls, setups: &Arc<std::sync::atomic::AtomicUsize>, c: &mut Conn, answer: RendezvousMessage, uuid: String) -> Result<(), String> {
    if setups.load(Ordering::SeqCst) >= MAX_SETUPS {
        eprintln!("mestra remote: ignored a relay request: {MAX_SETUPS} are already open");
        return Ok(());
    }
    c.send(wire::encode(&answer)).map_err(|e| e.to_string())?;
    let (h, relay) = (host.clone(), urls.relay.clone());
    let slot = Slot::take(setups.clone());
    std::thread::spawn(move || {
        let _slot = slot; // given back however the session ends, a panic included
        session::serve(&h, &relay, &uuid);
    });
    Ok(())
}

/// One of the [`MAX_SETUPS`], given back when dropped.
struct Slot(Arc<std::sync::atomic::AtomicUsize>);

impl Slot {
    fn take(n: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        n.fetch_add(1, Ordering::SeqCst);
        Self(n)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_is_given_back_when_its_session_ends_or_panics() {
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let a = Slot::take(n.clone());
        let b = Slot::take(n.clone());
        assert_eq!(n.load(Ordering::SeqCst), 2);
        drop(a);
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let t = std::thread::spawn(move || {
            let _slot = b;
            panic!("a session thread panics");
        });
        assert!(t.join().is_err());
        assert_eq!(n.load(Ordering::SeqCst), 0, "a panic leaks no slot");
    }
}
