//! Small Win32 helpers shared by the modules.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken, SetEvent, WaitForSingleObject};
use windows::core::PCWSTR;

/// `text` as a NUL-terminated UTF-16 string.
pub(crate) fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// A kernel handle that is closed when dropped.
pub(crate) struct Handle(pub(crate) HANDLE);

// SAFETY: a kernel handle is a process-wide value; the objects used here (events, processes,
// tokens) may be used from any thread.
unsafe impl Send for Handle {}
// SAFETY: as above; every use goes through thread-safe Win32 calls.
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the handle is owned by this value and is closed exactly once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// An unnamed event object.
pub(crate) fn event(manual_reset: bool) -> io::Result<Handle> {
    // SAFETY: no pointers are passed besides the null name.
    let handle = unsafe { CreateEventW(None, manual_reset, false, PCWSTR::null()) }.map_err(io::Error::from)?;
    Ok(Handle(handle))
}

pub(crate) fn signal(event: &Handle) {
    // SAFETY: `event` owns a valid event handle.
    let _ = unsafe { SetEvent(event.0) };
}

/// Waits up to `milliseconds` for `event`; `true` when it was signalled.
pub(crate) fn wait(event: &Handle, milliseconds: u32) -> bool {
    // SAFETY: `event` owns a valid event handle.
    unsafe { WaitForSingleObject(event.0, milliseconds) == WAIT_OBJECT_0 }
}

pub(crate) fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: `token` is a valid out pointer; the pseudo handle of the current process needs no closing.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let token = Handle(token);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    let size = size_of::<TOKEN_ELEVATION>() as u32;
    // SAFETY: the buffer is a TOKEN_ELEVATION of exactly `size` bytes and `returned` is a valid out pointer.
    let ok = unsafe { GetTokenInformation(token.0, TokenElevation, Some((&raw mut elevation).cast()), size, &mut returned) };
    ok.is_ok() && elevation.TokenIsElevated != 0
}
