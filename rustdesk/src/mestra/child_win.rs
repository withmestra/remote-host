//! The banner's process: this executable again, as the signed-in user, with a pipe each way. What it shows goes down its pipe, never on a
//! command line, which every user of the PC can read and which has a length limit. The pipes have no name, so nobody else can open them.
//!
//! Windows ends the process with the host, however the host ends: it is in a job that only the host holds and that is closed with it.

use hbb_common::{bail, log, ResultType};
use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Mutex, OnceLock};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, WAIT_TIMEOUT};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows::Win32::System::Threading::*;

/// Room in a pipe for many of the longest texts, so that writing to a process that has stopped reading doesn't wait.
const PIPE_SIZE: u32 = 64 * 1024;

/// The banners this host has started, kept in `notice-pids` in the state folder for the standby ([`mestra_host::pids`]).
static BANNERS: Mutex<Option<mestra_host::pids::Banners>> = Mutex::new(None);

/// Changes the list and writes it whole, under the lock, so that two writers do not cross.
fn publish(change: impl FnOnce(&mut mestra_host::pids::Banners)) {
    let mut list = BANNERS.lock().unwrap();
    let banners = list.get_or_insert_with(Default::default);
    change(banners);
    let dir = super::state_dir();
    if let Err(e) = mestra_host::pids::write_atomic_retried(&dir, mestra_host::pids::FILE, &banners.render()) {
        log::warn!("mestra notice: the list of banners could not be written: {e}");
    }
}

/// When the process was created, as a FILETIME in one number: with its id it says which process it is, whoever has the id later.
fn created(process: HANDLE) -> u64 {
    let (mut made, mut a, mut b, mut c) = (Default::default(), Default::default(), Default::default(), Default::default());
    // SAFETY: the handle is open and the four are ours.
    unsafe {
        let _ = GetProcessTimes(process, &mut made, &mut a, &mut b, &mut c);
    }
    (u64::from(made.dwHighDateTime) << 32) | u64::from(made.dwLowDateTime)
}

/// Ended by its own handle when dropped.
pub struct Child {
    process: OwnedHandle,
    input: Mutex<File>,
    output: File,
}

fn raw(h: &impl AsRawHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

impl Drop for Child {
    fn drop(&mut self) {
        let pid = self.id();
        publish(|b| b.remove(pid));
        // SAFETY: the handle is ours and open until after this call.
        if let Err(e) = unsafe { TerminateProcess(raw(&self.process), 0) } {
            if !self.has_exited() {
                log::warn!("mestra notice: could not end the banner: {e}");
            }
        }
    }
}

impl Child {
    pub fn id(&self) -> u32 {
        // SAFETY: the handle is open.
        unsafe { GetProcessId(raw(&self.process)) }
    }

    pub fn has_exited(&self) -> bool {
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(raw(&self.process), 0) != WAIT_TIMEOUT }
    }

    /// One line for the process to read.
    pub fn write(&self, line: &str) -> bool {
        self.input.lock().unwrap().write_all(format!("{line}\n").as_bytes()).is_ok()
    }

    /// Whether the process has written anything. Never waits.
    pub fn has_written(&self) -> bool {
        let mut n = 0u32;
        // SAFETY: the handle is open and `n` outlives the call.
        unsafe { PeekNamedPipe(raw(&self.output), None, 0, None, Some(&mut n), None).is_ok() && n > 0 }
    }
}

/// The job that ends its processes when this process is gone.
fn job() -> ResultType<HANDLE> {
    static JOB: OnceLock<Option<OwnedHandle>> = OnceLock::new();
    let made = JOB.get_or_init(|| {
        // SAFETY: the new handle is owned here (and never closed: that is the point), and the limits outlive the call.
        unsafe {
            let h = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null()).ok()?.0);
            let mut l = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            l.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = std::mem::size_of_val(&l) as u32;
            SetInformationJobObject(raw(&h), JobObjectExtendedLimitInformation, &l as *const _ as *const c_void, size).ok()?;
            Some(h)
        }
    });
    match made {
        Some(h) => Ok(raw(h)),
        None => bail!("no job"),
    }
}

/// A pipe: the end to read and the end to write. Neither can be inherited.
fn pipe() -> ResultType<(OwnedHandle, OwnedHandle)> {
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    // SAFETY: both are new handles nobody else owns.
    unsafe {
        CreatePipe(&mut r, &mut w, None, PIPE_SIZE)?;
        Ok((OwnedHandle::from_raw_handle(r.0), OwnedHandle::from_raw_handle(w.0)))
    }
}

/// Starts this executable with one argument as the user of our own session, reading from and writing to us.
pub fn start(arg: &str) -> ResultType<Child> {
    let job = job()?;
    let token = crate::platform::windows::session_user_token()?;
    let exe: Vec<u16> = std::env::current_exe()?.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut cmd: Vec<u16> = vec![u16::from(b'"')];
    cmd.extend(&exe[..exe.len() - 1]);
    cmd.extend(format!("\" {arg}").encode_utf16().chain(Some(0)));
    let (its_in, input) = pipe()?;
    let (output, its_out) = pipe()?;
    let theirs = [raw(&its_in), raw(&its_out)];
    // SAFETY: every buffer and handle passed outlives the calls; what the calls make is owned or released here.
    unsafe {
        for h in theirs {
            SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)?;
        }
        // Only these two handles are passed on: the host has others a user must never get.
        let mut size = 0;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut room = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(room.as_mut_ptr() as *mut c_void);
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
        let mut si = STARTUPINFOEXW { lpAttributeList: list, ..Default::default() };
        si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.lpDesktop = PWSTR(desktop.as_mut_ptr());
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        (si.StartupInfo.hStdInput, si.StartupInfo.hStdOutput) = (theirs[0], theirs[1]);
        let mut pi = PROCESS_INFORMATION::default();
        let mut env: *mut c_void = std::ptr::null_mut();
        let _ = CreateEnvironmentBlock(&mut env, Some(raw(&token)), false);
        let made = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(theirs.as_ptr() as *const c_void),
            std::mem::size_of_val(&theirs),
            None,
            None,
        )
        .and_then(|_| {
            CreateProcessAsUserW(
                Some(raw(&token)),
                PCWSTR(exe.as_ptr()),
                Some(PWSTR(cmd.as_mut_ptr())),
                None,
                None,
                true,
                // Suspended until it is in the job, so there is no moment when it could outlive the host.
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT,
                (!env.is_null()).then_some(env as *const c_void),
                PCWSTR::null(),
                &si.StartupInfo,
                &mut pi,
            )
        });
        DeleteProcThreadAttributeList(list);
        if !env.is_null() {
            let _ = DestroyEnvironmentBlock(env);
        }
        made?;
        let thread = OwnedHandle::from_raw_handle(pi.hThread.0);
        let child = Child {
            process: OwnedHandle::from_raw_handle(pi.hProcess.0),
            input: Mutex::new(File::from(input)),
            output: File::from(output),
        };
        AssignProcessToJobObject(job, raw(&child.process))?;
        if ResumeThread(raw(&thread)) == u32::MAX {
            bail!("not resumed: {}", std::io::Error::last_os_error());
        }
        let (pid, made) = (child.id(), created(raw(&child.process)));
        publish(|b| b.add(pid, made));
        Ok(child)
    }
}

/// Ends what an earlier host left running with this argument. A host in a job of its own leaves nothing; this is for one from before that.
pub fn clear_old(arg: &str) {
    publish(|b| b.clear()); // what an earlier host listed is not a banner of this one
    let Ok(me) = std::env::current_exe() else {
        return;
    };
    let name = me.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for pid in crate::platform::get_pids_of_process_with_first_arg(&name, arg) {
        // SAFETY: the handle is owned here; the path is asked of it, so it is the process that is ended, whatever its id is used for later.
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, pid.as_u32()) else {
                continue;
            };
            let h = OwnedHandle::from_raw_handle(h.0);
            let mut buf = vec![0u16; 32768];
            let mut len = buf.len() as u32;
            if QueryFullProcessImageNameW(raw(&h), PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_err() {
                continue;
            }
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            if path.to_lowercase() == me.to_string_lossy().to_lowercase() && TerminateProcess(raw(&h), 0).is_ok() {
                log::warn!("mestra notice: ended a banner an earlier host left");
            }
        }
    }
}
