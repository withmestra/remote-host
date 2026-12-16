// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 Mestra Labs Pty Ltd. See NOTICE.

//! `mfplat.dll`, loaded at run time. Windows N editions (without the Media Feature Pack) and servers without Media Foundation
//! have no `mfplat.dll`, and an import of it would stop the whole host from starting there. Loaded here, its absence is one
//! more reason for "no H.264". Each function has the name and shape of the `windows` crate's wrapper it stands in for.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::{s, w, Error, Interface, Result, GUID, HRESULT, PCSTR};
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaType, IMFSample, MFSTARTUP_FULL, MFT_ENUM_FLAG, MFT_REGISTER_TYPE_INFO, MF_VERSION,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

type Out = *mut *mut c_void;

struct Api {
    startup: unsafe extern "system" fn(u32, u32) -> HRESULT,
    shutdown: unsafe extern "system" fn() -> HRESULT,
    media_type: unsafe extern "system" fn(Out) -> HRESULT,
    memory_buffer: unsafe extern "system" fn(u32, Out) -> HRESULT,
    sample: unsafe extern "system" fn(Out) -> HRESULT,
    enum_ex: unsafe extern "system" fn(GUID, u32, *const MFT_REGISTER_TYPE_INFO, *const MFT_REGISTER_TYPE_INFO, Out, *mut u32) -> HRESULT,
    device_manager: unsafe extern "system" fn(*mut u32, Out) -> HRESULT,
}

static API: OnceLock<Result<Api>> = OnceLock::new();

/// The DLL stays loaded for the life of the process.
fn api() -> Result<&'static Api> {
    API.get_or_init(|| unsafe { load() }).as_ref().map_err(Clone::clone)
}

unsafe fn load() -> Result<Api> {
    let dll = LoadLibraryExW(w!("mfplat.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
    let find = |name: PCSTR| GetProcAddress(dll, name).ok_or_else(Error::from_win32);
    // SAFETY: the signatures are those in the `windows` crate's metadata for the same exports.
    Ok(Api {
        startup: std::mem::transmute(find(s!("MFStartup"))?),
        shutdown: std::mem::transmute(find(s!("MFShutdown"))?),
        media_type: std::mem::transmute(find(s!("MFCreateMediaType"))?),
        memory_buffer: std::mem::transmute(find(s!("MFCreateMemoryBuffer"))?),
        sample: std::mem::transmute(find(s!("MFCreateSample"))?),
        enum_ex: std::mem::transmute(find(s!("MFTEnumEx"))?),
        device_manager: std::mem::transmute(find(s!("MFCreateDXGIDeviceManager"))?),
    })
}

unsafe fn object<T: Interface>(call: impl FnOnce(Out) -> HRESULT) -> Result<T> {
    let mut p: *mut c_void = std::ptr::null_mut();
    call(&mut p).ok()?;
    if p.is_null() {
        return Err(E_POINTER.into());
    }
    Ok(T::from_raw(p))
}

pub unsafe fn MFStartup() -> Result<()> {
    (api()?.startup)(MF_VERSION, MFSTARTUP_FULL).ok()
}

pub unsafe fn MFShutdown() -> Result<()> {
    (api()?.shutdown)().ok()
}

pub unsafe fn MFCreateMediaType() -> Result<IMFMediaType> {
    let f = api()?.media_type;
    object(|p| f(p))
}

pub unsafe fn MFCreateMemoryBuffer(len: u32) -> Result<IMFMediaBuffer> {
    let f = api()?.memory_buffer;
    object(|p| f(len, p))
}

pub unsafe fn MFCreateSample() -> Result<IMFSample> {
    let f = api()?.sample;
    object(|p| f(p))
}

/// The array in `list` is the caller's to free with `CoTaskMemFree`.
pub unsafe fn MFTEnumEx(category: GUID, flags: MFT_ENUM_FLAG, output: &MFT_REGISTER_TYPE_INFO, list: *mut *mut Option<IMFActivate>, n: *mut u32) -> Result<()> {
    (api()?.enum_ex)(category, flags.0 as u32, std::ptr::null(), output, list as Out, n).ok()
}

pub unsafe fn MFCreateDXGIDeviceManager(token: *mut u32) -> Result<IMFDXGIDeviceManager> {
    let f = api()?.device_manager;
    object(|p| f(token, p))
}
