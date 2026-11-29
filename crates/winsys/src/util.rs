//! Small helpers shared by the modules: wide strings, COM initialisation, well-known directories.

use std::ffi::{OsStr, OsString};
use std::marker::PhantomData;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::Once;

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

/// `s` as a NUL-terminated UTF-16 string. An interior NUL cuts the string short, which only makes the lookup fail.
pub(crate) fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// The part of `buf` before the first NUL (or all of it).
pub(crate) fn until_nul(buf: &[u16]) -> &[u16] {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    buf.get(..len).unwrap_or(buf)
}

/// The text before the first NUL in `buf`, lossily decoded.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    String::from_utf16_lossy(until_nul(buf))
}

/// The text before the first NUL in `buf` as an `OsString` (keeps unpaired surrogates, as paths may have them).
pub(crate) fn os_from_wide(buf: &[u16]) -> OsString {
    OsString::from_wide(until_nul(buf))
}

/// The Windows directory (`C:\Windows`), asked from the system rather than taken from the environment.
pub(crate) fn windows_dir() -> PathBuf {
    let mut buf = [0u16; 512];
    // SAFETY: the buffer is valid for writes for its whole length, which the wrapper passes along.
    let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    match buf.get(..len) {
        Some(dir) if len > 0 => PathBuf::from(OsString::from_wide(dir)),
        _ => PathBuf::from(r"C:\Windows"),
    }
}

/// `%SystemRoot%\System32`.
pub(crate) fn system32_dir() -> PathBuf {
    windows_dir().join("System32")
}

/// COM initialised on the current thread for as long as the guard lives.
///
/// Declare it before any COM pointer in a function, so that it is dropped after them.
pub(crate) struct ComGuard {
    uninit: bool,
    /// `CoUninitialize` must run on the thread that initialised COM.
    _not_send: PhantomData<*const ()>,
}

impl ComGuard {
    /// Joins the multithreaded apartment; a thread that already is in a single-threaded apartment keeps it.
    pub(crate) fn new() -> Self {
        static KEEP_MTA: Once = Once::new();
        KEEP_MTA.call_once(|| {
            // Keeps the multithreaded apartment alive for the rest of the process, so that objects the `windows` crate
            // caches (WinRT activation factories) stay valid after the last worker thread has left the apartment.
            // SAFETY: no preconditions; the cookie is leaked on purpose.
            let _ = unsafe { CoIncrementMTAUsage() };
        });
        // SAFETY: no preconditions; every successful call (S_OK and S_FALSE) is balanced by `CoUninitialize` in `drop`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // A failure is RPC_E_CHANGED_MODE: the thread is in a single-threaded apartment, COM is usable and not ours to leave.
        Self { uninit: hr.is_ok(), _not_send: PhantomData }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: balances the successful `CoInitializeEx` of `new` on this same thread (the guard is not `Send`).
            unsafe { CoUninitialize() };
        }
    }
}
