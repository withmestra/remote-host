// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! The probe's process, from both sides: [`main`] is all that `mestra-remote.exe --check-h264` does, [`probe`] is how the host
//! runs it. The driver in there may crash, or hang in any call, the exit path included; whatever it does, the host gets a
//! [`Report`] in bounded time, nothing is left running and nothing appears on the screen.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::probe::Report;

/// The argument that makes the host's exe run the probe, print its one line and exit. A second argument may follow: `software`
/// measures Microsoft's software encoder, which the host never uses; `fail`, `hang` and `crash` misbehave on purpose; and
/// `host`, optionally with one of those after it, does what the host does: starts the check as a child and judges it.
pub const CHECK_ARG: &str = "--check-h264";

/// The check ends itself after this, for when a person runs it.
#[cfg(windows)]
const SELF_LIMIT: Duration = Duration::from_secs(20);
/// The host ends it after this. Longer, so that a check that can still end itself does.
const HOST_LIMIT: Duration = Duration::from_secs(25);
/// `hang` outlives both, so that it tests [`HOST_LIMIT`], but does not stay for ever when run by hand.
#[cfg(windows)]
const HANG_LIMIT: Duration = Duration::from_secs(60);

#[cfg(windows)]
const NOT_HARDENED: &str = "the DLL search could not be restricted";

/// From now on this process crashes, and fails to load things, without an error box: the screen it runs on is showing the Player, and
/// a box would also keep the dead process there, so that the service does not start another. For the host as well as the probe.
#[cfg(windows)]
pub fn no_dialogs() {
    win::no_dialogs()
}

/// Whether [`no_dialogs`] holds, for the log.
#[cfg(windows)]
pub fn dialogs_are_off() -> bool {
    win::dialogs_are_off()
}

/// Ends this process at once, without DLL exit code, which is where a wedged driver would hang it.
#[cfg(windows)]
pub fn end(code: u32) -> ! {
    win::end(code)
}

fn failure(text: String) -> Report {
    Report { text, ..Default::default() }
}

/// Runs the check in a child process, in this same session and with this same token. Blocks for [`HOST_LIMIT`] and a few seconds
/// at most. `args` follow [`CHECK_ARG`].
pub fn probe(args: &[String]) -> Report {
    let start = || {
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg(CHECK_ARG).args(args);
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut cmd, windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
        spawn(&mut cmd)
    };
    match start() {
        Ok(mut child) => {
            // Ends the child if this process goes first, and anything the child started whichever way it ends.
            #[cfg(windows)]
            let _job = win::Job::holding(&child);
            judge(&mut child, HOST_LIMIT)
        }
        Err(e) => failure(format!("the check did not start: {e}")),
    }
}

fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
}

/// What the child says, if it says it and ends within `limit`; otherwise it is killed and has failed, whatever it said.
fn judge(child: &mut Child, limit: Duration) -> Report {
    let mut pipe = child.stdout.take().expect("stdout is piped");
    let (tx, rx) = mpsc::channel();
    // Its own thread, left behind if the pipe never closes.
    std::thread::spawn(move || {
        let mut out = Vec::new();
        pipe.read_to_end(&mut out).ok();
        tx.send(out).ok();
    });
    let said = rx.recv_timeout(limit).ok();
    let status = said.is_some().then(|| ended(child)).flatten();
    let (Some(said), Some(status)) = (said, status) else {
        child.kill().ok();
        let gone = if ended(child).is_some() { "stopped" } else { "it could not be stopped" };
        return failure(format!("the check did not end within {} s; {gone}", limit.as_secs()));
    };
    match Report::parse(&String::from_utf8_lossy(&said)) {
        // Only a clean exit counts: a driver that crashes on the way out would crash the host too.
        Some(report) if status.success() || !report.ok => report,
        Some(report) => failure(format!("the check passed, then ended badly ({status}): {}", report.text)),
        None => failure(format!("the check ended without a result ({status})")),
    }
}

/// Waits a moment for a process that is ending. Not `wait`: one stuck inside a driver may never go, even when killed.
fn ended(child: &mut Child) -> Option<ExitStatus> {
    for _ in 0..200 {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// All of `--check-h264`. `args` follow it; `harden` restricts where DLLs are loaded from, exactly as the host does for itself,
/// and says whether it could.
#[cfg(windows)]
pub fn main(args: &[String], harden: fn() -> bool) -> ! {
    use crate::{config::Backend, probe::run_windows};
    let mode = args.first().map(String::as_str);
    if mode == Some("host") {
        // Before `no_dialogs`, which the child would inherit: the host does not set it, so the child must do so itself.
        finish(if harden() { probe(&args[1..]) } else { failure(NOT_HARDENED.into()) });
    }
    win::no_dialogs();
    if !harden() {
        finish(failure(NOT_HARDENED.into()));
    }
    // A hung driver must not leave this process behind.
    let limit = if mode == Some("hang") { HANG_LIMIT } else { SELF_LIMIT };
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        win::end(2);
    });
    finish(match mode {
        None => run_windows(Backend::HardwareOnly),
        Some("software") => run_windows(Backend::SoftwareOnly),
        Some("fail") => failure("failed on purpose".into()),
        Some("hang") => loop {
            std::thread::park();
        },
        Some("crash") => win::crash(),
        Some(other) => failure(format!("unknown check: {other}")),
    })
}

#[cfg(windows)]
fn finish(report: Report) -> ! {
    use std::io::Write;
    println!("{}", report.to_line());
    std::io::stdout().flush().ok();
    win::end(!report.ok as u32)
}

#[cfg(windows)]
mod win {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Diagnostics::Debug::{GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX};
    use windows::Win32::System::ErrorReporting::{WerSetFlags, WER_FAULT_REPORTING, WER_FAULT_REPORTING_NO_UI};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

    pub fn no_dialogs() {
        // SAFETY: both only set flags of this process.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
            WerSetFlags(WER_FAULT_REPORTING(WER_FAULT_REPORTING_NO_UI)).ok();
        }
    }

    pub fn dialogs_are_off() -> bool {
        // SAFETY: only reads.
        let mode = unsafe { GetErrorMode() };
        mode & SEM_NOGPFAULTERRORBOX.0 != 0
    }

    /// Ends this process without running any DLL's exit code, which is where a wedged driver would hang it again.
    pub fn end(code: u32) -> ! {
        // SAFETY: the pseudo-handle of this process is always valid.
        unsafe { TerminateProcess(GetCurrentProcess(), code).ok() };
        std::process::abort() // not reached
    }

    /// An access violation, as a driver would make one.
    pub fn crash() -> ! {
        // SAFETY: none; faulting is the point. The address is aligned and never mapped.
        unsafe { (16 as *mut u32).write_volatile(0) };
        std::process::abort() // not reached
    }

    /// A job of its own that ends with this value.
    pub struct Job(HANDLE);

    impl Job {
        /// `None` is no reason not to go on: the child is also killed by its handle.
        pub fn holding(child: &Child) -> Option<Self> {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `info` is the structure this information class takes; both handles are open for the calls.
            unsafe {
                let job = Self(CreateJobObjectW(None, PCWSTR::null()).ok()?);
                let size = std::mem::size_of_val(&info) as u32;
                SetInformationJobObject(job.0, JobObjectExtendedLimitInformation, &info as *const _ as _, size).ok()?;
                AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle() as _)).ok()?;
                Some(job)
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: our handle, closed once.
            unsafe { CloseHandle(self.0).ok() };
        }
    }
}

// The children are `sh`. The limits are either never reached or always, whatever the machine's speed.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    const NEVER: Duration = Duration::from_secs(3600);
    const PASS: &str = "echo 'h264 ok=1 d3d=0 bitrate=1 first_ms=9 frame_ms=3 text=Fake'";

    fn sh(script: &str, limit: Duration) -> (Report, Child) {
        let mut child = spawn(Command::new("sh").arg("-c").arg(script)).unwrap();
        (judge(&mut child, limit), child)
    }

    #[test]
    fn a_check_that_ends_is_believed() {
        let (r, _) = sh(PASS, NEVER);
        assert!(r.ok && r.frame_ms == 3 && r.text == "Fake");
        let (r, _) = sh("echo 'h264 ok=0 text=no encoder'; exit 1", NEVER);
        assert!(!r.ok && r.text == "no encoder");
    }

    #[test]
    fn a_hung_check_is_killed_and_has_failed() {
        // The second says it passed and then hangs, as a driver does that wedges while being closed.
        for script in ["exec sleep 100000", &format!("{PASS}; exec sleep 100000"), &format!("{PASS}; exec sleep 100000 >&-")] {
            let (r, mut child) = sh(script, Duration::from_millis(50));
            assert!(!r.ok && r.text.starts_with("the check did not end"), "{r:?}");
            assert_eq!(child.wait().unwrap().signal(), Some(9));
        }
    }

    #[test]
    fn a_crashed_check_has_failed_even_after_passing() {
        let (r, _) = sh("kill -SEGV $$", NEVER);
        assert!(!r.ok && r.text.contains("without a result"), "{r:?}");
        let (r, _) = sh(&format!("{PASS}; kill -SEGV $$"), NEVER);
        assert!(!r.ok && r.text.contains("ended badly"), "{r:?}");
    }
}
