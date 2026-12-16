//! END, END_ALL and HOLD must not wait for a slow viewer. A connection that is in the middle of a write does not hear the signal until the
//! write is done, up to 12 s on a link that has stopped; this makes it give the write up.
use super::signal;
use hbb_common::tokio::{self, sync::watch};
use std::time::Duration;

/// Time for the reason to reach a viewer that is keeping up.
const GRACE: Duration = Duration::from_millis(250);

/// Turns true shortly after `conn` was told to end. Give it to the connection's stream (`Stream::give_up_when`).
pub fn of(conn: i32) -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    let mut end = signal::signal_receiver();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tx.closed() => return, // the connection is gone
                _ = end.recv() => if signal::closed(conn).is_some() { break },
            }
        }
        tokio::time::sleep(GRACE).await;
        let _ = tx.send(true);
    });
    rx
}
