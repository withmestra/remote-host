// SPDX-License-Identifier: AGPL-3.0-only
//! The RustDesk wire messages, generated at build time from the fork's own `.proto` files, and the two envelopes over WebSocket:
//! one binary frame is exactly one protobuf message (the relay adds and strips the length prefix itself).

include!(concat!(env!("OUT_DIR"), "/protos_all.rs"));

use protobuf::Message as _;

pub use message::Message;
pub use rendezvous::RendezvousMessage;

/// A frame larger than this is hostile or corrupt (the viewer's own limit).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub fn encode<M: protobuf::Message>(m: &M) -> Vec<u8> {
    m.write_to_bytes().unwrap_or_default()
}

pub fn decode_message(b: &[u8]) -> Option<Message> {
    (b.len() <= MAX_FRAME_BYTES).then(|| Message::parse_from_bytes(b).ok()).flatten()
}

pub fn decode_rendezvous(b: &[u8]) -> Option<RendezvousMessage> {
    (b.len() <= MAX_FRAME_BYTES).then(|| RendezvousMessage::parse_from_bytes(b).ok()).flatten()
}
