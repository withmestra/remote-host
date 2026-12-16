//! One [`Pacer`] for each connection that is being sent video. `connection.rs` reports what it sends and what comes back; the capture
//! loop in `video_service.rs` asks before it takes the next picture.
use mestra_host::pacing::Pacer;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

lazy_static::lazy_static! {
    static ref PACERS: Mutex<HashMap<i32, Pacer>> = Default::default();
}

/// Video is about to go to `conn`. Returns the number for the `TestDelay` that must follow it.
pub fn sent(conn: i32) -> i64 {
    PACERS.lock().unwrap().entry(conn).or_default().sent(Instant::now())
}

pub fn echoed(conn: i32, seq: i64) {
    if let Some(p) = PACERS.lock().unwrap().get_mut(&conn) {
        p.echoed(seq, Instant::now());
    }
}

/// Whether every one of `conns` can take another picture. One that has gone can.
pub fn has_room<'a>(conns: impl IntoIterator<Item = &'a i32>) -> bool {
    let (mut pacers, now) = (PACERS.lock().unwrap(), Instant::now());
    // No short cut: each must learn that it is being waited for.
    conns.into_iter().fold(true, |room, c| pacers.get_mut(c).map_or(true, |p| p.has_room(now)) && room)
}

pub fn closed(conn: i32) {
    PACERS.lock().unwrap().remove(&conn);
}
