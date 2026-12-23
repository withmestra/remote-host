// SPDX-License-Identifier: AGPL-3.0-only
//! The Player's control socket: the Linux twin of the Windows host's `\\.\pipe\mestra-remote-control`. One command per line, answered
//! `ok` or `err` (the protocol is `mestra_host::control`, and `testdata/control_vectors.txt` there pins it). The socket is a Unix socket
//! whose file only its owner can open, and every connection is checked again by the kernel's own record of who is on the other end:
//! only the uid the Player runs as (or root) is heard. A connection may send 64 KiB in all, so a hostile writer cannot grow a line
//! without bound.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Connections served at once.
pub const MAX_CONNECTIONS: usize = 16;
pub const MAX_BYTES_PER_CONNECTION: u64 = 64 * 1024;

/// The user id on the other end of the socket, as the kernel knows it.
#[cfg(target_os = "linux")]
pub fn peer_uid(s: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for the call, and `len` is the size of `cred`.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) };
    (r == 0).then_some(cred.uid)
}

#[cfg(not(target_os = "linux"))]
pub fn peer_uid(s: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (u32::MAX, u32::MAX);
    // SAFETY: both out-pointers are valid for the call.
    let r = unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) };
    (r == 0).then_some(uid)
}

/// Whether a caller with this uid is the Player (or root).
pub fn allowed(peer: Option<u32>, player_uid: u32) -> bool {
    matches!(peer, Some(u) if u == player_uid || u == 0)
}

fn serve_one(stream: UnixStream, player_uid: u32, handle: &(dyn Fn(&str) -> String + Sync)) {
    if !allowed(peer_uid(&stream), player_uid) {
        return;
    }
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let mut w = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    let mut lines = BufReader::new(stream.take(MAX_BYTES_PER_CONNECTION)).lines();
    while let Some(Ok(line)) = lines.next() {
        if w.write_all(handle(&line).as_bytes()).is_err() {
            break;
        }
    }
}

/// Listens at `path` until `stop`. The file is mode 0600, the host's own, unless `group` is given: then it is that group's too (0660, the
/// group set here, which the host's user must be a member of), so the Player's user, who is in the group, can open it; the kernel's record
/// of who connects ([`allowed`]) is what lets one in either way. `handle` is given each line and returns the whole answer.
pub fn listen(path: &Path, player_uid: u32, group: Option<u32>, stop: Arc<AtomicBool>, handle: Arc<dyn Fn(&str) -> String + Send + Sync>) -> std::io::Result<std::thread::JoinHandle<()>> {
    let _ = std::fs::remove_file(path);
    let l = UnixListener::bind(path)?;
    // Closed to everyone until the group is set: the file is made with the process's umask, which is not ours to trust.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    if let Some(gid) = group {
        std::os::unix::fs::chown(path, None, Some(gid))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
    }
    l.set_nonblocking(true)?;
    let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Ok(std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            match l.accept() {
                Ok((s, _)) => {
                    let _ = s.set_nonblocking(false);
                    // The Player dials once a round: more than this many at once is not it.
                    if open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                        continue;
                    }
                    open.fetch_add(1, Ordering::SeqCst);
                    let (h, n) = (handle.clone(), open.clone());
                    std::thread::spawn(move || {
                        serve_one(s, player_uid, &*h);
                        n.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    eprintln!("mestra remote: control socket: {e}");
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid() -> u32 {
        // SAFETY: getuid cannot fail and takes nothing.
        unsafe { libc::getuid() }
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mestra-ctl-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_the_player_and_root_are_heard() {
        assert!(allowed(Some(951), 951));
        assert!(allowed(Some(0), 951));
        assert!(!allowed(Some(952), 951));
        assert!(!allowed(None, 951));
    }

    #[test]
    fn a_line_is_answered_and_a_stranger_gets_nothing() {
        let d = dir("answers");
        let stop = Arc::new(AtomicBool::new(false));
        let echo: Arc<dyn Fn(&str) -> String + Send + Sync> = Arc::new(|l| format!("got {l}\nok\n"));
        let path = d.join("ctl.sock");
        let t = listen(&path, uid(), None, stop.clone(), echo.clone()).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let mut s = UnixStream::connect(&path).unwrap();
        s.write_all(b"STATUS\n").unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        let (mut a, mut b) = (String::new(), String::new());
        r.read_line(&mut a).unwrap();
        r.read_line(&mut b).unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("got STATUS\n", "ok\n"));
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();

        // The same socket, but the Player is a different user: the connection is closed without a word.
        let stop = Arc::new(AtomicBool::new(false));
        let path2 = d.join("other.sock");
        let t = listen(&path2, uid() + 1000, None, stop.clone(), echo).unwrap();
        if uid() != 0 {
            let mut s = UnixStream::connect(&path2).unwrap();
            let _ = s.write_all(b"STATUS\n");
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            assert_eq!(out, "");
        }
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_connection_may_send_only_so_much() {
        let d = dir("cap");
        let stop = Arc::new(AtomicBool::new(false));
        let counted: Arc<dyn Fn(&str) -> String + Send + Sync> = Arc::new(|_| "ok\n".into());
        let path = d.join("ctl.sock");
        let t = listen(&path, uid(), None, stop.clone(), counted).unwrap();
        let mut s = UnixStream::connect(&path).unwrap();
        let line = format!("{}\n", "x".repeat(1023));
        for _ in 0..65 {
            let _ = s.write_all(line.as_bytes());
        }
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        let answered = out.matches("ok\n").count();
        assert!((63..=64).contains(&answered), "{answered} answers: the cap stops the 65th line");
        stop.store(true, Ordering::SeqCst);
        t.join().unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }
}
