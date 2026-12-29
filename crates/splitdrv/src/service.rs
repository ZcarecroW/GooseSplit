//! The driver as a Windows kernel service: install, start, stop, remove.
//!
//! The driver file ships with the app. Before each start of the service the SHA-256 of the
//! installed copy is compared with the value pinned here, so only the exact file this build was
//! tested with is ever handed to the kernel (Windows checks the file's signature on its own when
//! it loads it). A copy that is missing or another version is replaced by the shipped file. The
//! copy is in `System32\drivers`, which only administrators can write to, and registered as a
//! demand-start service: nothing loads at boot, the agent starts it when the app runs.
//!
//! A driver that is running is not unloaded to replace it. After an update of the app that
//! brings another driver, the old one runs until Windows is restarted.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE};
use windows::Win32::System::Services::{
    ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService, ENUM_SERVICE_TYPE, OpenSCManagerW, OpenServiceW,
    QUERY_SERVICE_CONFIGW, QueryServiceConfigW, QueryServiceStatus, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SERVICE_ALL_ACCESS,
    SERVICE_CONTROL_STOP, SERVICE_DEMAND_START, SERVICE_ERROR, SERVICE_ERROR_NORMAL, SERVICE_KERNEL_DRIVER, SERVICE_NO_CHANGE, SERVICE_QUERY_CONFIG,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_TYPE, SERVICE_STATUS, SERVICE_STOPPED, StartServiceW,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::core::PCWSTR;

use crate::win::wide;

/// The service this app registers for the driver.
pub const SERVICE_NAME: &str = "goosesplit-split-tunnel";
const DISPLAY_NAME: &str = "GooseSplit split tunnel driver (Mullvad)";
/// The driver's file name as shipped.
pub const DRIVER_FILE: &str = "mullvad-split-tunnel.sys";
/// The name of the installed copy in `System32\drivers`.
const INSTALLED_FILE: &str = "goosesplit-mullvad-split-tunnel.sys";
/// The driver version this build is written for.
pub const DRIVER_VERSION: &str = "1.3.0.0";
/// SHA-256 of `mullvad-split-tunnel.sys` 1.3.0.0 for x64, as published in
/// `mullvad/mullvadvpn-app-binaries` at commit 5b6f46cde692acb77ee74b37b9fd3f1678c45a52.
pub const DRIVER_SHA256: &str = "10cf25bbcfe51fd663a1fec88a98e9b858f3a579589bb2ec496b66e4fdd1b201";
/// Services of other products that load the same driver. Two copies cannot run side by side.
const FOREIGN_SERVICES: &[&str] = &["mullvad-split-tunnel"];
/// The most bytes QueryServiceConfigW asks for, as documented.
const MAX_CONFIG_BYTES: usize = 8 * 1024;
/// How long to wait for the service to reach a state.
const WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceState {
    NotInstalled,
    Stopped,
    Running,
    /// Starting, stopping or paused.
    Changing,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("the driver file {0} is missing")]
    FileMissing(PathBuf),
    #[error("the driver file {0} is not the tested version {DRIVER_VERSION} (unexpected checksum); it is not used")]
    WrongFile(PathBuf),
    #[error("{0} already uses the split tunnel driver; close or uninstall it first")]
    Foreign(String),
    #[error("{action}: {source}")]
    Windows { action: &'static str, source: io::Error },
    #[error("the driver did not {0} in time")]
    Timeout(&'static str),
}

fn windows(action: &'static str) -> impl FnOnce(windows::core::Error) -> ServiceError {
    move |error| ServiceError::Windows { action, source: error.into() }
}

/// A service-control handle that is closed when dropped.
struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value and closed exactly once.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

fn manager(access: u32) -> Result<Sc, ServiceError> {
    // SAFETY: null names select the local machine and the active database.
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }.map(Sc).map_err(windows("could not reach the service manager"))
}

/// Opens a service; `Ok(None)` when it is not installed.
fn open(manager: &Sc, name: &str, access: u32) -> Result<Option<Sc>, ServiceError> {
    let name = wide(name);
    // SAFETY: `manager` is a valid handle and `name` is NUL-terminated and outlives the call.
    match unsafe { OpenServiceW(manager.0, PCWSTR(name.as_ptr()), access) } {
        Ok(handle) => Ok(Some(Sc(handle))),
        Err(error) if error.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(error) => Err(windows("could not open the driver service")(error)),
    }
}

fn status(service: &Sc) -> Result<ServiceState, ServiceError> {
    let mut status = SERVICE_STATUS::default();
    // SAFETY: `service` is a valid handle with query access and `status` is a valid out pointer.
    unsafe { QueryServiceStatus(service.0, &mut status) }.map_err(windows("could not query the driver service"))?;
    Ok(match status.dwCurrentState {
        state if state == SERVICE_RUNNING => ServiceState::Running,
        state if state == SERVICE_STOPPED => ServiceState::Stopped,
        _ => ServiceState::Changing,
    })
}

/// The state of this app's driver service. Needs no administrator rights.
pub fn state() -> Result<ServiceState, ServiceError> {
    state_of(SERVICE_NAME)
}

fn state_of(name: &str) -> Result<ServiceState, ServiceError> {
    let manager = manager(SC_MANAGER_CONNECT)?;
    match open(&manager, name, SERVICE_QUERY_STATUS)? {
        Some(service) => status(&service),
        None => Ok(ServiceState::NotInstalled),
    }
}

/// The service of another product that has the driver loaded right now, if any.
pub fn foreign_owner() -> Option<&'static str> {
    FOREIGN_SERVICES.iter().copied().find(|name| matches!(state_of(name), Ok(ServiceState::Running | ServiceState::Changing)))
}

/// Where the shipped driver file is: `driver\` beside the executable (an installed or unpacked
/// app), or `driver\x64\` in a folder above it (a build inside the source tree).
/// `GOOSESPLIT_DRIVER_DIR` overrides both.
pub fn shipped_file() -> PathBuf {
    if let Some(dir) = std::env::var_os("GOOSESPLIT_DRIVER_DIR") {
        return PathBuf::from(dir).join(DRIVER_FILE);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let beside = exe.parent().map(|dir| dir.join("driver").join(DRIVER_FILE)).unwrap_or_default();
    if beside.is_file() {
        return beside;
    }
    exe.ancestors().skip(1).take(5).map(|dir| dir.join("driver").join("x64").join(DRIVER_FILE)).find(|file| file.is_file()).unwrap_or(beside)
}

/// The installed copy of the driver. Windows is asked for its folder: the environment can be
/// changed without administrator rights and must not decide what the kernel loads.
fn installed_path() -> Result<PathBuf, ServiceError> {
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer is writable for its whole length, which the wrapper passes along.
    let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    match buffer.get(..length) {
        Some(system) if length > 0 => Ok(PathBuf::from(OsString::from_wide(system)).join("drivers").join(INSTALLED_FILE)),
        _ => Err(ServiceError::Windows { action: "could not find the Windows system folder", source: io::Error::last_os_error() }),
    }
}

/// Whether `file` is byte for byte the driver this build was tested with.
pub fn verify(file: &Path) -> Result<(), ServiceError> {
    let bytes = std::fs::read(file).map_err(|_| ServiceError::FileMissing(file.to_owned()))?;
    let digest: String = Sha256::digest(&bytes).iter().map(|byte| format!("{byte:02x}")).collect();
    if digest == DRIVER_SHA256 { Ok(()) } else { Err(ServiceError::WrongFile(file.to_owned())) }
}

/// Makes sure `target` is the tested driver, copying `source` there if it is not. When neither
/// is, `target` stays as it is and the error says so: an unknown file is never loaded.
fn ensure_file(source: &Path, target: &Path) -> Result<(), ServiceError> {
    let Err(installed) = verify(target) else { return Ok(()) };
    if let Err(shipped) = verify(source) {
        return Err(if matches!(installed, ServiceError::WrongFile(_)) { installed } else { shipped });
    }
    std::fs::copy(source, target).map_err(|source| ServiceError::Windows { action: "could not copy the driver file", source })?;
    // What is loaded is what was checked: the copy must still be the tested file.
    verify(target)
}

/// The driver file the service is registered with, as Windows stores it (`\??\C:\…`).
fn registered_path(service: &Sc) -> Result<String, ServiceError> {
    // The struct is followed by the strings it points to; u64 storage keeps it aligned.
    let mut buffer = [0u64; MAX_CONFIG_BYTES / 8];
    let config = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    let mut needed = 0u32;
    // SAFETY: `service` is a valid handle with query access, `config` points to that many
    // writable, aligned bytes and `needed` is a valid out pointer.
    unsafe { QueryServiceConfigW(service.0, Some(config), MAX_CONFIG_BYTES as u32, &mut needed) }
        .map_err(windows("could not read the driver registration"))?;
    // SAFETY: the call succeeded, so the buffer starts with an initialized struct.
    let path = unsafe { (*config).lpBinaryPathName };
    if path.is_null() {
        return Ok(String::new());
    }
    // SAFETY: Windows wrote a NUL-terminated string into `buffer`, which is still alive.
    Ok(String::from_utf16_lossy(unsafe { path.as_wide() }))
}

/// Whether a registered driver path names `file`. Windows puts `\??\` in front of the path it is given.
fn names_file(registered: &str, file: &Path) -> bool {
    registered.strip_prefix(r"\??\").unwrap_or(registered).eq_ignore_ascii_case(&file.to_string_lossy())
}

/// Makes the service load `file`, if it is registered with another one.
fn ensure_registered(service: &Sc, file: &Path) -> Result<(), ServiceError> {
    if names_file(&registered_path(service)?, file) {
        return Ok(());
    }
    let path = wide(file);
    // SAFETY: `service` is a valid handle with change access; `path` is NUL-terminated and
    // outlives the call; everything else is left unchanged.
    unsafe {
        ChangeServiceConfigW(
            service.0,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            SERVICE_START_TYPE(SERVICE_NO_CHANGE),
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .map_err(windows("could not correct the driver registration"))
}

/// Checks the file the installed service loads, and changes nothing. [`ServiceError::WrongFile`]:
/// it is not the driver this build was tested with. If the service runs, the tested one is used
/// from its next start on.
pub fn verify_installed() -> Result<(), ServiceError> {
    let file = installed_path()?;
    if let Some(service) = open(&manager(SC_MANAGER_CONNECT)?, SERVICE_NAME, SERVICE_QUERY_CONFIG)? {
        let registered = registered_path(&service)?;
        if !names_file(&registered, &file) {
            return Err(ServiceError::WrongFile(PathBuf::from(registered)));
        }
    }
    verify(&file)
}

/// Installs the driver from `source` (the shipped `mullvad-split-tunnel.sys`) and starts it.
/// Safe to call when it is installed already: see [`start`].
pub fn install(source: &Path) -> Result<(), ServiceError> {
    if let Some(owner) = foreign_owner() {
        return Err(ServiceError::Foreign(owner.to_owned()));
    }
    let manager = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
    let service = match open(&manager, SERVICE_NAME, SERVICE_ALL_ACCESS)? {
        Some(service) => service,
        None => {
            let target = installed_path()?;
            ensure_file(source, &target)?;
            let (name, display, path) = (wide(SERVICE_NAME), wide(DISPLAY_NAME), wide(&target));
            // SAFETY: `manager` is valid and every string is NUL-terminated and outlives the call.
            unsafe {
                CreateServiceW(
                    manager.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR(display.as_ptr()),
                    SERVICE_ALL_ACCESS,
                    SERVICE_KERNEL_DRIVER,
                    SERVICE_DEMAND_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(path.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
            }
            .map(Sc)
            .map_err(windows("could not register the driver"))?
        }
    };
    start_service(&service, source)
}

/// Starts the installed driver. `Ok` when it runs already, whichever version that is. Otherwise
/// the installed file is checked first, and replaced by `source` (the shipped one) if need be.
pub fn start(source: &Path) -> Result<(), ServiceError> {
    if let Some(owner) = foreign_owner() {
        return Err(ServiceError::Foreign(owner.to_owned()));
    }
    let manager = manager(SC_MANAGER_CONNECT)?;
    let Some(service) = open(&manager, SERVICE_NAME, SERVICE_ALL_ACCESS)? else {
        return Err(ServiceError::Windows { action: "the driver is not installed", source: io::Error::from(io::ErrorKind::NotFound) });
    };
    start_service(&service, source)
}

fn start_service(service: &Sc, source: &Path) -> Result<(), ServiceError> {
    // The file of a loaded driver cannot be replaced.
    if status(service)? == ServiceState::Stopped {
        let file = installed_path()?;
        ensure_file(source, &file)?;
        ensure_registered(service, &file)?;
    }
    // SAFETY: `service` is a valid handle with start access; no arguments are passed.
    match unsafe { StartServiceW(service.0, None) } {
        Ok(()) => {}
        Err(error) if error.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => {}
        Err(error) => return Err(windows("Windows refused to load the driver")(error)),
    }
    wait_for(service, ServiceState::Running, "start")
}

fn wait_for(service: &Sc, wanted: ServiceState, verb: &'static str) -> Result<(), ServiceError> {
    let started = Instant::now();
    loop {
        if status(service)? == wanted {
            return Ok(());
        }
        if started.elapsed() > WAIT {
            return Err(ServiceError::Timeout(verb));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Unloads the driver.
///
/// # Safety
///
/// The driver must have been reset ([`crate::driver::Device::reset`]) and its device handle
/// closed. Unloading an initialized driver leaves its callbacks registered and can crash Windows.
pub unsafe fn stop() -> Result<(), ServiceError> {
    let manager = manager(SC_MANAGER_CONNECT)?;
    let Some(service) = open(&manager, SERVICE_NAME, SERVICE_ALL_ACCESS)? else { return Ok(()) };
    if status(&service)? == ServiceState::Stopped {
        return Ok(());
    }
    let mut ignored = SERVICE_STATUS::default();
    // SAFETY: `service` is a valid handle with stop access and `ignored` is a valid out pointer.
    match unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut ignored) } {
        Ok(()) => {}
        Err(error) if error.code() == ERROR_SERVICE_NOT_ACTIVE.to_hresult() => return Ok(()),
        Err(error) => return Err(windows("could not stop the driver")(error)),
    }
    wait_for(&service, ServiceState::Stopped, "stop")
}

/// Unloads the driver and removes its registration and its file.
///
/// # Safety
///
/// As for [`stop`].
pub unsafe fn remove() -> Result<(), ServiceError> {
    // SAFETY: the caller upholds `stop`'s contract.
    unsafe { stop() }?;
    let manager = manager(SC_MANAGER_CONNECT)?;
    if let Some(service) = open(&manager, SERVICE_NAME, SERVICE_ALL_ACCESS)? {
        // SAFETY: `service` is a valid handle with delete access.
        unsafe { DeleteService(service.0) }.map_err(windows("could not remove the driver registration"))?;
    }
    match std::fs::remove_file(installed_path()?) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ServiceError::Windows { action: "could not delete the driver file", source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_installed_file_is_repaired_from_the_shipped_one_and_never_from_an_unknown_one() {
        let folder = std::env::temp_dir().join(format!("goosesplit-driver-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        // Also holds the pinned checksum against the file in the repository.
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../driver/x64").join(DRIVER_FILE);
        let (missing, unknown, installed) = (folder.join("missing.sys"), folder.join("unknown.sys"), folder.join("installed.sys"));
        std::fs::write(&unknown, "unknown").unwrap();

        // Nothing is installed and nothing usable ships: the shipped file is what is wrong.
        assert!(matches!(ensure_file(&missing, &installed), Err(ServiceError::FileMissing(file)) if file == missing));
        assert!(matches!(ensure_file(&unknown, &installed), Err(ServiceError::WrongFile(file)) if file == unknown));
        assert!(!installed.exists());
        // Another version is installed: refused and left alone without a usable shipped file.
        std::fs::write(&installed, "older").unwrap();
        for source in [&missing, &unknown] {
            assert!(matches!(ensure_file(source, &installed), Err(ServiceError::WrongFile(file)) if file == installed));
            assert_eq!(std::fs::read(&installed).unwrap(), b"older");
        }
        // With one it is replaced. A good installed file then needs no shipped one.
        ensure_file(&shipped, &installed).unwrap();
        verify(&installed).unwrap();
        ensure_file(&missing, &installed).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Reads the real registration and file, and changes nothing. Needs the driver to be installed.
    #[test]
    #[ignore = "talks to the live system"]
    fn the_installed_driver_is_recognised() {
        assert_ne!(state().unwrap(), ServiceState::NotInstalled);
        verify_installed().unwrap();
    }

    #[test]
    fn a_registered_path_is_compared_the_way_windows_stores_it() {
        let file = Path::new(r"C:\WINDOWS\system32\drivers\goosesplit-mullvad-split-tunnel.sys");
        assert!(names_file(r"\??\C:\WINDOWS\System32\drivers\goosesplit-mullvad-split-tunnel.sys", file));
        assert!(names_file(r"C:\Windows\System32\drivers\goosesplit-mullvad-split-tunnel.sys", file));
        assert!(!names_file(r"\??\D:\WINDOWS\System32\drivers\goosesplit-mullvad-split-tunnel.sys", file));
        assert!(!names_file("", file));
    }
}
