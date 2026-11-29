//! Paths as the driver names them. The driver identifies programs by NT device path
//! (`\Device\HarddiskVolume4\Program Files\App\app.exe`), people by drive letter.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, QueryDosDeviceW, VOLUME_NAME_NT};
use windows::core::PCWSTR;

use crate::win::wide;

/// Longest path Windows hands out, in UTF-16 units.
const MAX_PATH_UNITS: usize = 32_768;

/// The device path of a file. An existing file is asked for its final path, which also follows
/// links; a file that is missing (a rule for a program that is not installed right now) gets the
/// path its drive letter maps to.
pub fn device_path(path: &Path) -> io::Result<OsString> {
    // No access rights are needed to ask a handle for its name.
    if let Ok(file) = fs::OpenOptions::new().access_mode(0).open(path) {
        return final_path(&file);
    }
    let mut components = path.components();
    let (Some(Component::Prefix(prefix)), Some(Component::RootDir)) = (components.next(), components.next()) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path must be absolute"));
    };
    let mut device = PathBuf::from(dos_device(prefix.as_os_str().to_string_lossy().as_ref())?);
    device.push(components.as_path());
    Ok(device.into_os_string())
}

fn final_path(file: &fs::File) -> io::Result<OsString> {
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: `handle` is a valid file handle for the duration of the call; an empty buffer asks for the size.
    let needed = unsafe { GetFinalPathNameByHandleW(handle, &mut [], VOLUME_NAME_NT) } as usize;
    if needed == 0 || needed > MAX_PATH_UNITS {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0u16; needed];
    // SAFETY: `handle` is valid and `buffer` is a writable slice whose length the call receives.
    let written = unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, VOLUME_NAME_NT) } as usize;
    if written == 0 || written >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(written);
    Ok(OsString::from_wide(&buffer))
}

/// The device a drive letter such as `C:` maps to (`\Device\HarddiskVolume4`).
fn dos_device(drive: &str) -> io::Result<String> {
    let name = wide(drive);
    let mut buffer = vec![0u16; 512];
    // SAFETY: `name` is NUL-terminated and outlives the call; `buffer` is a writable slice.
    let written = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut buffer)) } as usize;
    if written == 0 {
        return Err(io::Error::last_os_error());
    }
    // The answer may hold several strings; the first one is the current mapping.
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(written.min(buffer.len()));
    Ok(String::from_utf16_lossy(buffer.get(..end).unwrap_or_default()))
}

/// Drive letters and the devices behind them, to show the driver's paths the way people write them.
#[derive(Clone, Debug, Default)]
pub struct Volumes {
    /// (`\device\harddiskvolume4\`, `C:\`), device part in lower case.
    map: Vec<(String, String)>,
}

impl Volumes {
    /// Reads the current drive letters.
    pub fn load() -> Self {
        let map = ('A'..='Z')
            .filter_map(|letter| {
                let drive = format!("{letter}:");
                let device = dos_device(&drive).ok()?;
                Some((format!("{}\\", device.to_lowercase()), format!("{drive}\\")))
            })
            .collect();
        Self { map }
    }

    /// `\Device\HarddiskVolume4\dir\app.exe` as `C:\dir\app.exe`. A path on a volume without a
    /// drive letter comes back unchanged.
    pub fn to_dos(&self, device_path: &str) -> PathBuf {
        let lower = device_path.to_lowercase();
        for (device, drive) in &self.map {
            if lower.starts_with(device.as_str())
                && let Some(rest) = device_path.get(device.len()..)
            {
                return PathBuf::from(format!("{drive}{rest}"));
            }
        }
        PathBuf::from(device_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_path_maps_back_to_the_path_it_came_from() {
        let exe = std::env::current_exe().unwrap();
        let device = device_path(&exe).unwrap();
        let device = device.to_string_lossy();
        assert!(device.starts_with(r"\Device\"), "{device}");
        let back = Volumes::load().to_dos(&device);
        assert_eq!(
            back.to_string_lossy().to_lowercase(),
            fs::canonicalize(&exe).unwrap().to_string_lossy().trim_start_matches(r"\\?\").to_lowercase()
        );
    }

    #[test]
    fn a_missing_file_still_gets_a_device_path_and_a_relative_one_is_refused() {
        let exe = std::env::current_exe().unwrap();
        let missing = exe.with_file_name("no-such-program-7f3a.exe");
        let device = device_path(&missing).unwrap();
        assert!(device.to_string_lossy().ends_with("no-such-program-7f3a.exe"));
        assert!(device.to_string_lossy().starts_with(r"\Device\"));
        assert!(device_path(Path::new("relative.exe")).is_err());
    }
}
