//! The split tunnel driver's control interface.
//!
//! The driver exposes one device, `\\.\MULLVADSPLITTUNNEL`, to administrators, and takes its
//! orders as IOCTLs. Its states run in one direction until a reset:
//!
//! 1. *Started*: loaded. `initialize` gives it the two firewall sublayers to file its filters in.
//! 2. *Initialized*. `register_processes` gives it every running process with its parent.
//! 3. *Ready*: idle. `set_config` names the programs to exclude, `register_ips` the adapters'
//!    addresses.
//! 4. *Engaged*: excluding. Clearing the configuration or the addresses returns it to *Ready*.
//!
//! The buffer layouts mirror `src/defs/*.h` of <https://github.com/mullvad/win-split-tunnel>
//! (driver version 1.3.0.0, 64-bit). Buffers are written and read field by field at fixed
//! offsets, so nothing here depends on how Rust lays out a struct.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, FILETIME, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::ProcessStatus::GetProcessImageFileNameW;
use windows::Win32::System::Threading::{GetProcessTimes, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForMultipleObjects};
use windows::core::GUID;

use crate::win::{self, Handle};

const DEVICE_NAME: &str = r"\\.\MULLVADSPLITTUNNEL";
/// `ST_DEVICE_TYPE`.
const DEVICE_TYPE: u32 = 0x8000;
const METHOD_BUFFERED: u32 = 0;
const METHOD_NEITHER: u32 = 3;

/// `CTL_CODE(ST_DEVICE_TYPE, function, method, FILE_ANY_ACCESS)`.
const fn ctl_code(function: u32, method: u32) -> u32 {
    (DEVICE_TYPE << 16) | (function << 2) | method
}

const IOCTL_INITIALIZE: u32 = ctl_code(1, METHOD_BUFFERED);
const IOCTL_DEQUEUE_EVENT: u32 = ctl_code(2, METHOD_BUFFERED);
const IOCTL_REGISTER_PROCESSES: u32 = ctl_code(3, METHOD_BUFFERED);
const IOCTL_REGISTER_IP_ADDRESSES: u32 = ctl_code(4, METHOD_BUFFERED);
const IOCTL_SET_CONFIGURATION: u32 = ctl_code(6, METHOD_BUFFERED);
const IOCTL_CLEAR_CONFIGURATION: u32 = ctl_code(8, METHOD_NEITHER);
const IOCTL_GET_STATE: u32 = ctl_code(9, METHOD_BUFFERED);
const IOCTL_QUERY_PROCESS: u32 = ctl_code(10, METHOD_BUFFERED);
const IOCTL_RESET: u32 = ctl_code(11, METHOD_NEITHER);

/// Room for one event: a header and an image path of the longest length.
const EVENT_BUFFER_BYTES: usize = 2048 + 2 * 32_768;

/// `ST_DRIVER_STATE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    None,
    Started,
    Initialized,
    Ready,
    Engaged,
    /// A reset failed. The driver must not be unloaded in this state; a reboot clears it.
    Zombie,
}

/// The addresses the driver redirects between. A missing address means "that adapter is not
/// available" and is sent as zeros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Addresses {
    pub tunnel_v4: Option<Ipv4Addr>,
    pub tunnel_v6: Option<Ipv6Addr>,
    pub internet_v4: Option<Ipv4Addr>,
    pub internet_v6: Option<Ipv6Addr>,
}

/// Why the driver changed whether it excludes a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reason(pub u32);

impl Reason {
    /// The process is a child of an excluded one.
    pub fn by_inheritance(self) -> bool {
        self.0 & 1 != 0
    }
}

/// What the driver reports through its event queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The process's traffic now goes around the tunnel. `image` is a device path.
    Started {
        pid: u32,
        reason: Reason,
        image: String,
    },
    Stopped {
        pid: u32,
        reason: Reason,
        image: String,
    },
    /// The driver could not start or stop excluding the process.
    StartFailed {
        pid: u32,
        image: String,
    },
    StopFailed {
        pid: u32,
        image: String,
    },
    Message {
        status: i32,
        text: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("the driver's device does not exist; the driver is not loaded")]
    NotLoaded,
    #[error("the driver is in use by another program")]
    InUse,
    #[error("could not open the driver: {0}")]
    Other(#[source] io::Error),
}

/// What waiting for the driver's next event came to.
pub(crate) enum Waited {
    Event(Event),
    /// An event this build does not understand (unknown kind, damaged buffer). The queue goes on.
    Unreadable,
    /// The quit signal was given.
    Quit,
}

/// The open device. The driver accepts one handle at a time.
pub struct Device {
    file: File,
}

/// Makes sure the loaded driver may be unloaded: that it is in its *Started* state, resetting it
/// if it is not. The driver itself is asked, whatever this process did with it before: unloaded
/// in any other state it resets itself, and stops Windows with a blue screen when that fails.
pub fn reset_before_unload() -> Result<(), String> {
    let device = match Device::open() {
        Ok(device) => device,
        Err(OpenError::NotLoaded) => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    match device.state().map_err(|error| error.to_string())? {
        State::Started => Ok(()),
        State::Zombie => Err("it is stuck after a failed reset".to_owned()),
        _ => device.reset().map_err(|error| error.to_string()),
    }
}

impl Device {
    pub fn open() -> Result<Self, OpenError> {
        let opened = OpenOptions::new().read(true).write(true).share_mode(0).custom_flags(FILE_FLAG_OVERLAPPED.0).attributes(0).open(DEVICE_NAME);
        match opened {
            Ok(file) => Ok(Self { file }),
            Err(error) => Err(match error.raw_os_error().map(|code| code as u32) {
                Some(code) if code == ERROR_FILE_NOT_FOUND.0 => OpenError::NotLoaded,
                Some(code) if code == ERROR_ACCESS_DENIED.0 => OpenError::InUse,
                _ => OpenError::Other(error),
            }),
        }
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.file.as_raw_handle())
    }

    /// Sends one IOCTL and waits for it. Returns how many bytes the driver wrote to `output`.
    fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
        let done = win::event(true)?;
        let mut overlapped = OVERLAPPED { hEvent: done.0, ..Default::default() };
        self.start(code, input, output, &mut overlapped)?;
        self.finish(&overlapped)
    }

    /// Starts an overlapped IOCTL. The buffers and `overlapped` must stay alive and untouched
    /// until [`Device::finish`] has returned for it, which every caller in this file ensures by
    /// calling `finish` before they go out of scope.
    fn start(&self, code: u32, input: &[u8], output: &mut [u8], overlapped: &mut OVERLAPPED) -> io::Result<()> {
        let size = |len: usize| u32::try_from(len).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the buffer is too large"));
        let (input_len, output_len) = (size(input.len())?, size(output.len())?);
        let input_ptr = (!input.is_empty()).then(|| input.as_ptr().cast());
        let output_ptr = (!output.is_empty()).then(|| output.as_mut_ptr().cast());
        // SAFETY: the pointers come from live slices with their true lengths, and the callers keep
        // the slices and `overlapped` alive until the operation has finished (see above).
        let started = unsafe { DeviceIoControl(self.handle(), code, input_ptr, input_len, output_ptr, output_len, None, Some(overlapped)) };
        match started {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn finish(&self, overlapped: &OVERLAPPED) -> io::Result<usize> {
        let mut transferred = 0u32;
        // SAFETY: `overlapped` belongs to an operation started on this handle; waiting is requested,
        // so the call returns only when the driver is done with the buffers.
        unsafe { GetOverlappedResult(self.handle(), overlapped, &mut transferred, true) }.map_err(io::Error::from)?;
        Ok(transferred as usize)
    }

    pub fn state(&self) -> io::Result<State> {
        let mut raw = [0u8; 8];
        let written = self.ioctl(IOCTL_GET_STATE, &[], &mut raw)?;
        if written < raw.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "the driver returned a short state"));
        }
        match u64::from_ne_bytes(raw) {
            0 => Ok(State::None),
            1 => Ok(State::Started),
            2 => Ok(State::Initialized),
            3 => Ok(State::Ready),
            4 => Ok(State::Engaged),
            5 => Ok(State::Zombie),
            other => Err(io::Error::new(io::ErrorKind::InvalidData, format!("unknown driver state {other}"))),
        }
    }

    /// Takes the driver from any state to *Ready*: resets it if needed, hands it the sublayers
    /// and the current processes.
    pub fn prepare(&self, baseline: &GUID, dns: &GUID) -> io::Result<()> {
        if self.state()? != State::Started {
            self.reset()?;
        }
        let mut guids = Vec::with_capacity(32);
        for guid in [baseline, dns] {
            guids.extend_from_slice(&guid.data1.to_ne_bytes());
            guids.extend_from_slice(&guid.data2.to_ne_bytes());
            guids.extend_from_slice(&guid.data3.to_ne_bytes());
            guids.extend_from_slice(&guid.data4);
        }
        self.ioctl(IOCTL_INITIALIZE, &guids, &mut [])?;
        self.ioctl(IOCTL_REGISTER_PROCESSES, &process_tree_buffer(&process_tree()?), &mut [])?;
        Ok(())
    }

    /// Names the programs to exclude, as device paths. An empty list clears the configuration.
    pub fn set_config(&self, device_paths: &[OsString]) -> io::Result<()> {
        if device_paths.is_empty() {
            return self.clear_config();
        }
        let names: Vec<Vec<u16>> = device_paths.iter().map(|path| path.encode_wide().collect()).collect();
        self.ioctl(IOCTL_SET_CONFIGURATION, &entries_buffer(&names, None), &mut [])?;
        Ok(())
    }

    pub fn clear_config(&self) -> io::Result<()> {
        self.ioctl(IOCTL_CLEAR_CONFIGURATION, &[], &mut []).map(|_| ())
    }

    pub fn register_ips(&self, addresses: &Addresses) -> io::Result<()> {
        // ST_IP_ADDRESSES: TunnelIpv4, InternetIpv4, TunnelIpv6, InternetIpv6, in network byte order.
        let mut buffer = Vec::with_capacity(40);
        buffer.extend_from_slice(&addresses.tunnel_v4.map_or([0; 4], |ip| ip.octets()));
        buffer.extend_from_slice(&addresses.internet_v4.map_or([0; 4], |ip| ip.octets()));
        buffer.extend_from_slice(&addresses.tunnel_v6.map_or([0; 16], |ip| ip.octets()));
        buffer.extend_from_slice(&addresses.internet_v6.map_or([0; 16], |ip| ip.octets()));
        self.ioctl(IOCTL_REGISTER_IP_ADDRESSES, &buffer, &mut []).map(|_| ())
    }

    /// Returns the driver to *Started*: filters removed, process list forgotten. Always do this
    /// before the driver is unloaded.
    pub fn reset(&self) -> io::Result<()> {
        self.ioctl(IOCTL_RESET, &[], &mut []).map(|_| ())
    }

    /// Whether the driver excludes the process right now. `None`: it does not know the process.
    pub fn is_split(&self, pid: u32) -> io::Result<Option<bool>> {
        // ST_QUERY_PROCESS_RESPONSE: ProcessId (8), ParentProcessId (8), Split (1), pad, ImageNameLength (2 at 18), ImageName.
        let mut output = vec![0u8; 24 + 2 * 32_768];
        match self.ioctl(IOCTL_QUERY_PROCESS, &(pid as usize).to_ne_bytes(), &mut output) {
            Ok(written) if written > 16 => Ok(output.get(16).map(|split| *split != 0)),
            Ok(_) => Ok(None),
            Err(error) if error.raw_os_error().is_some() => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Waits for the driver's next event, or until `quit` is signalled.
    pub(crate) fn next_event(&self, quit: &Handle) -> io::Result<Waited> {
        let done = win::event(true)?;
        let mut overlapped = OVERLAPPED { hEvent: done.0, ..Default::default() };
        let mut buffer = vec![0u8; EVENT_BUFFER_BYTES];
        self.start(IOCTL_DEQUEUE_EVENT, &[], &mut buffer, &mut overlapped)?;
        // SAFETY: both handles are valid event handles owned by `done` and `quit`.
        let woke = unsafe { WaitForMultipleObjects(&[done.0, quit.0], false, INFINITE) };
        if woke != WAIT_OBJECT_0 {
            // Quitting (or the wait failed): take the request back and wait until the driver has
            // let go of `buffer` before it is freed.
            // SAFETY: `overlapped` belongs to the operation started above on this handle.
            let _ = unsafe { CancelIoEx(self.handle(), Some(&overlapped)) };
            let _ = self.finish(&overlapped);
            let quitting = win::wait(quit, 0);
            return if quitting { Ok(Waited::Quit) } else { Err(io::Error::other("waiting for a driver event failed")) };
        }
        let written = self.finish(&overlapped)?;
        Ok(parse_event(buffer.get(..written).unwrap_or_default()).map_or(Waited::Unreadable, Waited::Event))
    }
}

/// One running process, as the driver wants to hear about it.
struct ProcessInfo {
    pid: u32,
    parent: u32,
    created: u64,
    image: Vec<u16>,
}

/// Every process with its parent and device path. Processes that cannot be opened (the idle and
/// system processes) are left out, as the driver's own agent does.
fn process_tree() -> io::Result<Vec<ProcessInfo>> {
    // SAFETY: no pointers are passed.
    let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(io::Error::from)?);
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut processes = Vec::new();
    // SAFETY: `snapshot` is a valid snapshot handle and `entry` is a correctly sized, writable entry.
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
    while more {
        // SAFETY: no pointers are passed; the handle is owned and closed below.
        if let Ok(process) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, entry.th32ProcessID) } {
            let (mut created, mut unused) = (FILETIME::default(), FILETIME::default());
            let (mut unused_kernel, mut unused_user) = (FILETIME::default(), FILETIME::default());
            // SAFETY: `process` is a valid process handle and the four FILETIMEs are valid out pointers.
            let timed = unsafe { GetProcessTimes(process, &mut created, &mut unused, &mut unused_kernel, &mut unused_user) };
            let created = if timed.is_ok() { (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime) } else { 0 };
            let mut image = vec![0u16; 1024];
            // SAFETY: `process` is valid and `image` is a writable slice whose length the call receives.
            let length = unsafe { GetProcessImageFileNameW(process, &mut image) } as usize;
            image.truncate(length.min(image.len()));
            // SAFETY: `process` was opened above and is closed exactly once.
            let _ = unsafe { CloseHandle(process) };
            processes.push(ProcessInfo { pid: entry.th32ProcessID, parent: entry.th32ParentProcessID, created, image });
        }
        // SAFETY: as for `Process32FirstW`.
        more = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
    }
    drop_stale_parents(&mut processes);
    Ok(processes)
}

/// Process ids are reused, and Windows keeps naming a parent that has ended. The driver looks a
/// parent up by its id whenever it works out who is excluded, so a stale id would hand the mark
/// of an excluded program that gets the id later to strangers. A parent that is not in the list,
/// or was created after its child, is therefore none.
fn drop_stale_parents(processes: &mut [ProcessInfo]) {
    let created: std::collections::HashMap<u32, u64> = processes.iter().map(|process| (process.pid, process.created)).collect();
    for process in processes {
        if process.parent != 0 && created.get(&process.parent).is_none_or(|parent| *parent > process.created) {
            process.parent = 0;
        }
    }
}

fn process_tree_buffer(processes: &[ProcessInfo]) -> Vec<u8> {
    let names: Vec<Vec<u16>> = processes.iter().map(|process| process.image.clone()).collect();
    let ids: Vec<(u32, u32)> = processes.iter().map(|process| (process.pid, process.parent)).collect();
    entries_buffer(&names, Some(&ids))
}

/// The buffer shape both `ST_CONFIGURATION_*` and `ST_PROCESS_DISCOVERY_*` use: a header
/// (`NumEntries`, `TotalLength`), then one entry per name, then the names as UTF-16 without
/// terminators. A configuration entry is (`ImageNameOffset`: 8, `ImageNameLength`: 2, padding: 6);
/// a process entry puts (`ProcessId`: 8, `ParentProcessId`: 8) in front of that.
fn entries_buffer(names: &[Vec<u16>], ids: Option<&[(u32, u32)]>) -> Vec<u8> {
    let entry_size = if ids.is_some() { 32 } else { 16 };
    let strings: usize = names.iter().map(|name| 2 * name.len()).sum();
    let total = 16 + entry_size * names.len() + strings;
    let mut buffer = Vec::with_capacity(total);
    buffer.extend_from_slice(&names.len().to_ne_bytes());
    buffer.extend_from_slice(&total.to_ne_bytes());
    let mut offset = 0usize;
    for (index, name) in names.iter().enumerate() {
        if let Some(ids) = ids {
            let (pid, parent) = ids.get(index).copied().unwrap_or_default();
            buffer.extend_from_slice(&(pid as usize).to_ne_bytes());
            buffer.extend_from_slice(&(parent as usize).to_ne_bytes());
        }
        // A path longer than a u16 can count does not exist on Windows; an empty name is sent as (0, 0).
        let length = u16::try_from(2 * name.len()).unwrap_or(0);
        buffer.extend_from_slice(&(if length == 0 { 0 } else { offset }).to_ne_bytes());
        buffer.extend_from_slice(&length.to_ne_bytes());
        buffer.extend_from_slice(&[0u8; 6]);
        offset += 2 * name.len();
    }
    for name in names {
        for unit in name {
            buffer.extend_from_slice(&unit.to_ne_bytes());
        }
    }
    buffer
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn usize_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from_ne_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

fn utf16_at(bytes: &[u8], at: usize, byte_length: usize) -> Option<String> {
    let units: Vec<u16> = bytes.get(at..at + byte_length)?.as_chunks::<2>().0.iter().map(|pair| u16::from_ne_bytes(*pair)).collect();
    Some(OsString::from_wide(&units).to_string_lossy().into_owned())
}

/// Reads one `ST_EVENT_HEADER` with its payload. Anything that does not fit is `None`: the driver
/// is trusted, a damaged buffer is still not worth a crash.
fn parse_event(buffer: &[u8]) -> Option<Event> {
    // ST_EVENT_HEADER: EventId (4), padding (4), EventSize (8), EventData.
    let id = u32_at(buffer, 0)?;
    let data = buffer.get(16..)?;
    match id {
        // ST_SPLITTING_EVENT: ProcessId (8), Reason (4), ImageNameLength (2), ImageName.
        0 | 1 => {
            let pid = u32::try_from(usize_at(data, 0)?).ok()?;
            let reason = Reason(u32_at(data, 8)?);
            let image = utf16_at(data, 14, usize::from(u16_at(data, 12)?))?;
            Some(if id == 0 { Event::Started { pid, reason, image } } else { Event::Stopped { pid, reason, image } })
        }
        // ST_SPLITTING_ERROR_EVENT: ProcessId (8), ImageNameLength (2), ImageName.
        0x8000_0001 | 0x8000_0002 => {
            let pid = u32::try_from(usize_at(data, 0)?).ok()?;
            let image = utf16_at(data, 10, usize::from(u16_at(data, 8)?))?;
            Some(if id == 0x8000_0001 { Event::StartFailed { pid, image } } else { Event::StopFailed { pid, image } })
        }
        // ST_ERROR_MESSAGE_EVENT: Status (4), ErrorMessageLength (2), ErrorMessage.
        0x8000_0003 => {
            let status = u32_at(data, 0)? as i32;
            let text = utf16_at(data, 6, usize::from(u16_at(data, 4)?))?;
            Some(Event::Message { status, text })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn ioctl_codes_match_the_driver_header() {
        // CTL_CODE(0x8000, 1, METHOD_BUFFERED, FILE_ANY_ACCESS) and (…, 11, METHOD_NEITHER, …).
        assert_eq!(IOCTL_INITIALIZE, 0x8000_0004);
        assert_eq!(IOCTL_RESET, 0x8000_002f);
    }

    #[test]
    fn a_configuration_buffer_has_the_drivers_layout() {
        let names = [wide(r"\Device\HarddiskVolume4\a.exe"), wide(r"\Device\HarddiskVolume4\dir\b.exe")];
        let buffer = entries_buffer(&names, None);
        let (count, total) = (usize_at(&buffer, 0).unwrap(), usize_at(&buffer, 8).unwrap());
        assert_eq!((count, total), (2, buffer.len()));
        let strings = 16 + 16 * count;
        for (index, name) in names.iter().enumerate() {
            let entry = 16 + 16 * index;
            let (offset, length) = (usize_at(&buffer, entry).unwrap(), usize::from(u16_at(&buffer, entry + 8).unwrap()));
            assert_eq!(utf16_at(&buffer, strings + offset, length).unwrap(), String::from_utf16_lossy(name));
        }
    }

    #[test]
    fn a_process_buffer_carries_ids_and_tolerates_a_process_without_a_path() {
        let names = [wide(r"\Device\HarddiskVolume4\a.exe"), Vec::new(), wide("c")];
        let ids = [(100, 4), (200, 100), (300, 0)];
        let buffer = entries_buffer(&names, Some(&ids));
        assert_eq!(usize_at(&buffer, 8).unwrap(), buffer.len());
        let strings = 16 + 32 * names.len();
        for (index, (pid, parent)) in ids.iter().enumerate() {
            let entry = 16 + 32 * index;
            assert_eq!(usize_at(&buffer, entry).unwrap(), *pid as usize);
            assert_eq!(usize_at(&buffer, entry + 8).unwrap(), *parent as usize);
            let (offset, length) = (usize_at(&buffer, entry + 16).unwrap(), usize::from(u16_at(&buffer, entry + 24).unwrap()));
            assert_eq!(utf16_at(&buffer, strings + offset, length).unwrap(), String::from_utf16_lossy(&names[index]));
        }
    }

    #[test]
    fn only_a_parent_that_is_running_and_older_is_reported() {
        let process = |pid, parent, created| ProcessInfo { pid, parent, created, image: Vec::new() };
        // 10 is the parent of 20; that of 30 has ended; that of 40 ended and its id went to a younger process.
        let mut processes = [process(10, 0, 1), process(20, 10, 2), process(30, 6000, 3), process(40, 50, 4), process(50, 10, 5)];
        drop_stale_parents(&mut processes);
        assert_eq!(processes.map(|process| (process.pid, process.parent)), [(10, 0), (20, 10), (30, 0), (40, 0), (50, 10)]);
    }

    fn event(id: u32, payload: &[u8]) -> Vec<u8> {
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&id.to_ne_bytes());
        buffer.extend_from_slice(&[0; 4]);
        buffer.extend_from_slice(&payload.len().to_ne_bytes());
        buffer.extend_from_slice(payload);
        buffer
    }

    #[test]
    fn events_are_read_at_the_drivers_offsets_and_damaged_ones_are_dropped() {
        let image: Vec<u8> = wide(r"\Device\HarddiskVolume4\game.exe").iter().flat_map(|unit| unit.to_ne_bytes()).collect();
        let mut payload = Vec::new();
        payload.extend_from_slice(&4321usize.to_ne_bytes());
        payload.extend_from_slice(&5u32.to_ne_bytes()); // by inheritance | process arriving
        payload.extend_from_slice(&(image.len() as u16).to_ne_bytes());
        payload.extend_from_slice(&image);
        let started = parse_event(&event(0, &payload)).unwrap();
        assert_eq!(started, Event::Started { pid: 4321, reason: Reason(5), image: r"\Device\HarddiskVolume4\game.exe".to_owned() });
        assert!(Reason(5).by_inheritance() && !Reason(2).by_inheritance());

        let mut message = Vec::new();
        message.extend_from_slice(&(-1073741823i32).to_ne_bytes());
        message.extend_from_slice(&4u16.to_ne_bytes());
        message.extend_from_slice(&[b'n', 0, b'o', 0]);
        assert_eq!(parse_event(&event(0x8000_0003, &message)), Some(Event::Message { status: -1073741823, text: "no".to_owned() }));

        // A length that points past the buffer, a cut-off header and an unknown id: no event, no panic.
        let mut lying = payload.clone();
        lying[12..14].copy_from_slice(&60_000u16.to_ne_bytes());
        assert_eq!(parse_event(&event(0, &lying)), None);
        assert_eq!(parse_event(&event(0, &payload)[..10]), None);
        assert_eq!(parse_event(&event(77, &payload)), None);
        assert_eq!(parse_event(&[]), None);
    }
}
