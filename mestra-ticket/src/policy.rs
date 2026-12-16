//! What a ticket's permissions let a session do, enforced by the host itself.
//!
//! * view = the picture, no input at all.
//! * control = view plus keyboard and mouse. Clipboard and files are on only when a version 2 ticket sets the flag (and then
//!   only with control). Audio, camera, restart, recording, block input, privacy mode, printer and tunnel are always off.
//! * shell = Mestra's own channel through the standby, never RustDesk's terminal. A shell ticket opens no RustDesk session.
//!
//! The result is expressed as the 2-bits-per-permission value RustDesk's `ControlPermissions.permissions` already uses
//! (`src/common.rs get_control_permission`: 1 disabled, 2 enabled, 0 not set), always explicit so that no permission falls
//! through to a local option.

use crate::ticket::{Flags, Perms};

/// What the viewer's `LoginRequest.union` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SessionKind {
    /// No union set: the remote desktop.
    Desktop,
    FileTransfer,
    PortForward,
    ViewCamera,
    Terminal,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SessionPolicy {
    pub keyboard: bool,
    pub clipboard: bool,
    pub file: bool,
    pub audio: bool,
    pub camera: bool,
    pub terminal: bool,
    pub tunnel: bool,
    pub restart: bool,
    pub recording: bool,
    pub block_input: bool,
    pub privacy_mode: bool,
    pub remote_printer: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Denied {
    /// The ticket does not carry the permission the session needs (a shell ticket asking for a desktop, a ticket with no view bit).
    NotPermitted,
    /// RustDesk channels the fork never serves: file transfer, port forward, camera, RustDesk terminal.
    KindDisabled,
}

/// The session `kind` may have under `perms`, or why not.
pub fn policy_for(perms: Perms, flags: Flags, kind: SessionKind) -> Result<SessionPolicy, Denied> {
    let none = SessionPolicy {
        keyboard: false,
        clipboard: false,
        file: false,
        audio: false,
        camera: false,
        terminal: false,
        tunnel: false,
        restart: false,
        recording: false,
        block_input: false,
        privacy_mode: false,
        remote_printer: false,
    };
    match kind {
        SessionKind::Desktop => {}
        // A file-transfer connection is served only when the ticket asked for files (the ticket parser already requires control).
        SessionKind::FileTransfer if flags.has(Flags::FILE) && perms.has(Perms::CONTROL) => {
            return Ok(SessionPolicy { file: true, ..none });
        }
        _ => return Err(Denied::KindDisabled),
    }
    if !perms.has(Perms::VIEW) {
        return Err(Denied::NotPermitted);
    }
    Ok(SessionPolicy {
        keyboard: perms.has(Perms::CONTROL),
        clipboard: flags.has(Flags::CLIPBOARD),
        file: flags.has(Flags::FILE),
        audio: false,
        camera: false,
        terminal: false,
        tunnel: false,
        restart: false,
        recording: false,
        block_input: false,
        privacy_mode: false,
        remote_printer: false,
    })
}

/// Index of each permission in `rendezvous.proto ControlPermissions.Permission`.
mod idx {
    pub const KEYBOARD: u32 = 0;
    pub const REMOTE_PRINTER: u32 = 1;
    pub const CLIPBOARD: u32 = 2;
    pub const FILE: u32 = 3;
    pub const AUDIO: u32 = 4;
    pub const CAMERA: u32 = 5;
    pub const TERMINAL: u32 = 6;
    pub const TUNNEL: u32 = 7;
    pub const RESTART: u32 = 8;
    pub const RECORDING: u32 = 9;
    pub const BLOCK_INPUT: u32 = 10;
    pub const REMOTE_MODIFY: u32 = 11;
    pub const PRIVACY_MODE: u32 = 12;
    pub const USB: u32 = 13;
}

/// `ControlPermissions.permissions` for a policy. `remote_modify` (changing the host's settings from the viewer) and `usb`
/// are never enabled.
pub fn control_permission_bits(p: &SessionPolicy) -> u64 {
    let mut v = 0u64;
    let mut set = |i: u32, on: bool| v |= (if on { 2u64 } else { 1u64 }) << (i * 2);
    set(idx::KEYBOARD, p.keyboard);
    set(idx::REMOTE_PRINTER, p.remote_printer);
    set(idx::CLIPBOARD, p.clipboard);
    set(idx::FILE, p.file);
    set(idx::AUDIO, p.audio);
    set(idx::CAMERA, p.camera);
    set(idx::TERMINAL, p.terminal);
    set(idx::TUNNEL, p.tunnel);
    set(idx::RESTART, p.restart);
    set(idx::RECORDING, p.recording);
    set(idx::BLOCK_INPUT, p.block_input);
    set(idx::REMOTE_MODIFY, false);
    set(idx::PRIVACY_MODE, p.privacy_mode);
    set(idx::USB, false);
    v
}
