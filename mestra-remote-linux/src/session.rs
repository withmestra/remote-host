// SPDX-License-Identifier: AGPL-3.0-only
//! One viewer, from the relay socket to the end: key exchange, ticket login, then video out and input in. The shape follows the
//! Windows host's `connection.rs`, cut down to the one thing the viewer speaks: a desktop session. A file, camera, port-forward or
//! terminal login is refused, as is anything but a valid ticket.

use crate::encode::{self, Frame, Quality, Settings, Vp9Encoder};
use crate::host::Host;
use crate::input::Keys;
use crate::kx::{self, Cipher, KX_VERSION_LATEST};
use crate::net::{Busy, Conn};
use crate::wire::message::{self, message as msg_union, misc, option_message::BoolOption, permission_info, video_frame, Message};
use crate::wire::{self, rendezvous};
use mestra_host::login::{refusal_text, why};
use mestra_ticket::SessionKind;
use protobuf::EnumOrUnknown;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What each step of setting a session up (the key exchange, then the login) may take. A real viewer does each in a moment; the setups a
/// screen can have open at once are few, so a peer that only holds one costs the less the shorter this is.
const SETUP_WITHIN: Duration = Duration::from_secs(5);
/// What the host waits for a viewer to say anything at all, as RustDesk's does.
const SILENT_FOR: Duration = Duration::from_secs(30);
/// How long one read waits while there is video to send: the loop's tick.
const TICK: Duration = Duration::from_millis(2);
pub const MAX_FPS: u32 = 30;
/// How long the host lets pass without sending the viewer anything.
const PROBE_EVERY: Duration = Duration::from_secs(1);
/// What one read or write of the link may take, however slowly it goes on.
const IO_WITHIN: Duration = Duration::from_secs(12);
/// Time for the reason a session ended to reach a viewer that is keeping up.
const GRACE: Duration = Duration::from_millis(250);

/// Ends a link that has stopped or crawls, which the session's own loop cannot do while it is in a read or write: [`GRACE`] after `ended`
/// says so, or [`IO_WITHIN`] into one read or write. Returns once the other end of `done` is dropped.
fn cut(sock: &std::net::TcpStream, busy: &Busy, done: &Receiver<()>, ended: impl Fn() -> bool) {
    let mut since = None;
    while done.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
        if since.is_none() && ended() {
            since = Some(Instant::now());
        }
        let stuck = busy.lock().unwrap().is_some_and(|t| t.elapsed() >= IO_WITHIN);
        if stuck || since.is_some_and(|t| t.elapsed() >= GRACE) {
            let _ = sock.shutdown(std::net::Shutdown::Both);
            return;
        }
    }
}

pub fn version() -> &'static str {
    "1.5.5"
}

fn send_plain(c: &mut Conn, m: &impl protobuf::Message) -> Result<(), ()> {
    c.send(wire::encode(m)).map_err(|_| ())
}

struct Link {
    conn: Conn,
    cipher: Option<Cipher>,
    /// When anything last came from the viewer, a keepalive included.
    heard: Instant,
}

/// The largest message a viewer may send: input and options are small, and the host sends the video.
const VIEWER_FRAME_MAX: usize = 256 * 1024;

impl Link {
    fn send(&mut self, m: &Message) -> Result<(), ()> {
        let bytes = wire::encode(m);
        let out = match &mut self.cipher {
            Some(c) => c.seal(&bytes),
            None => bytes,
        };
        self.conn.send(out).map_err(|_| ())
    }

    /// The next message; `Ok(None)` when nothing came in a tick, or only a keepalive or a control frame did: one call reads at most one frame,
    /// so the caller's own deadlines are looked at between frames however they come. `Err` when the link is over or sent something that is
    /// not a message.
    fn recv(&mut self) -> Result<Option<Message>, ()> {
        let Some(raw) = self.conn.recv().map_err(|_| ())? else { return Ok(None) };
        self.heard = Instant::now();
        // A frame of a byte or none is the keepalive.
        if raw.len() <= 1 {
            return Ok(None);
        }
        let plain = match &mut self.cipher {
            Some(c) => c.open(&raw).ok_or(())?,
            None => raw,
        };
        wire::decode_message(&plain).map(Some).ok_or(())
    }

    fn refuse(&mut self, why: &str) {
        let mut m = Message::new();
        m.set_login_response(message::LoginResponse { union: Some(message::login_response::Union::Error(why.to_owned())), ..Default::default() });
        let _ = self.send(&m);
        std::thread::sleep(Duration::from_secs(1)); // a refusal is not quick: a guess costs a second
    }

    fn close_reason(&mut self, why: &str) {
        let mut m = Message::new();
        m.set_misc(message::Misc { union: Some(misc::Union::CloseReason(why.to_owned())), ..Default::default() });
        let _ = self.send(&m);
    }
}

/// Connects to the relay for the viewer `uuid` is for, and serves it. Returns when the session is over, for whatever reason.
pub fn serve(host: &Arc<Host>, relay_url: &str, uuid: &str) {
    let conn = match Conn::connect(relay_url, VIEWER_FRAME_MAX) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mestra remote: relay connection for a session: {e}");
            return;
        }
    };
    let mut link = Link { conn, cipher: None, heard: Instant::now() };
    let mut req = rendezvous::RendezvousMessage::new();
    req.set_request_relay(rendezvous::RequestRelay { uuid: uuid.to_owned(), licence_key: host.cfg.relay_key.clone(), ..Default::default() });
    if send_plain(&mut link.conn, &req).is_err() {
        return;
    }
    let (sock, busy) = match link.conn.watched() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("mestra remote: relay connection for a session: {e}");
            return;
        }
    };
    let id = AtomicI32::new(0);
    std::thread::scope(|s| {
        let (going, done) = std::sync::mpsc::channel();
        let id = &id;
        s.spawn(move || {
            cut(&sock, &busy, &done, || {
                let conn = id.load(Ordering::SeqCst);
                conn != 0 && (host.closed(conn).is_some() || host.stopping.load(Ordering::SeqCst))
            });
        });
        let _going = going; // dropped on every way out, a panic too, or the scope would wait for ever
        if let Err(why) = serve_inner(host, &mut link, id) {
            eprintln!("mestra remote: session ended: {why}");
        }
        link.conn.close();
    });
}

/// The key exchange: our signed identity out, the viewer's sealed session key in. After it the link is encrypted both ways.
fn exchange(screen_id: &str, identity: &ed25519_dalek::SigningKey, link: &mut Link, within: Duration) -> Result<(), String> {
    let (box_pk, box_sk) = kx::box_keypair();
    let id_pk = rendezvous::IdPk { id: screen_id.to_owned(), pk: box_pk.to_vec(), kx_version: KX_VERSION_LATEST, ..Default::default() };
    let signed = kx::sign(identity, &wire::encode(&id_pk));
    let mut m = Message::new();
    m.set_signed_id(message::SignedId { id: signed, ..Default::default() });
    link.send(&m).map_err(|()| "the viewer left before the key exchange".to_owned())?;
    // A tick, not the whole wait: the deadline is looked at between frames, and a peer that sends nothing real cannot hold this for ever.
    link.conn.set_read_timeout(Some(Duration::from_millis(500)));
    let deadline = Instant::now() + within;
    let first = loop {
        if let Some(m) = link.recv().map_err(|()| "no public key".to_owned())? {
            break m;
        }
        if Instant::now() > deadline {
            return Err("no public key in time".into());
        }
    };
    let Some(msg_union::Union::PublicKey(pk)) = first.union else { return Err("the viewer sent something other than its key".into()) };
    if pk.asymmetric_value.len() != 32 {
        return Err("the viewer declined the key exchange".into());
    }
    let key = kx::unseal_session_key(&pk.symmetric_value, &pk.asymmetric_value, &box_sk).ok_or("the session key does not open")?;
    let cipher = Cipher::responder(&key, KX_VERSION_LATEST, pk.kx_version, &pk.asymmetric_value, &box_pk).ok_or("the viewer picked a key exchange this host does not speak")?;
    link.cipher = Some(cipher);
    Ok(())
}

fn serve_inner(host: &Arc<Host>, link: &mut Link, id: &AtomicI32) -> Result<(), String> {
    exchange(&host.cfg.screen_id_text, &host.identity, link, SETUP_WITHIN)?;
    // Hash: only for the stock client's password. A ticket ignores it.
    let mut h = Message::new();
    h.set_hash(message::Hash { salt: hex8(), challenge: hex8(), ..Default::default() });
    link.send(&h).map_err(|()| "gone before the hash")?;
    let deadline = Instant::now() + SETUP_WITHIN;
    let lr = loop {
        if Instant::now() > deadline {
            return Err("no login in time".into());
        }
        match link.recv().map_err(|()| "gone before login")? {
            Some(m) => match m.union {
                Some(msg_union::Union::LoginRequest(lr)) => break lr,
                Some(msg_union::Union::TestDelay(t)) => {
                    let mut e = Message::new();
                    e.set_test_delay(t);
                    let _ = link.send(&e);
                }
                _ => {}
            },
            None => {}
        }
    };
    // The codec: VP9 only. Said before the ticket is looked at, so a viewer that cannot show the picture does not spend a single-use ticket.
    if lr.option.supported_decoding.as_ref().is_none_or(|s| s.ability_vp9 == 0) {
        link.refuse("This viewer cannot decode VP9");
        return Err("the viewer did not offer VP9".into());
    }
    // Only the remote desktop is served.
    if lr.union.is_some() {
        link.refuse(&refusal_text(why::INVALID));
        return Err("login refused: a kind of session this host does not serve".into());
    }
    let adm = match host.login(&lr.username, &lr.password, SessionKind::Desktop, link.cipher.is_some()) {
        Ok(a) => a,
        Err(d) => {
            link.refuse(&d.client_message());
            return Err(format!("login refused: {}", d.log));
        }
    };
    let session = adm.admitted.ticket.session_id;
    let conn_id = host.new_conn_id();
    // Registered first, so an END or HOLD that arrives while the notice comes up is not missed.
    host.register(session, conn_id);
    id.store(conn_id, Ordering::SeqCst);
    // Pictures are taken from here (the notice needs them to be seen), and not before.
    let want = host.screen.hub.want();
    let from_seq = host.screen.hub.seq();
    let guard = Registered { host: host.clone(), session, conn: conn_id, notice: adm.notice.is_some(), _want: want };
    let shown = match adm.notice {
        Some(n) => host.show_notice(session, n),
        None => true,
    };
    if !shown || host.is_held() || host.closed(conn_id).is_some() {
        // Held and ended are told as they are, as the Windows host does.
        let reason = if !shown {
            why::NONOTICE
        } else if host.is_held() {
            why::HOLD
        } else {
            why::ENDED
        };
        link.refuse(&refusal_text(reason));
        return Err(format!("login refused: notice shown: {shown}, or ended while starting"));
    }
    let keyboard = adm.admitted.policy.keyboard;
    // One connection at a time may send input: they share one virtual keyboard, and a key one holds is not another's to release. (Mestra
    // lets one session be live on a screen; `login` has refused a second before its ticket was spent, so this is two that came at once.)
    if keyboard && !host.claim_control(conn_id) {
        link.refuse(&refusal_text(why::BUSY));
        return Err("login refused: another session has the keyboard".into());
    }
    if keyboard {
        host.controls(&session);
    }
    run(host, link, &lr, conn_id, &session, keyboard, adm.max_session_secs, from_seq)?;
    drop(guard);
    Ok(())
}

fn hex8() -> String {
    kx::random::<8>().iter().map(|b| format!("{b:02x}")).collect()
}

/// Takes the session out of the registry and its notice down on every way out.
struct Registered {
    host: Arc<Host>,
    session: [u8; 16],
    conn: i32,
    notice: bool,
    _want: crate::frame::Want,
}

impl Drop for Registered {
    fn drop(&mut self) {
        self.host.release_control(self.conn);
        self.host.unregister(&self.session, self.conn);
        if self.notice {
            self.host.hide_notice(self.session);
        }
    }
}

fn quality_of(o: &message::OptionMessage) -> Quality {
    match o.image_quality.enum_value() {
        Ok(message::ImageQuality::Low) => Quality::Low,
        Ok(message::ImageQuality::Best) => Quality::Best,
        Ok(message::ImageQuality::Balanced) => Quality::Balanced,
        _ if o.custom_image_quality > 0 => Quality::Custom((o.custom_image_quality as u32) >> 8),
        _ => Quality::Balanced,
    }
}

fn peer_info(host: &Host, w: u32, h: u32) -> message::PeerInfo {
    let mut additions = serde_like(&[("mestra_commit", host.commit.as_str())]);
    if additions.is_empty() {
        additions = "{}".into();
    }
    message::PeerInfo {
        username: "mestra".into(),
        hostname: host.hostname(),
        platform: "Linux".into(),
        version: version().into(),
        current_display: 0,
        displays: vec![message::DisplayInfo { x: 0, y: 0, width: w as i32, height: h as i32, name: "Screen".into(), online: true, cursor_embedded: true, scale: 1.0, ..Default::default() }],
        platform_additions: additions,
        ..Default::default()
    }
}

/// `{"k":"v"}` for plain ASCII values, with no JSON library: what `platform_additions` needs.
fn serde_like(pairs: &[(&str, &str)]) -> String {
    let esc = |s: &str| s.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').filter(|c| *c != '"' && *c != '\\').collect::<String>();
    let body: Vec<String> = pairs.iter().map(|(k, v)| format!("\"{}\":\"{}\"", esc(k), esc(v))).collect();
    format!("{{{}}}", body.join(","))
}

#[allow(clippy::too_many_arguments)]
fn run(host: &Arc<Host>, link: &mut Link, lr: &message::LoginRequest, conn: i32, session: &[u8; 16], keyboard: bool, max_secs: u32, from_seq: u64) -> Result<(), String> {
    let opt = lr.option.as_ref().cloned().unwrap_or_default();
    let fps = (opt.custom_fps.max(1) as u32).min(MAX_FPS);
    let quality = quality_of(&opt);
    let mut view_only = opt.disable_keyboard.enum_value() == Ok(BoolOption::Yes);
    let (mut w, mut h) = host.screen.size;

    let mut ok = Message::new();
    ok.set_login_response(message::LoginResponse { union: Some(message::login_response::Union::PeerInfo(peer_info(host, w, h))), ..Default::default() });
    link.send(&ok).map_err(|()| "gone at login")?;
    // What the viewer may do: the keyboard, and nothing of the channels this host does not have.
    for (p, on) in [(permission_info::Permission::Keyboard, keyboard), (permission_info::Permission::Clipboard, false), (permission_info::Permission::File, false)] {
        let mut m = Message::new();
        m.set_misc(message::Misc { union: Some(misc::Union::PermissionInfo(message::PermissionInfo { permission: EnumOrUnknown::new(p), enabled: on, ..Default::default() })), ..Default::default() });
        link.send(&m).map_err(|()| "gone at login")?;
    }

    let started = Instant::now();
    link.conn.set_read_timeout(Some(TICK));
    let mut keys = Keys::default();
    let mut encoder: Option<Box<dyn Vp9Encoder>> = None;
    // The first picture is one taken after the session began: the screen may have changed while nobody watched.
    let mut last_seq = from_seq;
    let mut want_key = true;
    let interval = Duration::from_micros(1_000_000 / u64::from(fps));
    // When the next picture is due: a cadence, so a loop that wakes a little late does not slow the rate.
    let mut due = Instant::now();
    let mut limited = false;
    // The viewer calls the link stalled after two seconds of nothing, and expects a probe about every second (the Windows host's does). A still screen
    // sends a picture only every two seconds, so the host says something itself.
    let mut last_sent_any = Instant::now();
    let result = loop {
        if let Some(why) = host.closed(conn) {
            link.close_reason(&why);
            break Ok(());
        }
        if host.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            link.close_reason("Closed by Mestra: off");
            break Ok(());
        }
        if !limited && started.elapsed() >= Duration::from_secs(max_secs.into()) {
            limited = true;
            host.end_at_limit(conn);
            continue;
        }
        match link.recv() {
            Err(()) => break Err("the viewer is gone".to_owned()),
            Ok(None) => {
                if link.heard.elapsed() > SILENT_FOR {
                    link.close_reason("timeout");
                    break Err("the viewer went silent".to_owned());
                }
            }
            Ok(Some(m)) => {
                match m.union {
                    Some(msg_union::Union::TestDelay(t)) => {
                        if t.from_client {
                            let mut e = Message::new();
                            e.set_test_delay(t);
                            let _ = link.send(&e);
                        } else if t.time != 0 {
                            host.echoed(conn, t.time);
                        }
                    }
                    Some(msg_union::Union::MouseEvent(e)) => {
                        host.touch(session);
                        if keyboard && !view_only {
                            for ev in keys.mouse(&e) {
                                host.screen.input.play(ev, w, h);
                            }
                        }
                    }
                    Some(msg_union::Union::KeyEvent(e)) => {
                        host.touch(session);
                        if keyboard && !view_only {
                            for ev in keys.event(&e) {
                                host.screen.input.play(ev, w, h);
                            }
                        }
                    }
                    Some(msg_union::Union::Misc(mi)) => match mi.union {
                        Some(misc::Union::RefreshVideo(true)) => want_key = true,
                        // Our viewer sends this when its person ends the session or closes the tab; a link that drops sends nothing.
                        Some(misc::Union::CloseReason(_)) => {
                            host.viewer_closed(conn);
                            break Ok(());
                        }
                        Some(misc::Union::Option(o)) => {
                            if o.disable_keyboard.enum_value() != Ok(BoolOption::NotSet) {
                                let now = o.disable_keyboard.enum_value() == Ok(BoolOption::Yes);
                                if now && !view_only {
                                    for ev in keys.release_all() {
                                        host.screen.input.play(ev, w, h);
                                    }
                                }
                                view_only = now;
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        if last_sent_any.elapsed() >= PROBE_EVERY {
            let mut p = Message::new();
            p.set_test_delay(message::TestDelay { time: 0, ..Default::default() }); // 0 is the probe: the viewer echoes it, and the host reads that as latency, not as a picture's echo
            if link.send(&p).is_err() {
                break Err("the viewer is gone".to_owned());
            }
            last_sent_any = Instant::now();
        }
        // Video: the next picture, when the viewer has room and the rate allows.
        if Instant::now() >= due && host.has_room(conn) {
            let Some(f) = host.screen.hub.wait_newer(last_seq, Duration::ZERO) else {
                if host.screen.hub.is_closed() {
                    link.close_reason("Closed by Mestra: lost");
                    break Err("the screen capture ended".to_owned());
                }
                continue;
            };
            last_seq = f.seq;
            if encoder.is_none() || (f.width, f.height) != (w, h) {
                if (f.width, f.height) != (w, h) {
                    (w, h) = (f.width, f.height);
                    let mut pi = Message::new();
                    pi.set_peer_info(peer_info(host, w, h));
                    let _ = link.send(&pi);
                }
                let s = Settings { width: w, height: h, fps, kbps: encode::kbps_for(w, h, fps, quality) };
                match (host.encoder)(s) {
                    Ok(e) => encoder = Some(e),
                    Err(e) => {
                        link.close_reason("Closed by Mestra: lost");
                        break Err(format!("no encoder: {e}"));
                    }
                }
                want_key = true;
            }
            let frame = Frame { data: &f.data, stride: f.stride, pts_us: started.elapsed().as_micros() as i64 };
            let packets = match encoder.as_mut().expect("made above").encode(&frame, std::mem::take(&mut want_key)) {
                Ok(p) => p,
                Err(e) => {
                    link.close_reason("Closed by Mestra: lost");
                    break Err(format!("encode: {e}"));
                }
            };
            due += interval;
            if due + interval < Instant::now() {
                due = Instant::now(); // far behind (a slow encode): no catching up in a burst
            }
            if packets.is_empty() {
                continue;
            }
            let frames = message::EncodedVideoFrames {
                frames: packets.into_iter().map(|p| message::EncodedVideoFrame { data: p.data, key: p.key, pts: p.pts_us / 1000, ..Default::default() }).collect(),
                ..Default::default()
            };
            let mut vf = Message::new();
            vf.set_video_frame(message::VideoFrame { union: Some(video_frame::Union::Vp9s(frames)), display: 0, ..Default::default() });
            // The viewer echoes the number right behind each picture: that is how the host knows what is still on its way.
            let mark = host.paced_send(conn);
            let mut td = Message::new();
            td.set_test_delay(message::TestDelay { time: mark, ..Default::default() });
            if link.send(&vf).and_then(|()| link.send(&td)).is_err() {
                break Err("the viewer is gone".to_owned());
            }
            last_sent_any = Instant::now();
        }
    };
    // Whatever the viewer still held down goes up, and the virtual devices go, so nothing stays pressed on the screen. A session that only
    // watches has none, and the devices are the controlling one's.
    for ev in keys.release_all() {
        host.screen.input.play(ev, w, h);
    }
    if keyboard {
        host.screen.input.reset();
    }
    result
}

#[cfg(all(test, feature = "lab"))]
mod tests {
    use super::*;
    use tungstenite::Message as Ws;

    /// A relay peer that reads our signed identity and then sends `frames`, repeatedly until the client closes.
    fn peer(frames: Vec<Vec<u8>>, pause: Duration) -> (u16, std::thread::JoinHandle<()>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut ws = tungstenite::accept(s).unwrap();
            let _ = ws.read(); // the signed identity
            let _ = ws.get_mut().set_nonblocking(false);
            'outer: for _ in 0..1000 {
                for f in &frames {
                    if ws.send(Ws::Binary(f.clone().into())).is_err() {
                        break 'outer;
                    }
                    std::thread::sleep(pause);
                }
            }
        });
        (port, t)
    }

    fn link(port: u16) -> Link {
        Link { conn: Conn::connect(&format!("ws://127.0.0.1:{port}/"), VIEWER_FRAME_MAX).unwrap(), cipher: None, heard: Instant::now() }
    }

    /// Runs `f` and fails (rather than hangs) when it does not finish: what a missing deadline looks like.
    fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(secs)).expect("it did not finish: no deadline held")
    }

    #[test]
    fn a_peer_that_sends_only_keepalives_cannot_hold_the_key_exchange() {
        let (port, t) = peer(vec![vec![0]], Duration::from_millis(20));
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let r = within(20, move || {
            let mut l = link(port);
            exchange("screen", &key, &mut l, Duration::from_millis(600))
        });
        assert_eq!(r.unwrap_err(), "no public key in time");
        t.join().unwrap();
    }

    /// A viewer that reads nothing holds a write; the session's end must not wait for it.
    #[test]
    fn an_ended_session_gives_up_a_write_that_is_stuck() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let t = std::thread::spawn(move || {
            let ws = tungstenite::accept(l.accept().unwrap().0).unwrap();
            let _ = wait.recv(); // open, and never read
            drop(ws);
        });
        within(IO_WITHIN.as_secs() - 2, move || {
            let mut l = link(port);
            let (sock, busy) = l.conn.watched().unwrap();
            let (going, done) = std::sync::mpsc::channel();
            let stuck = busy.clone();
            let w = std::thread::spawn(move || cut(&sock, &busy, &done, || stuck.lock().unwrap().is_some_and(|t| t.elapsed() > Duration::from_millis(200))));
            while l.conn.send(vec![7; 1 << 20]).is_ok() {}
            drop(going);
            w.join().unwrap();
        });
        drop(go);
        t.join().unwrap();
    }

    #[test]
    fn a_keepalive_is_nothing_and_the_message_after_it_is_read() {
        let hello = wire::encode(&{
            let mut m = Message::new();
            m.set_test_delay(message::TestDelay { time: 9, ..Default::default() });
            m
        });
        let (port, t) = peer(vec![vec![0], hello], Duration::from_millis(5));
        let mut l = link(port);
        l.conn.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = l.conn.send(vec![1]); // the peer is waiting for one frame
        let mut nothing = 0;
        let got = loop {
            match l.recv().unwrap() {
                None => nothing += 1,
                Some(m) => break m,
            }
        };
        assert_eq!(nothing, 1, "the one-byte frame came back as nothing, once");
        assert!(matches!(got.union, Some(msg_union::Union::TestDelay(t)) if t.time == 9));
        l.conn.close();
        t.join().unwrap();
    }
}
