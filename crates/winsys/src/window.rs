//! The app's own window and process, where Windows has to be asked directly: hiding to and
//! showing from the notification area (a hidden window draws no frames, so the window cannot
//! show itself), one instance at a time, and a message box for failures before any window exists.

use std::ffi::OsStr;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, IsWindowVisible, MB_ICONERROR, MB_OK, MessageBoxW, PostMessageW, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    SetForegroundWindow, ShowWindow, WM_CLOSE, WM_ENDSESSION,
};
use windows::core::{PCWSTR, w};

use crate::util::wide;

/// The class winit registers its windows under (its default, which eframe does not change on
/// Windows). Look at it again when winit is updated: with another name [`Window::find`] finds nothing.
const WINDOW_CLASS: PCWSTR = w!("Window Class");

/// A top-level window, by its handle. The value is only an address-sized number: every use
/// goes through Windows, which ignores handles that no longer name a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window(pub isize);

impl Window {
    fn hwnd(self) -> HWND {
        HWND(self.0 as *mut core::ffi::c_void)
    }

    /// Shows the window, restores it if it is minimized, and brings it to the front.
    pub fn show(self) {
        // SAFETY: these calls take a window handle by value and tolerate a stale one.
        unsafe {
            let _ = ShowWindow(self.hwnd(), if IsIconic(self.hwnd()).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(self.hwnd());
        }
    }

    /// Hides the window. It keeps existing; only its taskbar button and its pixels go.
    pub fn hide(self) {
        // SAFETY: the call takes a window handle by value and tolerates a stale one.
        let _ = unsafe { ShowWindow(self.hwnd(), SW_HIDE) };
    }

    /// Minimizes the window to its taskbar button.
    pub fn minimize(self) {
        // SAFETY: the call takes a window handle by value and tolerates a stale one.
        let _ = unsafe { ShowWindow(self.hwnd(), SW_MINIMIZE) };
    }

    /// Asks the window to close, from any thread. A hidden window with [`Window::on_end_request`]
    /// takes that as the request to end the app.
    pub fn close(self) {
        // SAFETY: posting a message takes a window handle by value and tolerates a stale one.
        let _ = unsafe { PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }

    pub fn is_minimized(self) -> bool {
        // SAFETY: the call takes a window handle by value and tolerates a stale one.
        unsafe { IsIconic(self.hwnd()) }.as_bool()
    }

    /// Whether the window is shown; a minimized one counts, it has its taskbar button.
    pub fn is_visible(self) -> bool {
        // SAFETY: the call takes a window handle by value and tolerates a stale one.
        unsafe { IsWindowVisible(self.hwnd()) }.as_bool()
    }

    /// The app's top-level window with this title, hidden ones included. Only windows made by
    /// winit count: Explorer's window for a folder `GooseSplit` can have the same title.
    pub fn find(title: &str) -> Option<Self> {
        let title = wide(OsStr::new(title));
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let found = unsafe { FindWindowW(WINDOW_CLASS, PCWSTR(title.as_ptr())) }.ok()?;
        (!found.is_invalid()).then_some(Self(found.0 as isize))
    }
}

/// The identifier of this module's window subclass.
const END_SUBCLASS: usize = 0x6753;

/// What [`Window::on_end_request`] installed: the callback, kept for the life of the process.
type EndCallback = Box<dyn Fn()>;

impl Window {
    /// Calls `end` on the window's own thread when Windows asks the app to end: the session is
    /// ending (sign-out, shutdown) or the Restart Manager wants the app closed for an installer
    /// (`WM_ENDSESSION`), or the window is asked to close while it is hidden (`WM_CLOSE`, which
    /// is what `taskkill` and the Restart Manager send next).
    ///
    /// A hidden window draws no frames and cannot act on such a request the usual way. And an
    /// app that ignores the Restart Manager gets its helper windows closed one by one, which
    /// leaves it running without its notification-area icon. So `end` should release what the
    /// app holds and exit the process.
    ///
    /// Must be called on the thread that created the window. The callback is never freed.
    pub fn on_end_request(self, end: impl Fn() + 'static) {
        let callback: *mut EndCallback = Box::into_raw(Box::new(Box::new(end)));
        // SAFETY: called on the window's thread (the caller's contract); the procedure matches the
        // expected signature; `callback` stays allocated for the life of the process.
        let installed = unsafe { SetWindowSubclass(self.hwnd(), Some(end_request_proc), END_SUBCLASS, callback as usize) };
        if !installed.as_bool() {
            log::warn!("the window could not be watched for end-of-session requests");
            // SAFETY: the pointer came from `Box::into_raw` above and was not handed to Windows.
            drop(unsafe { Box::from_raw(callback) });
        }
    }
}

unsafe extern "system" fn end_request_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, data: usize) -> LRESULT {
    // SAFETY: a plain query about the window this procedure was called for.
    let hidden = || !unsafe { IsWindowVisible(hwnd) }.as_bool();
    if (message == WM_ENDSESSION && wparam.0 != 0) || (message == WM_CLOSE && hidden()) {
        // SAFETY: `data` is the pointer `on_end_request` registered, which is never freed.
        let callback = unsafe { &*(data as *const EndCallback) };
        callback();
    }
    // SAFETY: forwards the message this procedure was called with to the next procedure in the chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

/// Proof that this is the only running instance. Dropping it lets the next one start.
pub struct SingleInstance(HANDLE);

// SAFETY: a mutex handle is a process-wide value that may be closed from any thread.
unsafe impl Send for SingleInstance {}

impl SingleInstance {
    /// Claims the name for this session. `None`: another instance already has it.
    pub fn claim(name: &str) -> Option<Self> {
        let name = wide(OsStr::new(name));
        // SAFETY: `name` is NUL-terminated and outlives the call. The last-error value is read
        // right after the call that sets it.
        let (handle, exists) = unsafe { (CreateMutexW(None, false, PCWSTR(name.as_ptr())), GetLastError() == ERROR_ALREADY_EXISTS) };
        let handle = handle.ok()?;
        if exists {
            // SAFETY: the handle was just returned to this process and is closed once.
            let _ = unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Self(handle))
    }

    /// Whether an instance has claimed the name. Unlike a claim that is let go at once, asking
    /// cannot make an app that starts at this moment believe that it is the second one.
    pub fn exists(name: &str) -> bool {
        let name = wide(OsStr::new(name));
        // SAFETY: `name` is NUL-terminated and outlives the call.
        match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) } {
            Ok(handle) => {
                // SAFETY: the handle was just returned to this process and is closed once.
                let _ = unsafe { CloseHandle(handle) };
                true
            }
            // Any other failure (no access) is about a mutex that is there.
            Err(error) => error.code() != ERROR_FILE_NOT_FOUND.to_hresult(),
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value and closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A kernel handle that may be used and closed from any thread.
struct SendHandle(HANDLE);

// SAFETY: an event handle is a process-wide value; waiting on it and closing it are thread-safe.
unsafe impl Send for SendHandle {}

/// Calls `then` once, from a thread of its own, when another process sends the signal `name`
/// (see [`send_signal`]). This is how a second start with `--quit` asks the running app to close
/// in an orderly way, which an installer needs before it replaces or removes the app.
pub fn on_signal(name: &str, then: impl FnOnce() + Send + 'static) {
    let wide_name = wide(OsStr::new(name));
    // SAFETY: `wide_name` is NUL-terminated and outlives the call.
    let Ok(event) = (unsafe { CreateEventW(None, true, false, PCWSTR(wide_name.as_ptr())) }) else { return };
    let event = SendHandle(event);
    let spawned = std::thread::Builder::new().name("goosesplit-signal".to_owned()).spawn(move || {
        let event = event;
        // SAFETY: the handle is a valid event owned by this thread until it is closed below.
        let signalled = unsafe { WaitForSingleObject(event.0, INFINITE) } == WAIT_OBJECT_0;
        // SAFETY: the handle is closed exactly once.
        let _ = unsafe { CloseHandle(event.0) };
        if signalled {
            then();
        }
    });
    if let Err(error) = spawned {
        log::warn!("the signal thread could not be started: {error}");
    }
}

/// Sends the signal `name` to a process waiting in [`on_signal`]. `false`: nobody is waiting. That
/// does not mean that no app is running: it listens only from shortly after its start until the
/// first signal (see [`SingleInstance::exists`]).
pub fn send_signal(name: &str) -> bool {
    let name = wide(OsStr::new(name));
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let Ok(event) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) }) else { return false };
    // SAFETY: the handle was just opened with the right to set it, and is closed exactly once.
    unsafe {
        let sent = SetEvent(event).is_ok();
        let _ = CloseHandle(event);
        sent
    }
}

/// Shows an error in a system message box. For failures before the app's window exists.
pub fn error_box(title: &str, text: &str) {
    let (title, text) = (wide(OsStr::new(title)), wide(OsStr::new(text)));
    // SAFETY: both strings are NUL-terminated and outlive the call; no owner window is given.
    let _ = unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), PCWSTR(title.as_ptr()), MB_OK | MB_ICONERROR) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instance_exists_exactly_while_it_is_claimed() {
        let name = format!("goosesplit-test-instance-{}", std::process::id());
        assert!(!SingleInstance::exists(&name));
        let claim = SingleInstance::claim(&name).expect("the first claim");
        assert!(SingleInstance::exists(&name));
        assert!(SingleInstance::claim(&name).is_none());
        drop(claim);
        assert!(!SingleInstance::exists(&name));
    }
}
