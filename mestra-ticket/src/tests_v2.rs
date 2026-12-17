//! Version 2 tickets (one flags byte). Vectors in `testdata/ticket_v2_vectors.json` were made by an independent Python
//! implementation of the spec in `docs/ticket-v2-wire-format.md`; the Go broker must reproduce them byte for byte.

use crate::nonce::MemNonceStore;
use crate::policy::{control_permission_bits, policy_for, Denied, SessionKind};
use crate::ticket::{verify_at, Flags, Perms, TicketError, DOMAIN, DOMAIN_V2, WIRE_CHARS_V2};
use crate::verifier::{AdmitError, Verifier};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::Value;

fn sk() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn payload(version: u8, perms: u8, flags: u8, nb: i64, exp: i64) -> Vec<u8> {
    let mut p = vec![version];
    p.extend_from_slice(&[0x11; 16]);
    p.extend_from_slice(&[0x22; 16]);
    p.extend_from_slice(&[0x33; 16]);
    p.push(perms);
    p.extend_from_slice(&nb.to_be_bytes());
    p.extend_from_slice(&exp.to_be_bytes());
    p.extend_from_slice(&[0x44; 16]);
    if version == 2 {
        p.push(flags);
    }
    p
}

fn sign(domain: &[u8], p: &[u8]) -> String {
    let mut m = domain.to_vec();
    m.extend_from_slice(p);
    let mut raw = p.to_vec();
    raw.extend_from_slice(&sk().sign(&m).to_bytes());
    URL_SAFE_NO_PAD.encode(raw)
}

fn v2(perms: u8, flags: u8) -> String {
    sign(DOMAIN_V2, &payload(2, perms, flags, 1000, 1300))
}

#[test]
fn go_must_reproduce_these_vectors() {
    let v: Value =
        serde_json::from_str(include_str!("../testdata/ticket_v2_vectors.json")).unwrap();
    let pk = sk().verifying_key();
    assert_eq!(
        hex::encode(pk.to_bytes()),
        v["public_key_hex"].as_str().unwrap()
    );
    for (name, perms, flags) in [
        ("view_notice", 1u8, 4u8),
        ("control_clipboard_file", 3, 3),
        ("control_all", 3, 7),
    ] {
        let e = &v[name];
        let wire = e["ticket"].as_str().unwrap();
        assert_eq!(wire.len(), WIRE_CHARS_V2);
        let t = verify_at(&pk, wire).unwrap();
        assert_eq!(
            (t.version, t.perms.0, t.flags.0),
            (2, perms, flags),
            "{name}"
        );
        assert_eq!((t.not_before, t.expires), (1_800_000_000, 1_800_000_300));
        // Rust re-signing the documented payload gives the same text (Ed25519 is deterministic).
        let p = hex::decode(e["payload_hex"].as_str().unwrap()).unwrap();
        assert_eq!(sign(DOMAIN_V2, &p), wire, "{name}");
    }
}

#[test]
fn flags_parse_and_v1_has_none() {
    let pk = sk().verifying_key();
    let t = verify_at(&pk, &v2(3, 7)).unwrap();
    assert!(
        t.flags.has(Flags::CLIPBOARD) && t.flags.has(Flags::FILE) && t.flags.has(Flags::NOTICE)
    );
    let t = verify_at(&pk, &v2(1, 4)).unwrap();
    assert!(t.flags.has(Flags::NOTICE) && !t.flags.has(Flags::CLIPBOARD));
    let v1 = sign(DOMAIN, &payload(1, 3, 0, 1000, 1300));
    let t = verify_at(&pk, &v1).unwrap();
    assert_eq!((t.version, t.flags), (1, Flags(0)));
}

#[test]
fn bad_flag_combinations_are_malformed() {
    let pk = sk().verifying_key();
    for (what, perms, flags) in [
        ("reserved bit 8", 3u8, 8u8),
        ("reserved bit 128", 3, 128),
        ("clipboard on a view ticket", 1, 1),
        ("file on a view ticket", 1, 2),
        ("clipboard on a shell ticket", 4, 1),
    ] {
        assert_eq!(
            verify_at(&pk, &v2(perms, flags)),
            Err(TicketError::Malformed),
            "{what}"
        );
    }
}

#[test]
fn versions_cannot_be_confused() {
    let pk = sk().verifying_key();
    // v2 body under the v1 domain, and v1 body under the v2 domain: signature failures.
    assert_eq!(
        verify_at(&pk, &sign(DOMAIN, &payload(2, 3, 1, 1000, 1300))),
        Err(TicketError::Signature)
    );
    assert_eq!(
        verify_at(&pk, &sign(DOMAIN_V2, &payload(1, 3, 0, 1000, 1300))),
        Err(TicketError::Signature)
    );
    // Version byte that disagrees with the length: malformed before any signature work.
    let mut p = payload(2, 3, 0, 1000, 1300);
    p[0] = 1;
    assert_eq!(
        verify_at(&pk, &sign(DOMAIN_V2, &p)),
        Err(TicketError::Malformed)
    );
    let mut p = payload(1, 3, 0, 1000, 1300);
    p[0] = 2;
    assert_eq!(
        verify_at(&pk, &sign(DOMAIN, &p)),
        Err(TicketError::Malformed)
    );
}

#[test]
fn policy_follows_the_flags() {
    let d = SessionKind::Desktop;
    let p = policy_for(Perms(3), Flags(0), d).unwrap();
    assert!(p.keyboard && !p.clipboard && !p.file);
    let p = policy_for(Perms(3), Flags(Flags::CLIPBOARD), d).unwrap();
    assert!(p.keyboard && p.clipboard && !p.file);
    let p = policy_for(Perms(3), Flags(Flags::FILE | Flags::CLIPBOARD), d).unwrap();
    assert!(p.clipboard && p.file && !p.audio && !p.restart && !p.terminal);
    // Notice never changes what a session may do.
    assert_eq!(
        policy_for(Perms(1), Flags(Flags::NOTICE), d),
        policy_for(Perms(1), Flags(0), d)
    );
    // The file-transfer connection is served only with the file flag; the other channels never.
    assert_eq!(
        policy_for(Perms(3), Flags(0), SessionKind::FileTransfer),
        Err(Denied::KindDisabled)
    );
    let ft = policy_for(Perms(3), Flags(Flags::FILE), SessionKind::FileTransfer).unwrap();
    assert!(ft.file && !ft.keyboard && !ft.clipboard);
    for k in [
        SessionKind::PortForward,
        SessionKind::ViewCamera,
        SessionKind::Terminal,
    ] {
        assert_eq!(policy_for(Perms(3), Flags(7), k), Err(Denied::KindDisabled));
    }
    // Permission bits: clipboard and file enabled (2), the rest explicit.
    let bits = control_permission_bits(&policy_for(Perms(3), Flags(3), d).unwrap());
    assert_eq!(bits >> 4 & 3, 2); // clipboard index 2
    assert_eq!(bits >> 6 & 3, 2); // file index 3
    assert_eq!(bits >> 8 & 3, 1); // audio index 4 stays off
}

#[test]
fn v2_goes_through_admit_with_the_lifetime_cap_and_single_use() {
    let pk = sk().verifying_key();
    let mut ver = Verifier::new(pk, [0x22; 16], MemNonceStore::new(8, 120));
    let t = v2(3, 7);
    let a = ver
        .admit(t.as_bytes(), SessionKind::Desktop, 1100, 0)
        .unwrap();
    assert!(a.policy.clipboard && a.policy.file && a.ticket.flags.has(Flags::NOTICE));
    assert!(matches!(
        ver.admit(t.as_bytes(), SessionKind::Desktop, 1101, 0),
        Err(AdmitError::Nonce(_))
    ));
    let long = sign(DOMAIN_V2, &payload(2, 3, 0, 1000, 1000 + 3601));
    assert!(matches!(
        ver.admit(long.as_bytes(), SessionKind::Desktop, 1100, 0),
        Err(AdmitError::TooLong)
    ));
    let edge = sign(DOMAIN_V2, &{
        let mut p = payload(2, 3, 0, 1000, 1000 + 3600);
        p[66] = 0x55;
        p
    });
    assert!(ver
        .admit(edge.as_bytes(), SessionKind::Desktop, 1100, 0)
        .is_ok());
}

fn uuid_bytes(text: &str) -> [u8; 16] {
    hex::decode(text.replace('-', "")).unwrap().try_into().unwrap()
}

/// Tickets that a lenient port takes and this crate refuses (`testdata/ticket_edge_vectors.json`, shared with the Android port).
#[test]
fn edge_vectors() {
    let v: Value = serde_json::from_str(include_str!("../testdata/ticket_edge_vectors.json")).unwrap();
    let key_bytes: [u8; 32] = hex::decode(v["public_key_hex"].as_str().unwrap()).unwrap().try_into().unwrap();
    let pk = ed25519_dalek::VerifyingKey::from_bytes(&key_bytes).unwrap();
    let vectors = v["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 3);
    for e in vectors {
        let name = e["name"].as_str().unwrap();
        let (ticket, now, skew) = (e["ticket"].as_str().unwrap(), e["now"].as_i64().unwrap(), e["skew"].as_i64().unwrap());
        // The debug name of the error, lowercase, without underscores: `Malformed`, `Signature`, `TooLong`.
        let want = e["expect"].as_str().unwrap().replace('_', "");
        let got = match e["stage"].as_str().unwrap() {
            "verify" => format!("{:?}", verify_at(&pk, ticket).expect_err(name)),
            "admit" => {
                let mut ver = Verifier::new(pk, uuid_bytes(e["screen_id"].as_str().unwrap()), MemNonceStore::new(8, 120));
                format!("{:?}", ver.admit(ticket.as_bytes(), SessionKind::Desktop, now, skew).err().expect(name))
            }
            other => panic!("{other}"),
        };
        assert_eq!(got.to_lowercase(), want, "{name}");
    }
}
