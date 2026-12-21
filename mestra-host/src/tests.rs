//! The accept/refuse matrix for the login gate. No clock, no disk: time is a number the test passes.

use crate::config::{self, ConfigError};
use crate::login::{Gate, LoginInput, Refusal};
use crate::notice::NoticeMode;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use mestra_ticket::ticket::DOMAIN as TICKET_DOMAIN;
use mestra_ticket::{AdmitError, Denied, MemNonceStore, Perms, SessionKind, TicketError};

const SCREEN: &str = "0b0c0d0e-1111-4222-8333-444455556666";
const NB: i64 = 1_800_000_000;

fn sk() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn mint2(sk: &SigningKey, screen: &str, perms: u8, flags: u8, nonce: u8) -> String {
    let mut p = vec![0u8; 83];
    p[0] = 2;
    p[1..17].copy_from_slice(&[1u8; 16]);
    p[17..33].copy_from_slice(&crate::uuid::parse(screen).unwrap());
    p[33..49].copy_from_slice(&[3u8; 16]);
    p[49] = perms;
    p[50..58].copy_from_slice(&NB.to_be_bytes());
    p[58..66].copy_from_slice(&(NB + 300).to_be_bytes());
    p[66..82].copy_from_slice(&[nonce; 16]);
    p[82] = flags;
    let mut msg = mestra_ticket::ticket::DOMAIN_V2.to_vec();
    msg.extend_from_slice(&p);
    p.extend_from_slice(&sk.sign(&msg).to_bytes());
    URL_SAFE_NO_PAD.encode(p)
}

fn mint(sk: &SigningKey, screen: &str, perms: u8, nb: i64, exp: i64, nonce: u8) -> String {
    let mut p = vec![0u8; 82];
    p[0] = 1;
    p[1..17].copy_from_slice(&[1u8; 16]);
    p[17..33].copy_from_slice(&crate::uuid::parse(screen).unwrap());
    p[33..49].copy_from_slice(&[3u8; 16]);
    p[49] = perms;
    p[50..58].copy_from_slice(&nb.to_be_bytes());
    p[58..66].copy_from_slice(&exp.to_be_bytes());
    p[66..82].copy_from_slice(&[nonce; 16]);
    let mut msg = TICKET_DOMAIN.to_vec();
    msg.extend_from_slice(&p);
    p.extend_from_slice(&sk.sign(&msg).to_bytes());
    URL_SAFE_NO_PAD.encode(p)
}

fn signed_config(sk: &SigningKey, extra: &str, serial: u64) -> String {
    let body = format!(
        "mestra-remote-config 1\nserial={serial}\nscreen_id={SCREEN}\nrelay=relay.example.com:443\nrelay_key=KEY\nnotice=always\nmax_session_secs=3600\n{extra}"
    );
    let mut msg = config::DOMAIN.to_vec();
    msg.extend_from_slice(body.as_bytes());
    format!(
        "{body}sig={}\n",
        URL_SAFE_NO_PAD.encode(sk.sign(&msg).to_bytes())
    )
}

fn gate() -> Gate<MemNonceStore> {
    let k = sk();
    let cfg = config::load(&k.verifying_key(), &signed_config(&k, "", 1), 0).unwrap();
    Gate::new(cfg, k.verifying_key(), MemNonceStore::new(16, 120))
}

fn input<'a>(pw: &'a [u8], now: i64) -> LoginInput<'a> {
    LoginInput {
        username: SCREEN,
        password: pw,
        kind: SessionKind::Desktop,
        stream_secured: true,
        now,
        skew: 0,
    }
}

#[test]
fn valid_view_and_control_are_admitted_with_the_ticket_s_permissions() {
    let k = sk();
    let mut g = gate();
    let v = mint(&k, SCREEN, 1, NB, NB + 300, 1);
    let a = g.login(&input(v.as_bytes(), NB + 1)).unwrap();
    assert!(a.view_only && !a.admitted.policy.keyboard);
    assert!(!a.admitted.policy.clipboard && !a.admitted.policy.file);
    let n = a.notice.unwrap();
    assert_eq!(
        (n.mode, n.controlling, n.lasts),
        (NoticeMode::Always, false, 3600)
    );
    let c = mint(&k, SCREEN, 3, NB, NB + 300, 2);
    let a = g.login(&input(c.as_bytes(), NB + 1)).unwrap();
    assert!(!a.view_only && a.admitted.policy.keyboard && a.notice.unwrap().controlling);
}

#[test]
fn wrong_screen_ticket_is_refused() {
    let t = mint(
        &sk(),
        "ffffffff-1111-4222-8333-444455556666",
        1,
        NB,
        NB + 300,
        1,
    );
    let r = gate().login(&input(t.as_bytes(), NB + 1)).unwrap_err();
    assert!(matches!(
        r,
        Refusal::Ticket(AdmitError::Ticket(TicketError::Screen))
    ));
}

#[test]
fn expired_and_not_yet_and_the_skew_edges() {
    let t = mint(&sk(), SCREEN, 1, NB, NB + 300, 1);
    let mut g = gate();
    let e = g.login(&input(t.as_bytes(), NB + 300)).unwrap_err();
    assert!(matches!(
        e,
        Refusal::Ticket(AdmitError::Ticket(TicketError::Expired))
    ));
    let e = g.login(&input(t.as_bytes(), NB - 1)).unwrap_err();
    assert!(matches!(
        e,
        Refusal::Ticket(AdmitError::Ticket(TicketError::NotYet))
    ));
    // With 120 s of skew a clock 100 s fast or slow still passes, 120 s does not.
    let mut i = input(t.as_bytes(), NB - 100);
    i.skew = 120;
    assert!(g.login(&i).is_ok());
    let t2 = mint(&sk(), SCREEN, 1, NB, NB + 300, 2);
    let mut i = input(t2.as_bytes(), NB + 300 + 120);
    i.skew = 120;
    assert!(g.login(&i).is_err());
    let mut i = input(t2.as_bytes(), NB + 300 + 119);
    i.skew = 120;
    assert!(g.login(&i).is_ok());
}

#[test]
fn replayed_ticket_is_refused_and_a_refusal_before_the_nonce_does_not_burn_it() {
    let k = sk();
    let t = mint(&k, SCREEN, 1, NB, NB + 300, 1);
    let mut g = gate();
    // Insecure stream first: must not burn the nonce.
    let mut i = input(t.as_bytes(), NB + 1);
    i.stream_secured = false;
    assert!(matches!(g.login(&i).unwrap_err(), Refusal::Insecure));
    assert!(g.login(&input(t.as_bytes(), NB + 1)).is_ok());
    assert!(matches!(
        g.login(&input(t.as_bytes(), NB + 2)).unwrap_err(),
        Refusal::Ticket(AdmitError::Nonce(mestra_ticket::NonceError::Replayed))
    ));
}

#[test]
fn bad_signature_and_foreign_key_are_refused() {
    let other = SigningKey::from_bytes(&[9u8; 32]);
    let t = mint(&other, SCREEN, 1, NB, NB + 300, 1);
    let r = gate().login(&input(t.as_bytes(), NB + 1)).unwrap_err();
    assert!(matches!(
        r,
        Refusal::Ticket(AdmitError::Ticket(TicketError::Signature))
    ));
}

#[test]
fn permission_missing_or_for_another_channel_is_refused() {
    let mut g = gate();
    // Shell-only ticket cannot open a desktop session.
    let t = mint(&sk(), SCREEN, Perms::SHELL, NB, NB + 300, 1);
    assert!(matches!(
        g.login(&input(t.as_bytes(), NB + 1)).unwrap_err(),
        Refusal::Ticket(AdmitError::Denied(Denied::NotPermitted))
    ));
    // Control without view is not a ticket the server issues; refused as malformed or not permitted, never admitted.
    let t = mint(&sk(), SCREEN, Perms::CONTROL, NB, NB + 300, 2);
    assert!(g.login(&input(t.as_bytes(), NB + 1)).is_err());
    // File transfer, camera, terminal, port forward: the host serves none of them.
    for kind in [
        SessionKind::FileTransfer,
        SessionKind::ViewCamera,
        SessionKind::Terminal,
        SessionKind::PortForward,
    ] {
        let t = mint(&sk(), SCREEN, 3, NB, NB + 300, 3);
        let mut i = input(t.as_bytes(), NB + 1);
        i.kind = kind;
        assert!(matches!(
            g.login(&i).unwrap_err(),
            Refusal::Ticket(AdmitError::Denied(Denied::KindDisabled))
        ));
    }
}

#[test]
fn lifetime_cap_is_3600_exactly() {
    let mut g = gate();
    let ok = mint(&sk(), SCREEN, 1, NB, NB + 3600, 1);
    assert!(g.login(&input(ok.as_bytes(), NB + 1)).is_ok());
    let long = mint(&sk(), SCREEN, 1, NB, NB + 3601, 2);
    assert!(matches!(
        g.login(&input(long.as_bytes(), NB + 1)).unwrap_err(),
        Refusal::Ticket(AdmitError::TooLong)
    ));
}

#[test]
fn passwords_and_stock_credentials_never_get_in() {
    let mut g = gate();
    assert!(matches!(
        g.login(&input(b"", NB)).unwrap_err(),
        Refusal::EmptyPassword
    ));
    assert!(matches!(
        g.login(&input(&[0u8; 32], NB)).unwrap_err(),
        Refusal::StockCredential
    ));
    assert!(g.login(&input(b"hunter2", NB)).is_err());
    let mut i = input(&[0u8; 195], NB);
    assert!(g.login(&i).is_err());
    i.username = "123456789"; // a RustDesk-style numeric id
    assert!(matches!(g.login(&i).unwrap_err(), Refusal::WrongId));
}

#[test]
fn a_refusal_that_says_nothing_to_a_stranger_says_invalid() {
    let r = [
        Refusal::Insecure,
        Refusal::EmptyPassword,
        Refusal::StockCredential,
        Refusal::Ticket(AdmitError::Ticket(TicketError::Signature)),
        Refusal::Ticket(AdmitError::Ticket(TicketError::Malformed)),
        Refusal::Ticket(AdmitError::TooLong),
        Refusal::Ticket(AdmitError::Denied(Denied::NotPermitted)),
        Refusal::Ticket(AdmitError::Denied(Denied::KindDisabled)),
    ];
    assert!(r.iter().all(|r| r.client_message() == "Access refused: invalid"));
}

#[test]
fn each_refusal_tells_the_viewer_why() {
    use mestra_ticket::NonceError;
    let t = |e| Refusal::Ticket(e);
    let cases = [
        (Refusal::Held, "hold"),
        (Refusal::WrongId, "screen"),
        (t(AdmitError::Ticket(TicketError::Screen)), "screen"),
        (t(AdmitError::Ticket(TicketError::Expired)), "expired"),
        (t(AdmitError::Ticket(TicketError::NotYet)), "clock"),
        (t(AdmitError::Nonce(NonceError::Replayed)), "used"),
        (t(AdmitError::Nonce(NonceError::Full)), "busy"),
        (t(AdmitError::Nonce(NonceError::Quarantined)), "hold"),
    ];
    for (r, w) in cases {
        assert_eq!(r.reason(), w, "{r:?}");
        assert_eq!(r.client_message(), format!("Access refused: {w}"));
        assert!(crate::login::why::ALL.contains(&w));
    }
}

#[test]
fn the_reasons_are_one_lower_case_word_each_and_the_text_still_says_refused() {
    use crate::login::{refusal_text, why, Declined};
    let mut seen = std::collections::HashSet::new();
    for w in why::ALL {
        assert!(w.chars().all(|c| c.is_ascii_lowercase()), "{w}");
        assert!(seen.insert(w), "{w} twice");
        // An old viewer looks for "refused" in the text and nothing else.
        assert!(refusal_text(w).starts_with("Access refused: ") && refusal_text(w).contains("refused"));
    }
    assert_eq!(Declined::new(why::NOUSER, "log").client_message(), "Access refused: nouser");
}

#[test]
fn config_must_be_signed_complete_and_not_rolled_back() {
    let k = sk();
    let vk = k.verifying_key();
    assert!(config::load(&vk, &signed_config(&k, "", 5), 5).is_ok());
    assert_eq!(
        config::load(&vk, &signed_config(&k, "", 4), 5),
        Err(ConfigError::Rollback)
    );
    let other = SigningKey::from_bytes(&[9u8; 32]);
    assert_eq!(
        config::load(&vk, &signed_config(&other, "", 1), 0),
        Err(ConfigError::Signature)
    );
    // Tampered after signing.
    let t = signed_config(&k, "", 1).replace("notice=always", "notice=off");
    assert_eq!(config::load(&vk, &t, 0), Err(ConfigError::Signature));
    // Signed but with an extra or duplicate key, or a missing one.
    assert_eq!(
        config::load(&vk, &signed_config(&k, "debug=1\n", 1), 0),
        Err(ConfigError::Malformed)
    );
    assert_eq!(
        config::load(&vk, &signed_config(&k, "serial=2\n", 1), 0),
        Err(ConfigError::Malformed)
    );
    assert_eq!(config::load(&vk, "", 0), Err(ConfigError::Malformed));
}

#[test]
fn a_ticket_is_not_a_config_and_a_config_is_not_a_ticket() {
    let k = sk();
    let t = mint(&k, SCREEN, 1, NB, NB + 300, 1);
    assert!(config::load(&k.verifying_key(), &t, 0).is_err());
    let c = signed_config(&k, "", 1);
    assert!(gate().login(&input(c.as_bytes(), NB)).is_err());
}

#[test]
fn rustdesk_relays_are_refused_in_the_config() {
    let k = sk();
    for relay in [
        "rs-ny.rustdesk.com:21117",
        "API.RustDesk.com:443",
        "rustdesk.com:443",
    ] {
        let t = signed_config(&k, "", 1).replace("relay.example.com:443", relay);
        // Re-sign so only the relay rule can refuse it.
        let cut = t.rfind("sig=").unwrap();
        let mut msg = config::DOMAIN.to_vec();
        msg.extend_from_slice(&t.as_bytes()[..cut]);
        let t = format!(
            "{}sig={}\n",
            &t[..cut],
            URL_SAFE_NO_PAD.encode(k.sign(&msg).to_bytes())
        );
        assert_eq!(
            config::load(&k.verifying_key(), &t, 0),
            Err(ConfigError::Relay),
            "{relay}"
        );
    }
}

#[test]
fn no_pinned_key_means_no_key() {
    assert!(config::key_from_b64(&URL_SAFE_NO_PAD.encode([0u8; 32])).is_none());
    assert!(config::key_from_b64("nope").is_none());
    assert!(
        config::key_from_b64(&URL_SAFE_NO_PAD.encode(sk().verifying_key().to_bytes())).is_some()
    );
}

#[test]
fn uuid_must_be_lowercase_hyphenated() {
    assert!(crate::uuid::parse(SCREEN).is_some());
    assert!(crate::uuid::parse(&SCREEN.to_uppercase()).is_none());
    assert!(crate::uuid::parse("0b0c0d0e11114222833344445555666").is_none());
    assert!(crate::uuid::parse(&SCREEN.replace('-', "_")).is_none());
}

#[test]
fn locked_options_pin_our_relay_and_close_the_rest() {
    let k = sk();
    let cfg = config::load(&k.verifying_key(), &signed_config(&k, "", 1), 0).unwrap();
    let o: std::collections::HashMap<_, _> = cfg.locked_options().into_iter().collect();
    // No port on either name: with the same port on both, RustDesk cannot tell rendezvous from relay.
    assert_eq!(o["custom-rendezvous-server"], "relay.example.com");
    assert_eq!(o["relay-server"], "relay.example.com");
    assert_eq!(o["websocket-port"], "443");
    assert_eq!(o["enable-file-transfer"], "N");
    assert_eq!(o["direct-server"], "N");
    assert_eq!(o["allow-insecure-tls-fallback"], "N");
    assert_eq!(o["api-server"], "");
    assert!(o.values().all(|v| !v.contains("rustdesk.com")));
}

fn gate_with_notice(mode: &str) -> Gate<MemNonceStore> {
    let k = sk();
    let t = signed_config(&k, "", 1).replace("notice=always", &format!("notice={mode}"));
    let cut = t.rfind("sig=").unwrap();
    let mut msg = config::DOMAIN.to_vec();
    msg.extend_from_slice(&t.as_bytes()[..cut]);
    let t = format!(
        "{}sig={}\n",
        &t[..cut],
        URL_SAFE_NO_PAD.encode(k.sign(&msg).to_bytes())
    );
    let cfg = config::load(&k.verifying_key(), &t, 0).unwrap();
    Gate::new(cfg, k.verifying_key(), MemNonceStore::new(16, 120))
}

#[test]
fn v2_flags_turn_clipboard_and_file_on_and_v1_never_does() {
    let k = sk();
    let mut g = gate();
    let t = mint2(&k, SCREEN, 3, 3, 1);
    let a = g.login(&input(t.as_bytes(), NB + 1)).unwrap();
    assert!(a.admitted.policy.clipboard && a.admitted.policy.file && a.admitted.policy.keyboard);
    let t = mint2(&k, SCREEN, 3, 0, 2);
    let a = g.login(&input(t.as_bytes(), NB + 1)).unwrap();
    assert!(!a.admitted.policy.clipboard && !a.admitted.policy.file);
    let t = mint(&k, SCREEN, 3, NB, NB + 300, 3);
    let a = g.login(&input(t.as_bytes(), NB + 1)).unwrap();
    assert!(!a.admitted.policy.clipboard && !a.admitted.policy.file);
}

#[test]
fn file_transfer_connection_needs_the_file_flag() {
    let k = sk();
    let mut g = gate();
    let with = mint2(&k, SCREEN, 3, 2, 1);
    let mut i = input(with.as_bytes(), NB + 1);
    i.kind = SessionKind::FileTransfer;
    let a = g.login(&i).unwrap();
    assert!(a.admitted.policy.file && !a.admitted.policy.keyboard);
    let without = mint2(&k, SCREEN, 3, 1, 2);
    let mut i = input(without.as_bytes(), NB + 1);
    i.kind = SessionKind::FileTransfer;
    assert!(g.login(&i).is_err());
}

#[test]
fn notice_flag_shows_the_notice_even_when_the_config_says_off() {
    let k = sk();
    let mut off = gate_with_notice("off");
    let plain = mint2(&k, SCREEN, 1, 0, 1);
    assert!(off
        .login(&input(plain.as_bytes(), NB + 1))
        .unwrap()
        .notice
        .is_none());
    let asked = mint2(&k, SCREEN, 1, 4, 2);
    let n = off
        .login(&input(asked.as_bytes(), NB + 1))
        .unwrap()
        .notice
        .unwrap();
    assert_eq!((n.mode, n.controlling), (NoticeMode::Always, false));
    // A screen with no input (notice-only) shows it whatever the ticket says.
    let mut only = gate_with_notice("notice-only");
    let n = only
        .login(&input(plain.as_bytes(), NB + 1))
        .unwrap()
        .notice
        .unwrap();
    assert_eq!(n.mode, NoticeMode::NoticeOnly);
}

// ---- state quarantine, kill switch, control channel -------------------------------------------------------------

use crate::control::{self, Command, Host};
use crate::state::{judge, StateFacts, Verdict, WINDOW};
use std::cell::RefCell;

fn ready() -> StateFacts {
    StateFacts {
        nonces_len: Some(28),
        serial: Some(3),
        ..Default::default()
    }
}

#[test]
fn lost_state_quarantines_unless_the_installer_just_made_it() {
    let now = 5_000;
    assert_eq!(
        judge(&ready(), now),
        Verdict::Ready {
            consume_install_ok: false
        }
    );
    for f in [
        StateFacts {
            nonces_len: None,
            ..ready()
        },
        StateFacts {
            nonces_len: Some(0),
            ..ready()
        },
        StateFacts {
            serial: None,
            ..ready()
        },
    ] {
        assert_eq!(
            judge(&f, now),
            Verdict::Quarantine {
                until: now + WINDOW,
                persist: true
            }
        );
        // First install: the marker makes it a clean start, and is consumed.
        let fresh = StateFacts {
            install_ok: true,
            ..f
        };
        assert_eq!(
            judge(&fresh, now),
            Verdict::Ready {
                consume_install_ok: true
            }
        );
    }
}

#[test]
fn quarantine_survives_a_restart_and_a_reinstall_hold_wins_over_the_marker() {
    let now = 5_000;
    // The stored end is honoured and not extended; once it has passed the state is ordinary again.
    let f = StateFacts {
        quarantine_until: Some(now + 100),
        ..ready()
    };
    assert_eq!(
        judge(&f, now),
        Verdict::Quarantine {
            until: now + 100,
            persist: false
        }
    );
    assert_eq!(
        judge(&f, now + 100),
        Verdict::Ready {
            consume_install_ok: false
        }
    );
    // Disable then quickly re-enable: the installer wrote hold-until = uninstall + WINDOW, with a fresh install marker.
    let f = StateFacts {
        install_ok: true,
        nonces_len: None,
        serial: None,
        hold_until: Some(now + 3000),
        quarantine_until: None,
    };
    assert_eq!(
        judge(&f, now),
        Verdict::Quarantine {
            until: now + 3000,
            persist: false
        }
    );
    assert_eq!(
        judge(&f, now + 3000),
        Verdict::Ready {
            consume_install_ok: true
        }
    );
    // The window covers the longest ticket: lifetime cap plus skew on both sides.
    const _: () = assert!(WINDOW >= 3600 + 2 * 120);
}

#[test]
fn quarantine_and_hold_refuse_every_login_until_they_end() {
    let k = sk();
    let mut g = gate();
    let t = mint(&k, SCREEN, 1, NB, NB + 300, 1);
    g.quarantine_until(NB + 50);
    assert!(matches!(
        g.login(&input(t.as_bytes(), NB + 1)).unwrap_err(),
        Refusal::Held
    ));
    assert!(g.login(&input(t.as_bytes(), NB + 50)).is_ok()); // the nonce was not burned by the refusal
    g.set_hold_until(NB + 100);
    let t2 = mint(&k, SCREEN, 1, NB, NB + 300, 2);
    assert!(matches!(
        g.login(&input(t2.as_bytes(), NB + 99)).unwrap_err(),
        Refusal::Held
    ));
    g.set_hold_until(0); // RELEASE
    assert!(g.login(&input(t2.as_bytes(), NB + 99)).is_ok());
}

#[derive(Default)]
struct Spy(RefCell<Vec<String>>, Vec<[u8; 16]>);
impl Host for Spy {
    fn end_session(&self, id: &[u8; 16], why: &'static str) {
        self.0.borrow_mut().push(format!("end {} {why}", crate::uuid::text(id)));
    }
    fn end_all(&self, why: &'static str) {
        self.0.borrow_mut().push(format!("end_all {why}"));
    }
    fn set_clock_offset(&self, s: i64) {
        self.0.borrow_mut().push(format!("clock {s}"));
    }
    fn hold_until(&self, t: i64) {
        self.0.borrow_mut().push(format!("hold {t}"));
    }
    fn describe(&self, id: [u8; 16], d: control::Details) {
        let (id, w) = (crate::uuid::text(&id), d.who);
        self.0.borrow_mut().push(format!("session {id} {} {} {}/{}/{}", d.left, d.idle, w.name, w.org, w.note));
    }
    fn sessions(&self) -> Vec<[u8; 16]> {
        self.1.clone()
    }
    fn ended(&self) -> Vec<([u8; 16], &'static str)> {
        // The second of the vectors' sessions was ended at the screen; one that starts with 0x2b was closed by its viewer.
        self.1[1..].iter().map(|s| (*s, if s[0] == 0x2b { crate::sessions::VIEWER } else { crate::sessions::SCREEN })).collect()
    }
}

/// `testdata/control_vectors.txt` is shared with the Player's Go client, which must write exactly these lines and read exactly
/// these answers. One record a line: `now | command | what the host did, joined with "; " | answer, "\\n" for a newline`.
#[test]
fn control_vectors() {
    let text = include_str!("../testdata/control_vectors.txt");
    let open: Vec<[u8; 16]> = [
        "0b0c0d0e-1111-4222-8333-444455556666",
        "1b0c0d0e-1111-4222-8333-444455556666",
    ]
    .iter()
    .map(|s| crate::uuid::parse(s).unwrap())
    .collect();
    let mut n = 0;
    for l in text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = l.split('|').collect();
        assert_eq!(f.len(), 4, "{l}");
        let spy = Spy(Default::default(), open.clone());
        let got = control::answer(f[1], f[0].parse().unwrap(), &spy);
        assert_eq!(got.replace('\n', "\\n"), f[3], "{l}");
        assert_eq!(spy.0.take().join("; "), f[2], "{l}");
        n += 1;
    }
    assert!(n > 20, "{n} vectors");
}

#[test]
fn control_lines_that_no_vector_can_hold() {
    let spy = Spy::default();
    for bad in [&format!("CLOCK {}", "0".repeat(control::MAX_LINE))[..], "END \u{e9}"] {
        assert_eq!(control::answer(bad, 1_000, &spy), "err\n", "{bad:?}");
    }
    assert!(spy.0.borrow().is_empty(), "a refused line does nothing");
    assert_eq!(control::parse("RELEASE\r\n", 1_000), Some(Command::Release));
    assert_eq!(control::answer("STATUS", 1_000, &spy), "ok\n", "nothing open");
    let many = Spy(Default::default(), vec![[7; 16]; control::MAX_LISTED + 9]);
    let got = control::answer("STATUS", 1_000, &many);
    assert_eq!(got.lines().count(), control::MAX_LISTED + 1);
}

#[test]
fn a_session_that_came_and_went_is_listed_once() {
    use crate::sessions::{Registry, LIMIT, LOST, STOPPED};
    let (a, b) = ([1; 16], [2; 16]);
    let mut r = Registry::default();
    r.register(a, 10, std::time::Instant::now());
    r.unregister(&a, 10);
    assert_eq!(r.list(), [a], "gone before anyone asked");
    assert!(r.list().is_empty(), "and listed once only");
    r.register(b, 11, std::time::Instant::now());
    r.register(b, 12, std::time::Instant::now());
    assert_eq!(r.list(), [b]);
    r.unregister(&b, 11);
    assert_eq!(r.list(), [b], "one connection of two is left");
    assert_eq!(r.end(&b, LIMIT), [12]);
    assert_eq!(r.end_all(STOPPED), [12]);
    assert_eq!(r.why(12), Some(LIMIT), "the first reason stays");
    assert_eq!(r.why(11), None);
    r.unregister(&b, 12);
    assert_eq!(r.why(12), None, "nothing is kept of a connection that is gone");
    assert!(r.list().is_empty());
    assert!(r.end_conn(12, LIMIT).is_empty());
    assert!(r.end_all(LOST).is_empty() && r.why(12).is_none());
}

/// "End now" ends that session alone, and is told once.
#[test]
fn a_session_ended_at_the_screen_is_told_as_that() {
    use crate::sessions::{Registry, LIMIT, SCREEN};
    let (a, b) = ([1; 16], [2; 16]);
    let mut r = Registry::default();
    let now = std::time::Instant::now();
    r.register(a, 10, now);
    r.register(b, 20, now);
    assert_eq!(r.end(&a, SCREEN), [10]);
    assert_eq!((r.why(10), r.why(20)), (Some("screen"), None));
    r.end(&a, SCREEN); // pressed again before the connection has closed
    r.unregister(&a, 10);
    assert_eq!(r.take_ended(), [(a, SCREEN)]);
    r.end(&a, SCREEN);
    r.end(&b, LIMIT);
    r.end(&b, SCREEN);
    assert!(r.take_ended().is_empty(), "one is over, and the other ended for another reason first");
    assert!(crate::sessions::reason(SCREEN).is_none(), "the Player can't give it");
}

/// Seven days of running with no Player, over any number of starts.
#[test]
fn a_host_with_no_player_turns_itself_off() {
    use crate::watch::{Alone, ALONE};
    use std::time::{Duration, Instant};
    let at = Instant::now();
    let mut a = Alone::default();
    assert!(!a.tick(false, true, at));
    assert!(!a.tick(false, true, at + ALONE * 2) && a.ran() <= Duration::from_secs(5), "asleep, or off, is not running");
    let mut a = Alone::new(ALONE * 2);
    for s in 0..600 {
        assert!(!a.tick(false, true, at + Duration::from_secs(s)), "{s}: it has only just started");
    }
    for s in 600..6_000 {
        assert!(!a.tick(false, false, at + Duration::from_secs(s)), "{s}: another program has the pipe's name, so nobody can be heard");
    }
    assert!(a.tick(false, true, at + Duration::from_secs(6_001)));
    assert!(!a.tick(true, true, at + Duration::from_secs(6_002)) && a.ran().is_zero(), "the Player is back");
}

/// The Player goes away for a restart or an update and is back in time; then for good. Nothing but a line the host takes counts.
#[test]
fn sessions_end_when_the_player_goes_quiet() {
    use crate::watch::Watch;
    use std::time::{Duration, Instant};
    let spy = Spy::default();
    let at = Instant::now();
    let after = |s: u64| at + Duration::from_secs(s);
    let mut w = Watch::new();
    let say = |w: &mut Watch, line: &str, s: u64| w.answered(&control::answer(line, 1_000, &spy), after(s));
    assert!(!w.fresh(at) && w.silent(at), "nobody has spoken yet");
    say(&mut w, "status", 0);
    assert!(!w.fresh(at), "a line the host refuses is nobody");
    say(&mut w, "STATUS", 100);
    assert!(w.fresh(after(114)) && !w.fresh(after(115)), "a session needs a Player that was just heard");
    assert!(!w.silent(after(159)), "a restart of under a minute");
    say(&mut w, "CLOCK 3", 159);
    for (i, line) in ["", "status", "HOLD 5", "CLOCK x", "END nope"].iter().enumerate() {
        say(&mut w, line, 200 + i as u64);
    }
    assert!(!w.silent(after(218)) && w.silent(after(219)), "refused lines keep nothing alive");
    say(&mut w, "STATUS", 400);
    assert!(!w.silent(after(401)) && w.fresh(after(401)), "and it comes back");
    assert!(!w.silent(at), "a clock that steps back is no silence");
}

#[test]
fn a_session_nobody_uses_is_found() {
    use std::time::{Duration, Instant};
    let at = Instant::now();
    let after = |s: u64| at + Duration::from_secs(s);
    let mut r = crate::sessions::Registry::default();
    r.set_idle(&[1; 16], Duration::from_secs(600)); // not open: nothing to remember
    r.register([1; 16], 10, at);
    assert!(r.idle(after(9_999)).is_empty(), "Mestra has not said a limit");
    r.set_idle(&[1; 16], Duration::from_secs(600));
    r.register([2; 16], 20, at);
    r.set_idle(&[2; 16], Duration::from_secs(60));
    assert!(r.idle(after(9_999)).is_empty(), "a view has no idle limit here");
    r.controls(&[1; 16], at);
    r.controls(&[2; 16], at);
    assert!(r.idle(after(59)).is_empty());
    assert_eq!(r.idle(after(60)), [[2; 16]]);
    r.touch(&[2; 16], after(60));
    r.touch(&[9; 16], after(60));
    assert!(r.idle(after(119)).is_empty());
    r.register([1; 16], 11, after(300)); // another connection of the session: files
    assert!(r.idle(after(899)).iter().all(|s| *s != [1; 16]));
    r.unregister(&[2; 16], 20);
    assert_eq!(r.idle(after(900)), [[1; 16]]);
    r.unregister(&[1; 16], 10);
    assert_eq!(r.idle(after(900)), [[1; 16]], "its other connection is open");
    r.unregister(&[1; 16], 11);
    assert!(r.idle(after(9_999)).is_empty());
    assert_eq!(crate::sessions::IDLE, "idle");
}

/// The key the host signs with, the file it leaves, and what Mestra and the viewer's link carry are one key in one encoding.
#[test]
fn the_host_key_vector() {
    use ed25519_dalek::{Signer, SigningKey};
    let hex = |s: &str| -> Vec<u8> { (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect() };
    let text = include_str!("../testdata/host_key_vector.txt");
    let f: Vec<&str> = text.lines().find(|l| !l.starts_with('#')).unwrap().split('|').collect();
    let key = SigningKey::from_bytes(&hex(f[0]).try_into().unwrap());
    let pk = key.verifying_key().to_bytes();
    assert_eq!(pk.to_vec(), hex(f[1]));
    assert_eq!(f[2].len(), 43);
    assert_eq!(crate::hostkey::encode(&pk).unwrap(), format!("{}\n", f[2]));
    assert_eq!(key.sign(&hex(f[3])).to_bytes().to_vec(), hex(f[4]));
}

/// The vector the Player's `remoteHostKey` test holds too.
#[test]
fn the_public_key_file_is_what_the_player_reads() {
    use crate::hostkey;
    let mut pk = [0u8; 32];
    for (i, b) in pk.iter_mut().enumerate() {
        *b = 0xe0 + i as u8;
    }
    assert_eq!(
        hostkey::encode(&pk).as_deref(),
        Some("4OHi4-Tl5ufo6err7O3u7_Dx8vP09fb3-Pn6-_z9_v8\n")
    );
    assert!(hostkey::encode(&[0; 32]).is_none());
    assert!(hostkey::encode(&pk[..31]).is_none());
    let dir = std::env::temp_dir().join(format!("mestra-hostkey-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(hostkey::FILE), "an older key").unwrap();
    hostkey::write(&dir, &pk).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join(hostkey::FILE)).unwrap(),
        hostkey::encode(&pk).unwrap()
    );
    assert!(hostkey::write(&dir, &[]).is_err());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn no_sink_means_the_notice_is_unavailable() {
    use crate::notice::{NoNotice, NoticeSink};
    assert!(!NoNotice.available());
}

/// RustDesk's connection code needs Windows to run, so this reads it: the one place that starts the `--whiteboard` process is behind the
/// right to control.
#[test]
fn a_view_starts_no_whiteboard() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../rustdesk/src/server/connection.rs");
    let src = std::fs::read_to_string(path).unwrap();
    let starts: Vec<_> = src.match_indices("register_whiteboard(").filter(|(i, _)| !src[..*i].ends_with("un")).collect();
    assert_eq!(starts.len(), 1, "another place starts it");
    let before = &src[..starts[0].0];
    let option = &before[before.rfind("o.show_my_cursor.enum_value()").unwrap()..];
    assert!(option.contains("if q != BoolOption::NotSet && self.keyboard {"));
}

#[test]
fn a_session_that_ends_lets_go_of_every_key_and_button_it_holds_and_only_those() {
    use crate::held::Held;
    use std::time::Instant;
    let t = Instant::now();
    let (mut keys, mut buttons) = (Held::<u64>::default(), Held::<u8>::default());
    // Session 1 holds Ctrl and A and the left button; session 2 holds Shift and the right button.
    for k in [17, 65] {
        assert!(keys.press(1, k, t));
    }
    let _ = keys.press(2, 16, t);
    let _ = buttons.press(1, 1, t);
    let _ = buttons.press(2, 2, t);
    keys.release(1, &17); // Ctrl let go in the ordinary way
    let _ = keys.press(1, 17, t);
    let (mut k, b) = (keys.end_conn(1), buttons.end_conn(1));
    k.sort();
    assert_eq!((k.clone(), b.clone()), (vec![17, 65], vec![1]), "all of session 1's, at once");
    for k in &k {
        keys.done(1, k);
    }
    for b in &b {
        buttons.done(1, b);
    }
    assert_eq!(keys.end_conn(1), Vec::<u64>::new(), "and let go of once");
    assert_eq!((keys.take_all(), buttons.take_all()), (vec![16], vec![2]), "session 2's stayed until it ended");
    assert!(keys.is_empty() && buttons.is_empty());
}

/// There is one Ctrl: held by two sessions it is down until the last lets go or ends, whichever order they end in.
#[test]
fn a_key_two_sessions_hold_stays_down_until_the_last_of_them_lets_go_or_ends() {
    use crate::held::Held;
    use std::time::Instant;
    let t = Instant::now();
    for (first, second) in [(1, 2), (2, 1)] {
        let mut keys = Held::<u64>::default();
        let _ = keys.press(1, 17, t);
        let _ = keys.press(2, 17, t);
        assert_eq!(keys.end_conn(first), Vec::<u64>::new(), "the other still holds it: {first} first");
        assert!(!keys.is_empty());
        let last = keys.end_conn(second);
        assert_eq!(last, [17], "it goes with the last one");
        keys.done(second, &17);
        assert!(keys.is_empty());
        // And by letting go: the second to let go is the last.
        let _ = keys.press(1, 17, t);
        let _ = keys.press(2, 17, t);
        keys.release(first, &17);
        assert!(!keys.is_empty());
        keys.release(second, &17);
        assert!(keys.is_empty());
    }
}

/// One that could not be let go of stays recorded, for the timeout to try again.
#[test]
fn an_input_that_could_not_be_let_go_of_stays_recorded() {
    use crate::held::Held;
    use std::time::{Duration, Instant};
    let t = Instant::now();
    let mut b = Held::<u8>::default();
    let _ = b.press(1, 1, t);
    assert_eq!(b.end_conn(1), [1]); // the caller tries, and fails: no `done`
    assert!(!b.is_empty());
    assert_eq!(b.older_than(t + Duration::from_secs(360), Duration::from_secs(360)), [1], "found by the backstop");
    b.clear(&1);
    assert!(b.is_empty());
}

/// A viewer can send key-downs for any number of characters and let go of none: past the limit a press is refused, and nothing is dropped.
#[test]
fn a_connection_holds_only_so_many_inputs_and_a_press_past_that_is_refused() {
    use crate::held::{Held, MAX_PER_CONN};
    use std::time::Instant;
    let t = Instant::now();
    let mut keys = Held::<u64>::default();
    for i in 0..MAX_PER_CONN as u64 {
        assert!(keys.press(1, i, t));
    }
    assert!(!keys.press(1, 1000, t), "refused: not to be injected");
    assert!(keys.press(1, 5, t), "a repeat is not a new one");
    assert!(keys.press(2, 1000, t), "another connection has its own limit");
    let mut held = keys.end_conn(1);
    held.sort();
    assert_eq!(held, (0..MAX_PER_CONN as u64).collect::<Vec<_>>(), "everything accepted is still recorded, the refused is not");
    keys.release(1, &3); // a release is never refused, and makes room
    assert!(keys.press(1, 1000, t));
}

#[test]
fn a_press_the_viewer_never_let_go_is_found_by_its_age_and_a_repeat_does_not_renew_it() {
    use crate::held::Held;
    use std::time::{Duration, Instant};
    let t = Instant::now();
    let mut keys = Held::<u64>::default();
    let _ = keys.press(1, 65, t);
    let _ = keys.press(1, 65, t + Duration::from_secs(300));
    let _ = keys.press(1, 66, t + Duration::from_secs(300));
    assert_eq!(keys.older_than(t + Duration::from_secs(360), Duration::from_secs(360)), vec![65]);
}

/// The viewer's own End, or its tab closing, reaches the host as the viewer's close reason on the session's desktop connection; that is not a
/// link that dropped (a closed or failed stream), not a file connection closing, and not the viewer answering the host's own end.
#[test]
fn a_session_the_viewer_closed_is_told_as_that_and_a_dropped_link_is_not() {
    use crate::sessions::{Registry, LIMIT, SCREEN, VIEWER};
    let (a, b, c, d) = ([1; 16], [2; 16], [3; 16], [4; 16]);
    let mut r = Registry::default();
    let now = std::time::Instant::now();
    for (s, conn) in [(a, 10), (b, 20), (c, 30), (d, 40)] {
        r.register(s, conn, now);
        r.is_main(conn);
    }
    r.register(a, 11, now); // a also has a file connection, which is not its main one
    r.viewer_closed(11); // a: the viewer closed the file connection only
    r.viewer_closed(99); // not a connection of ours
    r.end(&b, LIMIT);
    r.viewer_closed(20); // b: the host ended it first
    r.viewer_closed(30); // c: the viewer closed its desktop
    // d: the link dropped; nothing is said, only the connection goes
    for (s, conn) in [(b, 20), (c, 30), (d, 40)] {
        r.unregister(&s, conn);
    }
    assert_eq!(r.take_ended(), [(c, VIEWER)], "only c was the viewer's doing");
    // a's desktop then drops: still not the viewer's doing.
    r.unregister(&a, 10);
    r.unregister(&a, 11);
    assert!(r.take_ended().is_empty(), "a file connection closing never counts, and a dropped desktop never does");
    assert!(r.take_ended().is_empty());
    // At the screen wins over the viewer's reply to it.
    r.register(a, 12, now);
    r.is_main(12);
    r.end(&a, SCREEN);
    r.viewer_closed(12); // the viewer sees it is ended and closes too: the host had ended it already
    r.unregister(&a, 12);
    assert_eq!(r.take_ended(), [(a, SCREEN)]);
    // The viewer closes the desktop while a file connection is still open: told once the session has no connection left.
    r.register(b, 21, now);
    r.is_main(21);
    r.register(b, 22, now);
    r.viewer_closed(21);
    r.unregister(&b, 21);
    assert!(r.take_ended().is_empty(), "b still has a connection open");
    r.unregister(&b, 22);
    assert_eq!(r.take_ended(), [(b, VIEWER)]);
    assert!(crate::sessions::reason(VIEWER).is_none(), "the Player can't give it");
}

#[test]
fn status_ended_says_who_closed_a_session() {
    let (a, v) = ([0x1b; 16], [0x2b; 16]);
    let spy = Spy(Default::default(), vec![[0x0b; 16], a, v]);
    let got = control::answer("STATUS ended", 1_000, &spy);
    let (ta, tv) = (crate::uuid::text(&a), crate::uuid::text(&v));
    assert!(got.contains(&format!("ended {ta} screen\n")) && got.contains(&format!("ended {tv} viewer\n")), "{got}");
    assert!(got.ends_with("ok\n"));
    assert!(!control::answer("STATUS", 1_000, &spy).contains("ended"), "a Player that did not ask is sent none");
}

#[test]
fn a_look_is_on_the_secure_desktop_at_either_end_or_just_after_one_that_was() {
    use crate::notice::{Desktop, SecureSeen, SECURE_GRACE};
    use std::time::{Duration, Instant};
    let t = Instant::now();
    let mut s = SecureSeen::default();
    assert_eq!(s.judge(false, false, t), Desktop::Own, "an ordinary look, with none before it");
    assert_eq!(s.judge(false, true, t + Duration::from_secs(1)), Desktop::Secure, "it came up during the look");
    assert_eq!(s.judge(true, false, t + Duration::from_secs(2)), Desktop::Secure, "it went during the look");
    let last = t + Duration::from_secs(2);
    assert_eq!(s.judge(false, false, last + SECURE_GRACE / 2), Desktop::Lingering);
    assert_eq!(s.judge(false, false, last + SECURE_GRACE), Desktop::Own, "later, a hidden banner is hidden");
}

#[test]
fn the_banner_list_is_one_line_for_each_with_its_creation_time_and_is_written_whole() {
    use crate::pids::{write_atomic, Banners, FILE};
    let mut b = Banners::default();
    assert_eq!(b.render(), "", "no banner: an empty file");
    b.add(4100, 133_800_000_000_000_001);
    b.add(88, 5);
    assert_eq!(b.render(), "88 5\n4100 133800000000000001\n", "ascending by process id");
    b.add(88, 6); // the id is another process's now
    assert!(b.contains(88, 6) && !b.contains(88, 5) && b.contains(4100, 133_800_000_000_000_001));
    assert_eq!(Banners::parse(&b.render()), b);
    assert_eq!(Banners::parse("1 2\nnonsense\n3\n4 x\n5 6 7\n-1 2\n9 10\n").render(), "1 2\n9 10\n", "what does not read is left out");
    b.remove(88);
    assert_eq!(b.render(), "4100 133800000000000001\n");
    b.clear();
    assert_eq!(b.render(), "");
    // Written to a temporary file and renamed over the list: nothing of the temporary one is left, and an earlier list is replaced whole.
    let dir = std::env::temp_dir().join(format!("mestra-pids-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    write_atomic(&dir, FILE, "1 2\n3 4\n").unwrap();
    write_atomic(&dir, FILE, "5 6\n").unwrap();
    assert_eq!(std::fs::read_to_string(dir.join(FILE)).unwrap(), "5 6\n");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_write_the_standby_blocks_is_tried_again_five_times_and_then_given_up() {
    use crate::pids::{retry, TRIES};
    assert_eq!(TRIES, 5);
    for failures in 0..8u32 {
        let (mut calls, mut pauses) = (0, 0);
        let got = retry(
            TRIES,
            || {
                calls += 1;
                if calls <= failures { Err(calls) } else { Ok(()) }
            },
            || pauses += 1,
        );
        let tries = (failures + 1).min(TRIES);
        assert_eq!(calls, tries, "{failures} failures");
        assert_eq!(pauses, tries - 1, "a pause between tries, none after the last");
        assert_eq!(got.is_ok(), failures < TRIES, "{failures} failures");
        if failures >= TRIES {
            assert_eq!(got, Err(TRIES), "the last error is the one that is kept");
        }
    }
}
