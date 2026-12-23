// SPDX-License-Identifier: AGPL-3.0-only
//! WebSocket to the relay. One binary frame is one protobuf message. Production dials `wss://` only; a `lab` build may also dial `ws://`
//! (loopback), so the host can be tried against a relay on the same machine.

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// rustls has no crypto provider of its own choosing here: ring, once, before the first `wss://` dial (without it the dial panics).
fn provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // The deprecation is about post-quantum key exchange, which the relay's TLS does not need.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[derive(Debug)]
pub enum NetError {
    /// The address is not one this host may dial.
    Refused(&'static str),
    Io(io::Error),
    Ws(tungstenite::Error),
    Closed,
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(w) => write!(f, "refused: {w}"),
            Self::Io(e) => write!(f, "{e}"),
            Self::Ws(e) => write!(f, "{e}"),
            Self::Closed => f.write_str("closed"),
        }
    }
}
impl std::error::Error for NetError {}
impl From<io::Error> for NetError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<tungstenite::Error> for NetError {
    fn from(e: tungstenite::Error) -> Self {
        match e {
            tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => Self::Closed,
            e => Self::Ws(e),
        }
    }
}

/// Whether `url` may be dialled: `wss://` always; `ws://` only in a lab build and only to this machine.
pub fn allowed(url: &str) -> Result<(), NetError> {
    if url.starts_with("wss://") {
        return Ok(());
    }
    #[cfg(feature = "lab")]
    if let Some(rest) = url.strip_prefix("ws://") {
        let host = rest.split(['/', ':']).next().unwrap_or("");
        if host == "127.0.0.1" || host == "localhost" || host == "[::1]" {
            return Ok(());
        }
    }
    Err(NetError::Refused("the relay must be a wss:// address"))
}

pub struct Conn {
    ws: WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
    /// When the read or write going on now began.
    busy: Busy,
}

pub type Busy = Arc<Mutex<Option<Instant>>>;

impl Conn {
    /// `max_frame` is the largest message the other side may send: what this program expects to read, never what it sends.
    pub fn connect(url: &str, max_frame: usize) -> Result<Self, NetError> {
        allowed(url)?;
        provider();
        let req = url.into_client_request()?;
        let uri = req.uri().clone();
        let host = uri.host().ok_or(NetError::Refused("no host"))?.to_owned();
        let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("wss") { 443 } else { 80 });
        let addr = (host.as_str(), port)
            .to_socket_addrs()?
            .next()
            .ok_or(NetError::Refused("the name does not resolve"))?;
        let tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(CONNECT_TIMEOUT))?;
        tcp.set_write_timeout(Some(Duration::from_secs(12)))?;
        let cfg = WebSocketConfig::default().max_message_size(Some(max_frame)).max_frame_size(Some(max_frame));
        let (ws, _) = tungstenite::client_tls_with_config(req, tcp, Some(cfg), None).map_err(|e| match e {
            tungstenite::HandshakeError::Failure(e) => NetError::from(e),
            tungstenite::HandshakeError::Interrupted(_) => NetError::Closed,
        })?;
        Ok(Self { ws, busy: Busy::default() })
    }

    /// The socket, and since when a read or write has been going on: for a watcher that shuts the socket down, which ends either at once.
    pub fn watched(&self) -> io::Result<(TcpStream, Busy)> {
        let s = match self.ws.get_ref() {
            tungstenite::stream::MaybeTlsStream::Plain(s) => s,
            tungstenite::stream::MaybeTlsStream::Rustls(s) => &s.sock,
            _ => return Err(io::ErrorKind::Unsupported.into()),
        };
        Ok((s.try_clone()?, self.busy.clone()))
    }

    fn timed<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        *self.busy.lock().unwrap() = Some(Instant::now());
        let r = f(self);
        *self.busy.lock().unwrap() = None;
        r
    }

    /// How long a read waits before it says there is nothing yet.
    pub fn set_read_timeout(&mut self, t: Option<Duration>) {
        let s = match self.ws.get_mut() {
            tungstenite::stream::MaybeTlsStream::Plain(s) => Some(s),
            tungstenite::stream::MaybeTlsStream::Rustls(s) => Some(&mut s.sock),
            _ => None,
        };
        if let Some(s) = s {
            let _ = s.set_read_timeout(t);
        }
    }

    pub fn send(&mut self, bytes: Vec<u8>) -> Result<(), NetError> {
        self.timed(|c| c.ws.send(Message::Binary(bytes.into())))?;
        Ok(())
    }

    /// The next binary frame; `Ok(None)` when the read timed out first, **or when something else came** (a ping, a text frame): one call
    /// reads at most one frame, so a caller's own deadline is looked at between frames however they come. Pings are answered by the library.
    pub fn recv(&mut self) -> Result<Option<Vec<u8>>, NetError> {
        match self.timed(|c| c.ws.read()) {
            Ok(Message::Binary(b)) => Ok(Some(b.to_vec())),
            Ok(Message::Close(_)) => Err(NetError::Closed),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn close(&mut self) {
        self.timed(|c| {
            let _ = c.ws.close(None);
            let _ = c.ws.flush();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The release dial: a peer that is not a TLS server gives an error, not the panic rustls gave with no provider.
    #[test]
    fn a_wss_dial_fails_with_an_error_not_a_panic() {
        // `allowed` takes wss:// in every build; the lab-only ws:// is not what this is about.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            if let Ok((mut s, _)) = l.accept() {
                use std::io::Write;
                let _ = s.write_all(b"this is not TLS\n");
            }
        });
        let r = Conn::connect(&format!("wss://127.0.0.1:{port}/ws/id"), 65536);
        assert!(r.is_err());
        t.join().unwrap();
    }

    /// A peer that sends only text frames (or pings) gets the caller back between frames: one call, one frame.
    #[cfg(feature = "lab")]
    #[test]
    fn a_stream_of_frames_that_are_not_messages_does_not_hold_the_reader() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut ws = tungstenite::accept(s).unwrap();
            for _ in 0..50 {
                ws.send(Message::Text("keepalive".into())).unwrap();
            }
            ws.send(Message::Binary(vec![1, 2, 3].into())).unwrap();
            let _ = ws.read(); // until the client closes
        });
        let mut c = Conn::connect(&format!("ws://127.0.0.1:{port}/"), 65536).unwrap();
        let mut calls = 0;
        let got = loop {
            calls += 1;
            if let Some(b) = c.recv().unwrap() {
                break b;
            }
        };
        assert_eq!(got, vec![1, 2, 3]);
        assert_eq!(calls, 51, "each of the 50 text frames came back to the caller as nothing");
        c.close();
        t.join().unwrap();
    }

    #[test]
    fn only_wss_is_dialled_without_the_lab_feature() {
        assert!(allowed("wss://relay.example.com:443/ws/id").is_ok());
        #[cfg(not(feature = "lab"))]
        assert!(allowed("ws://127.0.0.1:1/ws/id").is_err());
        assert!(allowed("http://x/").is_err());
    }
}
