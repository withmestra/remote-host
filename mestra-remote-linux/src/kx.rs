// SPDX-License-Identifier: AGPL-3.0-only
//! The key exchange and the stream cipher, as `hbb_common::tcp` does them (kx version 1) and as the viewer's `src/crypto.ts` does the
//! other end. NaCl formats: a signed message is signature then message; a secretbox is the 16-byte tag then the ciphertext.
//! `testdata/kx_vectors.json` was made by the viewer's own code (tweetnacl and @noble/hashes) and pins every function here.

use blake2::digest::{consts::U32, KeyInit, Mac};
use crypto_box::aead::AeadInPlace;
use crypto_box::{PublicKey, SalsaBox, SecretKey};
use crypto_secretbox::{Key, Nonce, XSalsa20Poly1305};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};

pub const KX_VERSION_LATEST: u32 = 1;
const SPLIT_CONTEXT: &[u8] = b"rdkx-spl";
const TAG: usize = 16;

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("the system has no random numbers");
    b
}

/// `sign::sign`: the 64-byte signature, then the message.
pub fn sign(sk: &SigningKey, msg: &[u8]) -> Vec<u8> {
    let mut out = sk.sign(msg).to_bytes().to_vec();
    out.extend_from_slice(msg);
    out
}

/// `sign::open`: the message, when the signature is the key's.
pub fn open_signed(signed: &[u8], pk: &VerifyingKey) -> Option<Vec<u8>> {
    if signed.len() < 64 {
        return None;
    }
    let sig = Signature::from_slice(&signed[..64]).ok()?;
    pk.verify(&signed[64..], &sig).ok()?;
    Some(signed[64..].to_vec())
}

/// The session key the viewer sealed to our box key: `box(key, zero nonce, theirs, ours)`.
pub fn unseal_session_key(symmetric: &[u8], their_pk: &[u8], our_sk: &[u8; 32]) -> Option<[u8; 32]> {
    let their: [u8; 32] = their_pk.try_into().ok()?;
    if symmetric.len() != 32 + TAG {
        return None;
    }
    let b = SalsaBox::new(&PublicKey::from(their), &SecretKey::from(*our_sk));
    let mut buf = symmetric[TAG..].to_vec();
    b.decrypt_in_place_detached(&[0u8; 24].into(), b"", &mut buf, symmetric[..TAG].into()).ok()?;
    buf.try_into().ok()
}

/// A box key pair for one connection: (public, secret).
pub fn box_keypair() -> ([u8; 32], [u8; 32]) {
    let sk = SecretKey::from(random::<32>());
    (*sk.public_key().as_bytes(), sk.to_bytes())
}

fn subkey(key: &[u8; 32], dir: u8, advertised: u32, picked: u32, initiator_pk: &[u8], responder_pk: &[u8]) -> [u8; 32] {
    let mut h = <blake2::Blake2bMac<U32> as KeyInit>::new_from_slice(key).expect("a 32-byte key");
    for part in [SPLIT_CONTEXT, &[dir], &advertised.to_le_bytes(), &picked.to_le_bytes(), initiator_pk, responder_pk] {
        h.update(part);
    }
    h.finalize().into_bytes().into()
}

/// What each side sends under and receives under, after a version 1 exchange. We are the responder.
pub struct Cipher {
    send: [u8; 32],
    recv: [u8; 32],
    send_seq: u64,
    recv_seq: u64,
}

fn nonce(seq: u64) -> Nonce {
    let mut n = [0u8; 24];
    n[..8].copy_from_slice(&seq.to_le_bytes());
    n.into()
}

impl Cipher {
    /// `advertised` is what we offered in our signed id, `picked` what the viewer chose: only version 1 is spoken.
    pub fn responder(key: &[u8; 32], advertised: u32, picked: u32, initiator_pk: &[u8], responder_pk: &[u8]) -> Option<Self> {
        if picked != 1 || picked > advertised || initiator_pk.len() != 32 || responder_pk.len() != 32 {
            return None;
        }
        let i2r = subkey(key, 1, advertised, picked, initiator_pk, responder_pk);
        let r2i = subkey(key, 2, advertised, picked, initiator_pk, responder_pk);
        Some(Self { send: r2i, recv: i2r, send_seq: 0, recv_seq: 0 })
    }

    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        self.send_seq += 1;
        let c = <XSalsa20Poly1305 as crypto_secretbox::KeyInit>::new(Key::from_slice(&self.send));
        let mut buf = plain.to_vec();
        let tag = c.encrypt_in_place_detached(&nonce(self.send_seq), b"", &mut buf).expect("a secretbox always seals");
        let mut out = Vec::with_capacity(TAG + buf.len());
        out.extend_from_slice(&tag);
        out.extend_from_slice(&buf);
        out
    }

    /// `None` for anything that is not the next frame, sealed by the other side. A frame of one byte or less is a keepalive and is
    /// the caller's to drop before this.
    pub fn open(&mut self, ct: &[u8]) -> Option<Vec<u8>> {
        if ct.len() <= TAG {
            return None;
        }
        self.recv_seq += 1;
        let c = <XSalsa20Poly1305 as crypto_secretbox::KeyInit>::new(Key::from_slice(&self.recv));
        let mut buf = ct[TAG..].to_vec();
        c.decrypt_in_place_detached(&nonce(self.recv_seq), b"", &mut buf, ct[..TAG].into()).ok()?;
        Some(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn vectors() -> Value {
        serde_json::from_str(include_str!("../testdata/kx_vectors.json")).unwrap()
    }
    fn h(v: &Value, k: &str) -> Vec<u8> {
        hex::decode(v[k].as_str().unwrap()).unwrap()
    }
    fn a32(b: Vec<u8>) -> [u8; 32] {
        b.try_into().unwrap()
    }

    #[test]
    fn a_signature_made_by_tweetnacl_opens_and_ours_matches_it() {
        let v = vectors();
        let sk = SigningKey::from_bytes(&a32(h(&v, "sign_seed")));
        assert_eq!(sk.verifying_key().to_bytes().to_vec(), h(&v, "sign_pk"));
        let pk = sk.verifying_key();
        assert_eq!(open_signed(&h(&v, "signed"), &pk).unwrap(), h(&v, "signed_plain"));
        assert_eq!(sign(&sk, &h(&v, "signed_plain")), h(&v, "signed"));
        let mut bad = h(&v, "signed");
        bad[70] ^= 1;
        assert!(open_signed(&bad, &pk).is_none());
        assert!(open_signed(&bad[..10], &pk).is_none());
    }

    #[test]
    fn the_session_key_the_viewer_sealed_opens() {
        let v = vectors();
        let key = unseal_session_key(&h(&v, "sealed_key"), &h(&v, "viewer_box_pk"), &a32(h(&v, "host_box_sk"))).unwrap();
        assert_eq!(key.to_vec(), h(&v, "session_key"));
        let mut tampered = h(&v, "sealed_key");
        tampered[3] ^= 1;
        assert!(unseal_session_key(&tampered, &h(&v, "viewer_box_pk"), &a32(h(&v, "host_box_sk"))).is_none());
        assert!(unseal_session_key(&h(&v, "sealed_key")[1..], &h(&v, "viewer_box_pk"), &a32(h(&v, "host_box_sk"))).is_none());
    }

    #[test]
    fn the_stream_reads_the_viewers_frames_and_the_viewer_can_read_ours() {
        let v = vectors();
        let key = a32(h(&v, "session_key"));
        let mut c = Cipher::responder(&key, 1, 1, &h(&v, "viewer_box_pk"), &h(&v, "host_box_pk")).unwrap();
        assert_eq!(c.send, a32(h(&v, "responder_to_initiator")));
        assert_eq!(c.recv, a32(h(&v, "initiator_to_responder")));
        assert_eq!(c.open(&h(&v, "viewer_frame_1")).unwrap(), h(&v, "plain"));
        assert_eq!(c.open(&h(&v, "viewer_frame_2")).unwrap(), h(&v, "plain"));
        assert_eq!(c.seal(&h(&v, "plain")), h(&v, "host_frame_1"));
        // Frames must come in order: the first again is the third, and does not open.
        assert!(c.open(&h(&v, "viewer_frame_1")).is_none());
    }

    #[test]
    fn only_key_exchange_version_one_is_spoken() {
        let (pk, k) = (&[1u8; 32], &[2u8; 32]);
        assert!(Cipher::responder(k, 1, 0, pk, pk).is_none());
        assert!(Cipher::responder(k, 1, 2, pk, pk).is_none());
        assert!(Cipher::responder(k, 0, 1, pk, pk).is_none());
        assert!(Cipher::responder(k, 1, 1, &pk[..31], pk).is_none());
    }
}
