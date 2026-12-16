//! The Player's control pipe: `\\.\pipe\mestra-remote-control`, SYSTEM only (SDDL `O:SYD:P(A;;GA;;;SY)`: owner SYSTEM, one ACE,
//! no inheritance, so neither the kiosk user nor an administrator who is not SYSTEM can connect). Each connection sends
//! lines; every line goes through `mestra_host::control` (parsed, answered and tested there).
//! A connection may send at most 64 KiB in total, so a hostile writer cannot grow a line without bound.

use hbb_common::{
    log,
    tokio::{
        self,
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    },
    ResultType,
};
use parity_tokio_ipc::{Connection, Endpoint, Incoming, SecurityAttributes};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

const PATH: &str = r"\\.\pipe\mestra-remote-control";
const MAX_BYTES_PER_CONNECTION: u64 = 64 * 1024;

static LISTENING: AtomicBool = AtomicBool::new(false);

/// Whether the host has its pipe. It has not while another program holds the name.
pub fn listening() -> bool {
    LISTENING.load(SeqCst)
}

/// Start serving. Call once from the `--server` process, after `mestra::init()` succeeded. An error is the first listener not
/// coming up; one that fails later is made again (until it is, the Player can't be heard, and `mestra::watch_sessions` ends the
/// sessions and no login is let in).
pub fn spawn() -> ResultType<()> {
    let mut incoming = listen()?;
    tokio::spawn(async move {
        loop {
            while let Some(conn) = incoming.next().await {
                match conn {
                    Ok(stream) => {
                        tokio::spawn(serve(stream));
                    }
                    Err(e) => {
                        log::warn!("mestra control pipe: {e}");
                        break;
                    }
                }
            }
            LISTENING.store(false, SeqCst);
            drop(incoming); // its name must be free before it is asked for again
            incoming = loop {
                match listen() {
                    Ok(i) => break i,
                    Err(e) => log::error!("mestra control pipe: {e}"),
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            };
        }
    });
    Ok(())
}

fn listen() -> ResultType<Incoming> {
    let mut endpoint = Endpoint::new(PATH.to_owned());
    endpoint.set_security_attributes(SecurityAttributes::from_sddl("O:SYD:P(A;;GA;;;SY)")?);
    let incoming = endpoint.incoming()?;
    LISTENING.store(true, SeqCst);
    Ok(incoming)
}

async fn serve(stream: Connection) {
    let (r, mut w) = tokio::io::split(stream);
    let mut lines = BufReader::new(r.take(MAX_BYTES_PER_CONNECTION)).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if w.write_all(super::answer_control_line(&line).as_bytes()).await.is_err() {
            break;
        }
    }
}
