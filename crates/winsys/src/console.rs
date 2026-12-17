//! Ending a console program in an orderly way.

use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows::core::BOOL;

/// How long the console's closing is held up. Windows ends the process after about five seconds
/// whatever the handler does, and as soon as the handler returns.
const CLOSING_WAIT: Duration = Duration::from_secs(10);

static CALLBACK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Calls `then` when the user presses Ctrl+C or Ctrl+Break, closes the console window, signs out
/// or shuts Windows down. The program should then finish what it is doing and return from `main`.
/// Once per process; `false` when that could not be arranged.
pub fn on_interrupt(then: impl Fn() + Send + Sync + 'static) -> bool {
    if CALLBACK.set(Box::new(then)).is_err() {
        return false;
    }
    // SAFETY: `interrupted` matches the expected signature and lives as long as the process.
    unsafe { SetConsoleCtrlHandler(Some(interrupted), true) }.is_ok()
}

/// Runs on a thread of its own that Windows makes for it.
unsafe extern "system" fn interrupted(event: u32) -> BOOL {
    if let Some(then) = CALLBACK.get() {
        then();
    }
    if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
        // Returning would end the process now; `main` returning ends it earlier than this.
        std::thread::sleep(CLOSING_WAIT);
    }
    BOOL(1)
}
