//! Server-initiated session end. Replaces `hbbs_http::sync` (RustDesk's heartbeat to its web console): the same
//! `broadcast::Receiver<Vec<i32>>` of connection ids that `Connection::start` already selects on, fed locally.
//!
//! The broadcast channel can drop messages when a receiver lags, so every end is also kept in [`REGISTRY`] with its reason; a
//! connection checks that whenever its receiver fires, whether it got the message or a `Lagged` error.
//! Callers: the Player's control pipe (`mestra::pipe`, through `mestra_host::control`) and the host-local session cap.

use hbb_common::tokio::sync::broadcast;
use mestra_host::sessions::{Registry, CLOSED, IDLE, LIMIT};
use std::sync::Mutex;
use std::time::{Duration, Instant};

lazy_static::lazy_static! {
    static ref SENDER: broadcast::Sender<Vec<i32>> = broadcast::channel::<Vec<i32>>(256).0;
    static ref REGISTRY: Mutex<Registry> = Default::default();
}

pub fn signal_receiver() -> broadcast::Receiver<Vec<i32>> {
    SENDER.subscribe()
}

pub fn register(session_id: [u8; 16], conn_id: i32) {
    REGISTRY.lock().unwrap().register(session_id, conn_id, Instant::now());
}

/// The connection carries the session's screen (a desktop session): its viewer closing it is the viewer ending the session.
pub fn is_main(conn_id: i32) {
    REGISTRY.lock().unwrap().is_main(conn_id);
}

/// The session may control the screen (see `Registry::controls`).
pub fn controls(session_id: &[u8; 16]) {
    REGISTRY.lock().unwrap().controls(session_id, Instant::now());
}

/// The session was used (see `Registry::touch`).
pub fn touch(session_id: &[u8; 16]) {
    REGISTRY.lock().unwrap().touch(session_id, Instant::now());
}

pub fn set_idle(session_id: &[u8; 16], secs: u32) {
    REGISTRY.lock().unwrap().set_idle(session_id, Duration::from_secs(secs.into()));
}

/// Ends the sessions that went unused for their limit.
pub fn end_idle() {
    let idle = REGISTRY.lock().unwrap().idle(Instant::now());
    for s in idle {
        end_session(&s, IDLE);
    }
}

/// The connection is gone.
pub fn unregister(session_id: &[u8; 16], conn_id: i32) {
    REGISTRY.lock().unwrap().unregister(session_id, conn_id);
}

/// The sessions for the Player's STATUS (see `Registry::list`: reading it uses up what came and went).
pub fn sessions() -> Vec<[u8; 16]> {
    REGISTRY.lock().unwrap().list()
}

/// The viewer sent its close reason on this connection: it ended the session itself (its End, or its tab closing).
pub fn viewer_closed(conn_id: i32) {
    REGISTRY.lock().unwrap().viewer_closed(conn_id);
}

/// The sessions ended at the screen or by their viewer that the Player has not been told of, with the code for each.
pub fn take_ended() -> Vec<([u8; 16], &'static str)> {
    REGISTRY.lock().unwrap().take_ended()
}

/// What the viewer is told when this connection has to close; `None` while it may go on.
pub fn closed(conn_id: i32) -> Option<String> {
    REGISTRY.lock().unwrap().why(conn_id).map(|why| format!("{CLOSED}{why}"))
}

fn send(ids: Vec<i32>) {
    if !ids.is_empty() {
        let _ = SENDER.send(ids);
    }
}

pub fn end_session(session_id: &[u8; 16], why: &'static str) {
    let ids = REGISTRY.lock().unwrap().end(session_id, why);
    send(ids);
}

pub fn end_all(why: &'static str) {
    let ids = REGISTRY.lock().unwrap().end_all(why);
    send(ids);
}

/// A connection ends itself at the host-local `max_session_secs`.
pub fn end_at_limit(conn_id: i32) {
    let ids = REGISTRY.lock().unwrap().end_conn(conn_id, LIMIT);
    send(ids);
}
