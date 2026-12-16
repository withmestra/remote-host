//! END on a viewer that has stopped reading, from the Player's line to the end: the connection is gone, its notice is down, STATUS lists it no
//! more, and the PC is not locked, though the viewer asked for that. The host's own connection code, over a WebSocket to a viewer made here.
use super::{answer_control_line, GATE, NOTICE};
use base::message_proto::{option_message::BoolOption, *};
use crate::server;
use hbb_common::{
    bytes::BytesMut,
    futures::{SinkExt, StreamExt},
    protobuf::Message as _,
    sodiumoxide::{base64, crypto::{secretbox, sign}},
    tcp::Encrypt,
    tokio::{self, io::{AsyncRead, AsyncWrite, ReadBuf}, net::{TcpListener, TcpStream}, sync::Notify, time::timeout},
    tokio_tungstenite::{accept_async, tungstenite::Message as Ws},
    websocket::WsFramedStream,
    Stream,
};
use mestra_host::{config, login::Gate, notice::{Notice, NoticeSink, Who}, uuid};
use mestra_ticket::FileNonceStore;
use std::{
    pin::Pin,
    sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};

/// How often the PC would have been locked (`input_service::lock_screen`).
pub static LOCKS: AtomicUsize = AtomicUsize::new(0);
/// The notices that are up.
static UP: Mutex<Vec<[u8; 16]>> = Mutex::new(Vec::new());

struct Notices;

impl NoticeSink for Notices {
    fn session_started(&self, id: [u8; 16], _: Notice) -> bool {
        UP.lock().unwrap().push(id);
        true
    }
    fn describe(&self, _: [u8; 16], _: Who, _: u32) {}
    fn session_ended(&self, id: [u8; 16]) {
        UP.lock().unwrap().retain(|x| *x != id);
    }
}

/// A socket that counts what has been read from it, and says so when that passes `mark`.
struct Counted {
    tcp: TcpStream,
    read: Arc<AtomicUsize>,
    mark: Arc<AtomicUsize>,
    passed: Arc<Notify>,
}

impl AsyncRead for Counted {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.tcp).poll_read(cx, buf);
        let n = buf.filled().len() - before;
        if self.read.fetch_add(n, Ordering::SeqCst) + n >= self.mark.load(Ordering::SeqCst) {
            self.passed.notify_one();
        }
        r
    }
}

impl AsyncWrite for Counted {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write(cx, b)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

const SCREEN: &str = "0b0c0d0e-1111-4222-8333-444455556666";
const SESSION: &str = "1b0c0d0e-1111-4222-8333-444455556666";

fn b64(b: &[u8]) -> String {
    base64::encode(b, base64::Variant::UrlSafeNoPadding)
}

fn signed(sk: &sign::SecretKey, domain: &[u8], body: &[u8]) -> [u8; 64] {
    sign::sign_detached(&[domain, body].concat(), sk).to_bytes()
}

/// A ticket to control the screen, good for five minutes.
fn ticket(sk: &sign::SecretKey) -> String {
    let now = mestra_ticket::clock::system_unix();
    let mut p = vec![1u8];
    p.extend(uuid::parse(SESSION).unwrap());
    p.extend(uuid::parse(SCREEN).unwrap());
    p.extend([3u8; 16]);
    p.push(3); // view and control
    p.extend((now - 10).to_be_bytes());
    p.extend((now + 290).to_be_bytes());
    p.extend([9u8; 16]);
    let sig = signed(sk, mestra_ticket::ticket::DOMAIN, &p);
    p.extend(sig);
    b64(&p)
}

/// Puts a gate in place that takes tickets signed with the key returned.
fn open_gate() -> sign::SecretKey {
    let (pk, sk) = sign::gen_keypair();
    let key = config::key_from_b64(&b64(&pk.0)).unwrap();
    let body = format!("mestra-remote-config 1\nserial=1\nscreen_id={SCREEN}\nrelay=relay.example.com:443\nrelay_key=KEY\nnotice=always\nmax_session_secs=3600\n");
    let sig = signed(&sk, config::DOMAIN, body.as_bytes());
    let cfg = config::load(&key, &format!("{body}sig={}\n", b64(&sig)), 0).unwrap();
    let nonces = std::env::temp_dir().join(format!("mestra-ending-test-{}", std::process::id()));
    let _ = std::fs::remove_file(&nonces);
    let store = FileNonceStore::open(&nonces, 16, 3600, mestra_ticket::clock::system_unix()).unwrap();
    *GATE.lock().unwrap() = Some(Gate::new(cfg, key, store));
    sk
}

#[tokio::test(flavor = "multi_thread")]
async fn end_reaches_a_session_whose_viewer_has_stopped_reading() {
    let sk = open_gate();
    let _ = NOTICE.set(Box::new(Notices));

    // The host dials out, as it does to the relay; what answers is the viewer.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let (read, mark, passed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(usize::MAX)), Arc::new(Notify::new()));
    let counted = (read.clone(), mark.clone(), passed.clone());
    let (dialled, viewer) = tokio::join!(WsFramedStream::new(format!("ws://{at}"), None, 5000), async {
        let (tcp, _) = listener.accept().await.unwrap();
        accept_async(Counted { tcp, read: counted.0, mark: counted.1, passed: counted.2 }).await.unwrap()
    });
    let (mut host, mut viewer) = (Stream::WebSocket(dialled.unwrap()), viewer);
    let key = secretbox::gen_key();
    host.set_key(key.clone());
    let mut crypt = Encrypt::new(key);

    let srv = server::new_for_test();
    let id = 424_242;
    let place = server::admit_unauthorized(id, at.ip()).unwrap();
    let meta = server::ConnectionMeta { control_permissions: None, controlled_context: None, is_kcp: false };
    let session = tokio::spawn({
        let srv = Arc::downgrade(&srv);
        async move { server::Connection::start(at, host, id, srv, meta, place).await }
    });

    // The Player is there, and the viewer comes in with its ticket.
    assert_eq!(answer_control_line("STATUS"), "ok\n");
    let mut login = Message::new();
    login.set_login_request(LoginRequest {
        username: SCREEN.into(),
        password: ticket(&sk).into_bytes().into(),
        my_id: "viewer".into(),
        option: Some(OptionMessage { lock_after_session_end: BoolOption::Yes.into(), ..Default::default() }).into(),
        ..Default::default()
    });
    viewer.send(Ws::Binary(crypt.enc(&login.write_to_bytes().unwrap()).into())).await.unwrap();
    loop {
        let m = timeout(Duration::from_secs(60), viewer.next()).await.expect("an answer to the login").unwrap().unwrap();
        let Ws::Binary(b) = m else { continue };
        let mut b = BytesMut::from(&b[..]);
        crypt.dec(&mut b).unwrap();
        if let Some(message::Union::LoginResponse(r)) = Message::parse_from_bytes(&b).unwrap().union {
            assert!(r.has_peer_info(), "refused: {}", r.error());
            break;
        }
    }
    let listed = format!("session {SESSION}\nok\n");
    let mine = uuid::parse(SESSION).unwrap();
    while !server::send_for_test(&srv, id, Arc::new(Message::new())) {
        tokio::task::yield_now().await; // it joins the server just after its answer
    }
    assert_eq!((answer_control_line("STATUS"), UP.lock().unwrap().clone()), (listed.clone(), vec![mine]));

    // Far more than the sockets hold. Once some of it has come, the host is in the middle of a write, and nothing is read from then on.
    mark.store(read.load(Ordering::SeqCst) + (1 << 20), Ordering::SeqCst);
    for _ in 0..8 {
        let mut misc = Misc::new();
        misc.set_chat_message(ChatMessage { text: "x".repeat(12 << 20), ..Default::default() });
        let mut big = Message::new();
        big.set_misc(misc);
        assert!(server::send_for_test(&srv, id, Arc::new(big)));
    }
    tokio::select! {
        _ = passed.notified() => {}
        _ = async { while viewer.next().await.is_some() {} } => panic!("the host closed"),
    }
    assert!(!session.is_finished() && answer_control_line("STATUS") == listed);

    assert_eq!(answer_control_line(&format!("END {SESSION}")), "ok\n");
    // It gives the write up after a quarter of a second. By itself the write would only fail after 12 s.
    timeout(Duration::from_secs(10), async {
        while answer_control_line("STATUS") != "ok\n" || !UP.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the connection is gone and its notice is down");
    assert_eq!(LOCKS.load(Ordering::SeqCst), 0, "the PC is not locked");
    // What may be left is the bare socket: if the reason still went out, the host waits up to 10 s for the viewer to hang up.
    drop(viewer);
    session.await.unwrap();
}
