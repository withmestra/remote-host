//! Tests against the Go golden vectors (`testdata/ticket_vectors.json`, see `testdata/PROVENANCE.md`).
//! Time is always an argument: nothing here reads the wall clock.

use crate::clock::{judged_now, Offset};
use crate::nonce::{FileNonceStore, MemNonceStore, NonceError, NonceStore};
use crate::policy::{control_permission_bits, policy_for, Denied, SessionKind};
use crate::ticket::{
    parse_password, verify, verify_at, Flags, Perms, TicketError, DOMAIN, DOMAIN_V2, WIRE_CHARS,
};
use crate::verifier::{AdmitError, Verifier};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use serde_json::Value;
use std::path::PathBuf;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../testdata/ticket_vectors.json")).expect("vectors parse")
}
fn pubkey(v: &Value) -> VerifyingKey {
    let b: [u8; 32] = hex::decode(v["public_key_hex"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    VerifyingKey::from_bytes(&b).unwrap()
}
fn signing(v: &Value) -> SigningKey {
    let b: [u8; 32] = hex::decode(v["seed_hex"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    SigningKey::from_bytes(&b)
}
fn uuid_bytes(s: &str) -> [u8; 16] {
    hex::decode(s.replace('-', "")).unwrap().try_into().unwrap()
}
fn valid(v: &Value, name: &str) -> Value {
    v["valid"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .unwrap()
        .clone()
}
fn ticket_of(e: &Value) -> String {
    e["ticket"].as_str().unwrap().to_owned()
}
/// A ticket the vector key signs over `payload`, as the Go signer would.
fn mint(sk: &SigningKey, payload: &[u8]) -> String {
    let mut msg = DOMAIN.to_vec();
    msg.extend_from_slice(payload);
    let mut raw = payload.to_vec();
    raw.extend_from_slice(&sk.sign(&msg).to_bytes());
    URL_SAFE_NO_PAD.encode(raw)
}
fn payload_of(e: &Value) -> Vec<u8> {
    hex::decode(e["payload_hex"].as_str().unwrap()).unwrap()
}
fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mestra-ticket-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}
const T0: i64 = 1_800_000_100; // inside the view and control vectors' window
const SKEW: i64 = 120;

fn verifier(v: &Value, screen: &str) -> Verifier<MemNonceStore> {
    Verifier::new(pubkey(v), uuid_bytes(screen), MemNonceStore::new(8, SKEW))
}
const SCREEN: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

// ---- the wire format -------------------------------------------------------------------------------------------

#[test]
fn valid_vectors_parse_to_their_fields_and_are_195_chars() {
    let v = vectors();
    for e in v["valid"].as_array().unwrap() {
        let wire = ticket_of(e);
        assert_eq!(wire.len(), WIRE_CHARS, "{}", e["name"]);
        let now = e["not_before"].as_i64().unwrap();
        let t =
            verify(&pubkey(&v), &wire, now).unwrap_or_else(|err| panic!("{}: {err}", e["name"]));
        assert_eq!(t.session_id, uuid_bytes(e["session_id"].as_str().unwrap()));
        assert_eq!(t.screen_id, uuid_bytes(e["screen_id"].as_str().unwrap()));
        assert_eq!(t.org_id, uuid_bytes(e["org_id"].as_str().unwrap()));
        assert_eq!(t.perms, Perms(e["perms"].as_u64().unwrap() as u8));
        assert_eq!(
            (t.not_before, t.expires),
            (now, e["expires"].as_i64().unwrap())
        );
        assert_eq!(
            t.nonce.to_vec(),
            hex::decode(e["nonce"].as_str().unwrap()).unwrap()
        );
    }
}

#[test]
fn the_key_in_the_vectors_is_the_seeds_and_resigning_reproduces_go_byte_for_byte() {
    let v = vectors();
    let sk = signing(&v);
    assert_eq!(sk.verifying_key(), pubkey(&v));
    for e in v["valid"].as_array().unwrap() {
        let mut msg = DOMAIN.to_vec();
        msg.extend_from_slice(&payload_of(e));
        assert_eq!(
            hex::encode(sk.sign(&msg).to_bytes()),
            e["signature_hex"].as_str().unwrap(),
            "{}",
            e["name"]
        );
        assert_eq!(mint(&sk, &payload_of(e)), ticket_of(e), "{}", e["name"]);
    }
}

#[test]
fn validity_window_matches_go_at_both_edges() {
    let v = vectors();
    for e in v["valid"].as_array().unwrap() {
        let (nb, ex) = (
            e["not_before"].as_i64().unwrap(),
            e["expires"].as_i64().unwrap(),
        );
        let wire = ticket_of(e);
        assert!(verify(&pubkey(&v), &wire, nb).is_ok());
        assert!(verify(&pubkey(&v), &wire, ex - 1).is_ok());
        assert_eq!(verify(&pubkey(&v), &wire, nb - 1), Err(TicketError::NotYet));
        assert_eq!(verify(&pubkey(&v), &wire, ex), Err(TicketError::Expired));
    }
}

#[test]
fn every_refused_vector_is_refused_with_go_s_kind() {
    let v = vectors();
    for e in v["refused"].as_array().unwrap() {
        let want = match e["error"].as_str().unwrap() {
            "not_yet" => TicketError::NotYet,
            "expired" => TicketError::Expired,
            "signature" => TicketError::Signature,
            "malformed" => TicketError::Malformed,
            other => panic!("unknown kind {other}"),
        };
        let got = verify(
            &pubkey(&v),
            e["ticket"].as_str().unwrap(),
            e["now"].as_i64().unwrap(),
        );
        assert_eq!(got, Err(want), "{}", e["name"]);
    }
}

#[test]
fn bad_signature_wrong_key() {
    let v = vectors();
    let other = SigningKey::from_bytes(&[7u8; 32]).verifying_key();
    let wire = ticket_of(&valid(&v, "view"));
    assert_eq!(verify(&other, &wire, T0), Err(TicketError::Signature));
}

#[test]
fn tampered_payload_or_signature_any_single_byte_is_a_signature_failure() {
    let v = vectors();
    let wire = ticket_of(&valid(&v, "control"));
    let raw = URL_SAFE_NO_PAD.decode(&wire).unwrap();
    for i in 0..raw.len() {
        let mut bad = raw.clone();
        bad[i] ^= 0x01;
        let t = URL_SAFE_NO_PAD.encode(&bad);
        assert_eq!(
            verify(&pubkey(&v), &t, T0),
            Err(TicketError::Signature),
            "byte {i}"
        );
    }
}

#[test]
fn text_with_unused_trailing_bits_is_malformed() {
    let v = vectors();
    let wire = ticket_of(&valid(&v, "view"));
    let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let last = *wire.as_bytes().last().unwrap();
    let idx = alphabet.iter().position(|c| *c == last).unwrap();
    assert_eq!(
        idx & 3,
        0,
        "the canonical last symbol has zero trailing bits"
    );
    let mut bad = wire.clone().into_bytes();
    *bad.last_mut().unwrap() = alphabet[idx | 1];
    let bad = String::from_utf8(bad).unwrap();
    assert_eq!(bad.len(), WIRE_CHARS);
    assert_eq!(verify(&pubkey(&v), &bad, T0), Err(TicketError::Malformed));
}

#[test]
fn validly_signed_but_wrong_shape_is_malformed() {
    let v = vectors();
    let sk = signing(&v);
    let base = payload_of(&valid(&v, "view"));
    for (what, at, val) in [
        ("perms 0", 49, 0u8),
        ("perms 8", 49, 8),
        ("perms 255", 49, 255),
        ("version 2", 0, 2),
        ("version 0", 0, 0),
    ] {
        let mut p = base.clone();
        p[at] = val;
        assert_eq!(
            verify_at(&pubkey(&v), &mint(&sk, &p)),
            Err(TicketError::Malformed),
            "{what}"
        );
    }
    // A payload of the wrong length, even validly signed, is refused before anything reads it.
    let mut long = base.clone();
    long.push(0);
    let mut m = DOMAIN_V2.to_vec();
    m.extend_from_slice(&long);
    let mut raw = long.clone();
    raw.extend_from_slice(&sk.sign(&m).to_bytes());
    assert_eq!(
        verify_at(&pubkey(&v), &URL_SAFE_NO_PAD.encode(raw)),
        Err(TicketError::Malformed) // v1 version byte in a v2-length body
    );
}

#[test]
fn password_field_must_be_exactly_a_ticket() {
    let v = vectors();
    let wire = ticket_of(&valid(&v, "view"));
    assert_eq!(parse_password(wire.as_bytes()), Ok(wire.as_str()));
    assert_eq!(parse_password(&[0u8; 32]), Err(TicketError::Malformed)); // a stock client's sha256 proof
    assert_eq!(parse_password(b""), Err(TicketError::Malformed));
    let mut bad = wire.into_bytes();
    bad[10] = 0xff;
    assert_eq!(parse_password(&bad), Err(TicketError::Malformed));
}

// ---- the host's decision ---------------------------------------------------------------------------------------

#[test]
fn admit_valid_view_and_control() {
    let v = vectors();
    let mut h = verifier(&v, SCREEN);
    let a = h
        .admit(
            ticket_of(&valid(&v, "view")).as_bytes(),
            SessionKind::Desktop,
            T0,
            SKEW,
        )
        .unwrap();
    assert!(!a.policy.keyboard, "view means no input at all");
    let a = h
        .admit(
            ticket_of(&valid(&v, "control")).as_bytes(),
            SessionKind::Desktop,
            T0,
            SKEW,
        )
        .unwrap();
    assert!(a.policy.keyboard);
    assert!(
        !a.policy.clipboard
            && !a.policy.file
            && !a.policy.audio
            && !a.policy.camera
            && !a.policy.terminal
    );
}

#[test]
fn wrong_screen_is_refused_and_does_not_burn_the_nonce() {
    let v = vectors();
    let mut store = MemNonceStore::new(8, SKEW);
    let wire = ticket_of(&valid(&v, "view"));
    let mut other = Verifier::new(
        pubkey(&v),
        uuid_bytes("00000000-0000-4000-8000-000000000001"),
        &mut store,
    );
    assert!(matches!(
        other.admit(wire.as_bytes(), SessionKind::Desktop, T0, SKEW),
        Err(AdmitError::Ticket(TicketError::Screen))
    ));
    assert!(store.is_empty());
    let mut right = Verifier::new(pubkey(&v), uuid_bytes(SCREEN), &mut store);
    assert!(right
        .admit(wire.as_bytes(), SessionKind::Desktop, T0, SKEW)
        .is_ok());
}

#[test]
fn expired_and_not_yet_with_and_without_skew() {
    let v = vectors();
    let wire = ticket_of(&valid(&v, "view"));
    let (nb, ex) = (1_800_000_000, 1_800_000_300);
    let adm =
        |now, skew| verifier(&v, SCREEN).admit(wire.as_bytes(), SessionKind::Desktop, now, skew);
    assert!(matches!(
        adm(ex, 0),
        Err(AdmitError::Ticket(TicketError::Expired))
    ));
    assert!(matches!(
        adm(nb - 1, 0),
        Err(AdmitError::Ticket(TicketError::NotYet))
    ));
    assert!(
        adm(ex + 14, 15).is_ok(),
        "a slow screen clock within the allowance"
    );
    assert!(matches!(
        adm(ex + 15, 15),
        Err(AdmitError::Ticket(TicketError::Expired))
    ));
    assert!(
        adm(nb - 15, 15).is_ok(),
        "a fast screen clock within the allowance"
    );
    assert!(matches!(
        adm(nb - 16, 15),
        Err(AdmitError::Ticket(TicketError::NotYet))
    ));
}

#[test]
fn replayed_nonce_is_refused() {
    let v = vectors();
    let mut h = verifier(&v, SCREEN);
    let wire = ticket_of(&valid(&v, "view"));
    assert!(h
        .admit(wire.as_bytes(), SessionKind::Desktop, T0, SKEW)
        .is_ok());
    assert!(matches!(
        h.admit(wire.as_bytes(), SessionKind::Desktop, T0 + 1, SKEW),
        Err(AdmitError::Nonce(NonceError::Replayed))
    ));
}

#[test]
fn replay_is_refused_after_a_restart_of_the_host() {
    let v = vectors();
    let dir = tmp("restart");
    let path = dir.join("nonces");
    let wire = ticket_of(&valid(&v, "control"));
    {
        let store = FileNonceStore::open(&path, 8, SKEW, T0).unwrap();
        let mut h = Verifier::new(pubkey(&v), uuid_bytes(SCREEN), store);
        assert!(h
            .admit(wire.as_bytes(), SessionKind::Desktop, T0, SKEW)
            .is_ok());
    }
    let store = FileNonceStore::open(&path, 8, SKEW, T0 + 5).unwrap();
    assert_eq!(store.len(), 1);
    let mut h = Verifier::new(pubkey(&v), uuid_bytes(SCREEN), store);
    assert!(matches!(
        h.admit(wire.as_bytes(), SessionKind::Desktop, T0 + 5, SKEW),
        Err(AdmitError::Nonce(NonceError::Replayed))
    ));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wrong_perms_for_the_session_asked() {
    let v = vectors();
    let sk = signing(&v);
    // A shell ticket opens no RustDesk desktop, and the screen id is its own.
    let shell = valid(&v, "shell");
    let mut h = verifier(&v, shell["screen_id"].as_str().unwrap());
    let r = h.admit(
        ticket_of(&shell).as_bytes(),
        SessionKind::Desktop,
        2_000_000_100,
        SKEW,
    );
    assert!(matches!(r, Err(AdmitError::Denied(Denied::NotPermitted))));
    // The RustDesk terminal and every other channel are off whatever the ticket says.
    for kind in [
        SessionKind::Terminal,
        SessionKind::FileTransfer,
        SessionKind::PortForward,
        SessionKind::ViewCamera,
    ] {
        for p in [
            Perms::VIEW,
            Perms::VIEW | Perms::CONTROL,
            Perms::SHELL,
            Perms::VIEW | Perms::CONTROL | Perms::SHELL,
        ] {
            assert_eq!(
                policy_for(Perms(p), Flags(0), kind),
                Err(Denied::KindDisabled)
            );
        }
    }
    // Control without view is signed but gets nothing.
    assert_eq!(
        policy_for(Perms(Perms::CONTROL), Flags(0), SessionKind::Desktop),
        Err(Denied::NotPermitted)
    );
    // A view ticket never grants keyboard, even if the viewer asks for it in its options (the host ignores those for permissions).
    assert!(
        !policy_for(Perms(Perms::VIEW), Flags(0), SessionKind::Desktop)
            .unwrap()
            .keyboard
    );
    // Over-long lifetimes are refused even when validly signed.
    let mut p = payload_of(&valid(&v, "view"));
    p[58..66].copy_from_slice(&(1_800_000_000i64 + 3601).to_be_bytes());
    let mut h = verifier(&v, SCREEN);
    assert!(matches!(
        h.admit(mint(&sk, &p).as_bytes(), SessionKind::Desktop, T0, SKEW),
        Err(AdmitError::TooLong)
    ));
}

#[test]
fn control_permission_bits_decode_like_rustdesk() {
    // src/common.rs get_control_permission: 2 bits per index, 1 disabled, 2 enabled, 0 unset.
    fn get(bits: u64, index: u32) -> Option<bool> {
        match (bits >> (index * 2)) & 0b11 {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }
    let view = control_permission_bits(
        &policy_for(Perms(Perms::VIEW), Flags(0), SessionKind::Desktop).unwrap(),
    );
    let control = control_permission_bits(
        &policy_for(
            Perms(Perms::VIEW | Perms::CONTROL),
            Flags(0),
            SessionKind::Desktop,
        )
        .unwrap(),
    );
    assert_eq!(get(view, 0), Some(false));
    assert_eq!(get(control, 0), Some(true));
    for i in 1..=13 {
        assert_eq!(get(view, i), Some(false), "view idx {i}");
        assert_eq!(get(control, i), Some(false), "control idx {i}");
    }
    assert_eq!(view >> 28, 0, "no bit beyond the 14 permissions");
}

// ---- the nonce store -------------------------------------------------------------------------------------------

fn n(i: u8) -> [u8; 16] {
    [i; 16]
}

#[test]
fn full_store_refuses_and_never_evicts_a_live_nonce() {
    let mut s = MemNonceStore::new(2, SKEW);
    s.redeem(&n(1), 1000, 900).unwrap();
    s.redeem(&n(2), 1000, 900).unwrap();
    assert!(matches!(s.redeem(&n(3), 1000, 900), Err(NonceError::Full)));
    assert!(
        matches!(s.redeem(&n(1), 1000, 900), Err(NonceError::Replayed)),
        "still remembered"
    );
    // Once the first two can no longer pass the time check, room opens up.
    s.redeem(&n(3), 2000, 1000 + SKEW).unwrap();
    assert_eq!(s.len(), 1);
}

#[test]
fn file_store_prunes_and_compacts_and_survives_a_torn_tail() {
    let dir = tmp("prune");
    let path = dir.join("nonces");
    {
        let mut s = FileNonceStore::open(&path, 4, SKEW, 100).unwrap();
        s.redeem(&n(1), 200, 100).unwrap();
        s.redeem(&n(2), 5000, 100).unwrap();
    }
    // A crash mid-append leaves half a record: it is dropped, the whole ones stay.
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(&[9u8; 11]);
    std::fs::write(&path, &bytes).unwrap();
    let mut s = FileNonceStore::open(&path, 4, SKEW, 150).unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(
        std::fs::read(&path).unwrap().len(),
        4 + 2 * 24,
        "torn tail removed"
    );
    // After the first expires (plus skew) it is pruned from memory and the file.
    s.redeem(&n(3), 6000, 200 + SKEW).unwrap();
    assert_eq!(s.len(), 2);
    assert_eq!(std::fs::read(&path).unwrap().len(), 4 + 2 * 24);
    drop(s);
    let s = FileNonceStore::open(&path, 4, SKEW, 200 + SKEW).unwrap();
    assert_eq!(s.len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_fast_clock_at_startup_does_not_forget_live_nonces() {
    let dir = tmp("fastclock");
    let path = dir.join("nonces");
    {
        let mut s = FileNonceStore::open(&path, 4, SKEW, 100).unwrap();
        s.redeem(&n(1), 500, 100).unwrap();
    }
    // The host starts with a clock years ahead (no Mestra offset yet), then the real time arrives.
    drop(FileNonceStore::open(&path, 4, SKEW, 4_000_000_000).unwrap());
    let mut s = FileNonceStore::open(&path, 4, SKEW, 200).unwrap();
    assert_eq!(s.len(), 1);
    assert!(matches!(
        s.redeem(&n(1), 500, 200),
        Err(NonceError::Replayed)
    ));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_foreign_record_file_quarantines_the_store() {
    let dir = tmp("corrupt");
    let path = dir.join("nonces");
    std::fs::write(&path, b"not a nonce file at all").unwrap();
    let mut s = FileNonceStore::open(&path, 4, SKEW, 1000).unwrap();
    assert!(dir.join("nonces.bad").exists());
    assert!(matches!(
        s.redeem(&n(1), 1500, 1000),
        Err(NonceError::Quarantined)
    ));
    // Tickets issued before the loss have all expired by now + lifetime + skew.
    s.redeem(&n(1), 9000, 1000 + 3600 + SKEW).unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unwritable_location_fails_closed() {
    let dir = tmp("nodir");
    assert!(FileNonceStore::open(&dir.join("missing").join("nonces"), 4, SKEW, 0).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

// ---- the clock -------------------------------------------------------------------------------------------------

#[test]
fn judged_now_uses_the_mestra_offset_when_fresh() {
    // A device clock an hour slow still judges tickets by Mestra time.
    assert_eq!(
        judged_now(
            1000,
            Some(Offset {
                secs: 3600,
                age_secs: 30
            }),
            300
        ),
        (4600, 15)
    );
    // A stale offset or none falls back to the device clock and the wide allowance.
    assert_eq!(
        judged_now(
            1000,
            Some(Offset {
                secs: 3600,
                age_secs: 301
            }),
            300
        ),
        (1000, 120)
    );
    assert_eq!(judged_now(1000, None, 300), (1000, 120));
}

/// Compaction only tidies: the ticket's record is on disk before it starts. One that fails (as a replace does on Windows while the file is open)
/// does not fail the ticket and loses nothing, and is tried again at the next redeem.
#[test]
fn a_compaction_that_fails_neither_fails_the_ticket_nor_forgets_one() {
    let dir = tmp("compact-fails");
    let path = dir.join("nonces");
    let mut s = FileNonceStore::open(&path, 8, SKEW, 100).unwrap();
    s.redeem(&n(1), 200, 100).unwrap();
    s.redeem(&n(2), 5000, 100).unwrap();
    let len = |p: &std::path::Path| std::fs::read(p).unwrap().len();
    assert_eq!(len(&path), 4 + 2 * 24);
    crate::nonce::refuse_replaces(1);
    // n(1) has expired: this redeem prunes it and owes a compaction, which is refused. The ticket is let in all the same.
    s.redeem(&n(3), 6000, 200 + SKEW).unwrap();
    assert_eq!(s.len(), 2, "n(1) is gone from memory");
    assert_eq!(len(&path), 4 + 3 * 24, "and still in the file, with the new one appended");
    assert!(matches!(s.redeem(&n(3), 6000, 201 + SKEW), Err(NonceError::Replayed)), "the store goes on");
    // The next redeem finds the compaction owed, and does it.
    s.redeem(&n(4), 6000, 202 + SKEW).unwrap();
    assert_eq!(len(&path), 4 + 3 * 24, "compacted: n(2), n(3), n(4)");
    drop(s);
    // Nothing was forgotten: a restart sees the three, and each is still used.
    let mut s = FileNonceStore::open(&path, 8, SKEW, 300 + SKEW).unwrap();
    assert_eq!(s.len(), 3);
    for k in [2, 3, 4] {
        assert!(matches!(s.redeem(&n(k), 6000, 300 + SKEW), Err(NonceError::Replayed)), "{k}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// If the file can't be opened again after a compaction, the next ticket is refused (its record could not be written), and nothing is let in
/// without one; once the file can be opened, the store goes on.
#[test]
fn a_store_that_cannot_open_its_file_again_refuses_the_next_ticket_and_recovers() {
    let dir = tmp("reopen-fails");
    let path = dir.join("nonces");
    let mut s = FileNonceStore::open(&path, 8, SKEW, 100).unwrap();
    s.redeem(&n(1), 200, 100).unwrap();
    s.redeem(&n(2), 5000, 100).unwrap();
    // The compaction's own reopen fails, and so does the fallback: the store has no file open.
    crate::nonce::refuse_opens(2);
    s.redeem(&n(3), 6000, 200 + SKEW).unwrap(); // its record was written before the compaction, so it is let in
    // The next redeem can't open the file to append: refused, and not recorded anywhere.
    crate::nonce::refuse_opens(1);
    assert!(matches!(s.redeem(&n(4), 6000, 201 + SKEW), Err(NonceError::Io(_))));
    assert_eq!(s.len(), 2, "n(4) is not remembered in memory");
    drop(s);
    let s = FileNonceStore::open(&path, 8, SKEW, 300 + SKEW).unwrap();
    assert_eq!(s.len(), 2, "nor on disk: n(2) and n(3) only");
    drop(s);
    // The same again, and then the store goes on once it can open the file: the ticket that was refused can be used, once.
    let mut s = FileNonceStore::open(&path, 8, SKEW, 400 + SKEW).unwrap();
    crate::nonce::refuse_opens(1);
    s.redeem(&n(6), 7000, 5200 + SKEW).unwrap(); // prunes n(2), compacts; its reopen is refused, the fallback works
    s.redeem(&n(4), 6000, 5201 + SKEW).unwrap();
    assert!(matches!(s.redeem(&n(4), 6000, 5202 + SKEW), Err(NonceError::Replayed)));
    let _ = std::fs::remove_dir_all(dir);
}
