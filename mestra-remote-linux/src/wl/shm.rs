// SPDX-License-Identifier: AGPL-3.0-only
//! A shared-memory file the compositor and this program both see: made with `memfd_create`, mapped read-write.

use rustix::fs::{ftruncate, memfd_create, MemfdFlags};
use rustix::mm::{mmap, munmap, MapFlags, ProtFlags};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

pub struct Shm {
    fd: OwnedFd,
    ptr: *mut u8,
    len: usize,
}

// SAFETY: the mapping is private to this struct, and nothing else holds the pointer.
unsafe impl Send for Shm {}

impl Shm {
    pub fn new(len: usize) -> Result<Self, String> {
        let fd = memfd_create("mestra-remote", MemfdFlags::CLOEXEC).map_err(|e| format!("memfd: {e}"))?;
        ftruncate(&fd, len as u64).map_err(|e| format!("memfd size: {e}"))?;
        // SAFETY: a fresh shared mapping of the whole file, which is `len` bytes long; the kernel picks the address.
        let ptr = unsafe { mmap(std::ptr::null_mut(), len, ProtFlags::READ | ProtFlags::WRITE, MapFlags::SHARED, &fd, 0) }.map_err(|e| format!("mmap: {e}"))?;
        Ok(Self { fd, ptr: ptr.cast(), len })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// What is in the mapping. The compositor writes it, so a reader must only look once it has said it is done.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: `ptr` maps `len` bytes for as long as `self` lives.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, and `&mut self` is the only way in from this side.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for Shm {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `len` are what `mmap` returned and was asked for, and nothing uses them after this.
        unsafe {
            let _ = munmap(self.ptr.cast(), self.len);
        }
    }
}
