//! Mestra-corrected time. A screen's own clock can be wrong (no RTC battery, no NTP). The Player already tracks
//! the server's clock (`player/core/client.go`: `Client.ServerClock()` returns the server's time less the device's, read
//! from the `X-Mestra-Time` header of each heartbeat, good to RTT/2) and hands that offset to the host.

use std::time::{SystemTime, UNIX_EPOCH};

/// The device's own clock, Unix seconds. The only place the system time is read.
pub fn system_unix() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// Server time less device time, as last reported by the Player, and how long ago (the host measures that with a
/// monotonic clock, so a step of the device clock does not age or rejuvenate it).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Offset {
    pub secs: i64,
    pub age_secs: u64,
}

/// The time to judge a ticket by. With a recent offset it is the Mestra time, so a wrong device clock does not matter;
/// without one (Player down, never heard from Mestra) it is the device time and the caller should use the wide skew.
/// Returns the time and the skew (seconds) to allow around it.
pub fn judged_now(system: i64, offset: Option<Offset>, max_offset_age: u64) -> (i64, i64) {
    const SKEW_WITH_OFFSET: i64 = 15;
    const SKEW_WITHOUT: i64 = 120;
    match offset {
        Some(o) if o.age_secs <= max_offset_age => (system + o.secs, SKEW_WITH_OFFSET),
        _ => (system, SKEW_WITHOUT),
    }
}
