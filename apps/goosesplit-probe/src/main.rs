#![forbid(unsafe_code)]

//! `goosesplit-probe`: prints the public IP address this process is seen with, and nothing else.
//!
//! The desktop app keeps this program on the driver's list of excluded programs and runs it for
//! "Test connection". The socket is not bound to anything here, so the address that comes back
//! is the direct connection's only if the driver really redirected this process. That makes the
//! test an end-to-end check of the split tunnel, not of the app's own networking.
//!
//! Output: the address on stdout and exit code 0, or `error: …` on stderr and exit code 1.

use std::process::ExitCode;
use std::time::Duration;

/// How long one IP echo service gets to answer.
const TIMEOUT: Duration = Duration::from_secs(6);

fn main() -> ExitCode {
    match goosesplit_winsys::probe::public_ip(None, TIMEOUT) {
        Ok(address) => {
            println!("{address}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}
