//! Running applications, packaged (Store) applications, executable icons and descriptions.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use windows::ApplicationModel::Package;
use windows::Management::Deployment::PackageManager;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, S_OK};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
use windows::Win32::UI::Shell::{SHDefExtractIconW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumWindows, FindWindowExW, GWL_EXSTYLE, GetClassNameW, GetIconInfo, GetWindowLongW, GetWindowTextW, GetWindowThreadProcessId,
    HICON, ICONINFO, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

use crate::util::{ComGuard, from_wide, os_from_wide, wide, windows_dir};

/// `FILE_ATTRIBUTE_DIRECTORY`.
const ATTR_DIRECTORY: u32 = 0x10;
/// `FILE_ATTRIBUTE_REPARSE_POINT`: junctions, symbolic links, cloud placeholders, app execution aliases.
const ATTR_REPARSE_POINT: u32 = 0x400;
/// How many folder levels below a folder rule's folder are searched.
const FOLDER_DEPTH: usize = 16;
/// Most programs one folder rule stands for.
const FOLDER_PROGRAMS: usize = 2000;
/// Upper bound on directory entries one executable search looks at, so that a huge tree cannot stall the caller.
const MAX_ENTRIES_VISITED: usize = 200_000;
/// Windows' own folder at the root of every drive. Nobody may list it, administrators included, and it holds no programs.
const VOLUME_FOLDER: &str = "System Volume Information";
/// Window class of the frame that hosts a packaged (UWP) app's window on behalf of the app's own process.
const FRAME_CLASS: &str = "ApplicationFrameWindow";
/// Window class of a packaged (UWP) app's own window.
const CORE_WINDOW_CLASS: &str = "Windows.UI.Core.CoreWindow";

/// A program that is running right now: all processes of one executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    /// One representative process id (the lowest) for this executable.
    pub pid: u32,
    /// Full DOS path, e.g. `C:\Program Files\Mozilla Firefox\firefox.exe`.
    pub exe: PathBuf,
    /// The version-info FileDescription if non-empty, else the file stem.
    pub name: String,
    /// Title of a visible top-level window of this executable (the topmost one), if any.
    pub window_title: Option<String>,
    /// Whether the executable has a visible, titled, non-tool top-level window.
    pub has_window: bool,
    /// Number of processes with this executable path.
    pub instances: usize,
}

/// The running programs, one entry per distinct executable path (case-insensitive).
///
/// Apps with a visible, titled, non-tool top-level window come first, then background processes; each group is sorted by
/// name (case-insensitive). Processes whose path cannot be read are skipped, and so is anything under `%SystemRoot%`
/// (system32, SystemApps, ...) unless it has a visible window. The window of a packaged (UWP) app counts for the app's
/// own process, not for the frame host that draws it.
pub fn running_apps() -> Vec<RunningApp> {
    struct Group {
        pid: u32,
        exe: PathBuf,
        /// Z-order rank and title of the topmost window found so far.
        window: Option<(usize, String)>,
        instances: usize,
    }

    let windows = visible_windows();
    let mut groups: HashMap<String, Group> = HashMap::new();
    for pid in process_ids() {
        let Some(exe) = process_image(pid) else { continue };
        let key = exe.to_string_lossy().to_lowercase();
        let group = groups.entry(key).or_insert_with(|| Group { pid, exe, window: None, instances: 0 });
        group.pid = group.pid.min(pid);
        group.instances += 1;
        if let Some((rank, title)) = windows.get(&pid)
            && group.window.as_ref().is_none_or(|(best, _)| rank < best)
        {
            group.window = Some((*rank, title.clone()));
        }
    }

    let system_root = PathBuf::from(windows_dir().to_string_lossy().to_lowercase());
    let mut apps: Vec<RunningApp> = groups
        .into_iter()
        .filter(|(key, group)| group.window.is_some() || !Path::new(key).starts_with(&system_root))
        .map(|(_, group)| {
            let name =
                file_description(&group.exe).unwrap_or_else(|| group.exe.file_stem().unwrap_or(group.exe.as_os_str()).to_string_lossy().into_owned());
            let window_title = group.window.map(|(_, title)| title);
            RunningApp { pid: group.pid, name, has_window: window_title.is_some(), window_title, instances: group.instances, exe: group.exe }
        })
        .collect();
    apps.sort_by_cached_key(|app| (!app.has_window, app.name.to_lowercase(), app.exe.to_string_lossy().to_lowercase()));
    apps
}

/// Closes a kernel handle when dropped.
struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        // SAFETY: the guard owns this handle, which was returned open by the API that created it.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The ids of all processes, except the idle process.
fn process_ids() -> Vec<u32> {
    let mut pids = Vec::new();
    // SAFETY: no pointers are passed; the returned handle is owned by the guard.
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return pids };
    let snapshot = HandleGuard(snapshot);
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    // SAFETY: the snapshot handle is open and `entry` is a valid PROCESSENTRY32W with `dwSize` set.
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
    while more {
        if entry.th32ProcessID != 0 {
            pids.push(entry.th32ProcessID);
        }
        // SAFETY: as for `Process32FirstW` above.
        more = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
    }
    pids
}

/// The full DOS path of a process's executable, if this process may read it.
fn process_image(pid: u32) -> Option<PathBuf> {
    // SAFETY: no pointers are passed; the returned handle is owned by the guard.
    let process = HandleGuard(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    for capacity in [520usize, 32_768] {
        let mut buf = vec![0u16; capacity];
        let mut len = capacity as u32;
        // SAFETY: the handle is open, `buf` is valid for `len` UTF-16 units and `len` is a valid in/out pointer.
        if unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok() {
            let path = buf.get(..len as usize)?;
            return (!path.is_empty()).then(|| PathBuf::from(os_from_wide(path)));
        }
    }
    None
}

/// What [`visible_windows`] gathers: process id and title of every qualifying window, topmost first.
type WindowList = Vec<(u32, String)>;

/// For every process with a visible, titled, non-tool top-level window: the Z-order rank (0 = topmost) and title of its topmost one.
fn visible_windows() -> HashMap<u32, (usize, String)> {
    let mut list = WindowList::new();
    // SAFETY: the callback only uses `lparam` as the `WindowList` it points to, which outlives this synchronous call.
    let _ = unsafe { EnumWindows(Some(collect_window), LPARAM(&raw mut list as isize)) };
    let mut by_pid = HashMap::new();
    for (rank, (pid, title)) in list.into_iter().enumerate() {
        by_pid.entry(pid).or_insert((rank, title));
    }
    by_pid
}

/// `EnumWindows` callback: appends `(pid, title)` of a qualifying window to the `WindowList` behind `lparam`.
unsafe extern "system" fn collect_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    const CONTINUE: BOOL = BOOL(1);
    // SAFETY: `visible_windows` passes a pointer to its `WindowList`, valid and not otherwise accessed during the enumeration.
    let list = unsafe { &mut *(lparam.0 as *mut WindowList) };
    // SAFETY: `hwnd` is the window handle handed to the callback; a window that has gone away since only makes the calls fail.
    let (visible, ex_style) = unsafe { (IsWindowVisible(hwnd).as_bool(), GetWindowLongW(hwnd, GWL_EXSTYLE) as u32) };
    if !visible || ex_style & WS_EX_TOOLWINDOW.0 != 0 {
        return CONTINUE;
    }
    let mut buf = [0u16; 512];
    // SAFETY: the buffer is valid for its length; for another process's window this reads the stored caption without messaging it.
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    let title = buf.get(..len).map(String::from_utf16_lossy).unwrap_or_default();
    let title = title.trim();
    if title.is_empty() {
        return CONTINUE;
    }

    let class = window_class(hwnd);
    let owner = if class == FRAME_CLASS {
        // A frame without the app's window inside is a leftover of a closed or suspended app.
        // SAFETY: `hwnd` is a window handle and the class name is a NUL-terminated literal.
        match unsafe { FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()) } {
            Ok(core_window) => core_window,
            Err(_) => return CONTINUE,
        }
    } else if class == CORE_WINDOW_CLASS && is_cloaked(hwnd) {
        // The window of a suspended app, or one that its frame shows on another desktop.
        return CONTINUE;
    } else {
        hwnd
    };
    let mut pid = 0u32;
    // SAFETY: `owner` is a window handle and `pid` a valid out pointer.
    unsafe { GetWindowThreadProcessId(owner, Some(&mut pid)) };
    if pid != 0 {
        list.push((pid, title.to_owned()));
    }
    CONTINUE
}

/// The window class name of `hwnd` (empty on failure).
fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: the buffer is valid for its length, which the wrapper passes along.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    buf.get(..len).map(String::from_utf16_lossy).unwrap_or_default()
}

/// Whether the compositor hides the window although it is "visible" (suspended packaged apps, other virtual desktops).
fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes one u32, and the pointer and size describe exactly that.
    let result = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32) };
    result.is_ok() && cloaked != 0
}

/// A packaged (MSIX/Store) application installed for the current user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreApp {
    /// Package family name: the id that stays the same across updates.
    pub family_name: String,
    /// Human-readable name of the package.
    pub display_name: String,
    /// Where the current version is installed (it changes with every update).
    pub install_dir: PathBuf,
    /// Every `.exe` under `install_dir` (recursive, at most 6 levels deep, at most 500), as full paths, sorted.
    pub exes: Vec<PathBuf>,
    /// Whether `exes` holds all of them: the search has limits, and a folder may be unreadable.
    pub complete: bool,
}

/// The programs found under a folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoundExes {
    /// Full paths, sorted.
    pub exes: Vec<PathBuf>,
    /// `false`: the search stopped at one of its limits, and there may be more.
    pub complete: bool,
    /// Whether a folder could not be read (no access, a failing drive), so that programs in it are missing.
    pub unreadable: bool,
}

/// The packaged (MSIX/Store) apps of the current user: no frameworks, no resource packages, at least one executable.
/// Sorted by display name (case-insensitive); one entry per family name.
pub fn store_apps() -> Vec<StoreApp> {
    let _com = ComGuard::new();
    let Ok(packages) = PackageManager::new().and_then(|manager| manager.FindPackagesByUserSecurityId(&HSTRING::new())) else { return Vec::new() };
    let mut seen = HashSet::new();
    let mut apps: Vec<StoreApp> =
        packages.into_iter().filter_map(|package| store_app_of(&package)).filter(|app| seen.insert(app.family_name.to_lowercase())).collect();
    apps.sort_by_cached_key(|app| (app.display_name.to_lowercase(), app.family_name.to_lowercase()));
    apps
}

/// The packaged app with this family name, if the current user has it (used to find it again after an update moved it).
pub fn store_app(family_name: &str) -> Option<StoreApp> {
    let _com = ComGuard::new();
    let packages = PackageManager::new()
        .and_then(|manager| manager.FindPackagesByUserSecurityIdPackageFamilyName(&HSTRING::new(), &HSTRING::from(family_name)))
        .ok()?;
    packages.into_iter().find_map(|package| store_app_of(&package))
}

/// Describes one package, or `None` if it is a framework or resource package, or has no executable.
fn store_app_of(package: &Package) -> Option<StoreApp> {
    if package.IsFramework().unwrap_or(true) || package.IsResourcePackage().unwrap_or(true) {
        return None;
    }
    let id = package.Id().ok()?;
    let family_name = id.FamilyName().ok()?.to_string_lossy();
    let install_dir = PathBuf::from(package.InstalledPath().ok()?.to_os_string());
    if family_name.is_empty() || install_dir.as_os_str().is_empty() {
        return None;
    }
    let FoundExes { exes, complete, unreadable } = find_exes(&install_dir, 6, 500);
    if exes.is_empty() {
        return None;
    }
    let display_name = package
        .DisplayName()
        .ok()
        .map(|name| name.to_string_lossy().trim().to_owned())
        .filter(|name| !name.is_empty() && !name.to_ascii_lowercase().starts_with("ms-resource:"))
        .or_else(|| id.Name().ok().map(|name| name.to_string_lossy()))
        .unwrap_or_else(|| family_name.clone());
    Some(StoreApp { family_name, display_name, install_dir, exes, complete: complete && !unreadable })
}

/// Every `.exe` under `dir` (recursive; reparse points are not followed), within limits: the
/// result says whether one was reached, and whether a folder could not be read.
pub fn exes_in(dir: &Path) -> FoundExes {
    find_exes(dir, FOLDER_DEPTH, FOLDER_PROGRAMS)
}

/// Breadth-first search for `.exe` files, so that a cut-off result holds the files nearest to `dir`.
/// `max_depth` counts directory levels below `dir`; subdirectories that are reparse points are not entered.
fn find_exes(dir: &Path, max_depth: usize, max_files: usize) -> FoundExes {
    let mut found = Vec::new();
    let mut complete = true;
    let mut unreadable = false;
    let mut visited = 0usize;
    let mut queue = VecDeque::from([(dir.to_path_buf(), 0usize)]);
    'search: while let Some((current, depth)) = queue.pop_front() {
        let entries = match std::fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) => {
                // A folder that was deleted during the search holds nothing to miss.
                unreadable |= error.kind() != std::io::ErrorKind::NotFound;
                continue;
            }
        };
        for entry in entries {
            // The listing ends after an error (a drive that was unplugged, say).
            let Ok(entry) = entry else {
                unreadable = true;
                break;
            };
            visited += 1;
            if visited > MAX_ENTRIES_VISITED {
                complete = false;
                break 'search;
            }
            // On Windows this comes from the directory listing itself and describes the entry, not a link's target.
            let Ok(metadata) = entry.metadata() else { continue };
            let attributes = metadata.file_attributes();
            if attributes & ATTR_DIRECTORY != 0 {
                let of_windows = || current.parent().is_none() && entry.file_name().eq_ignore_ascii_case(VOLUME_FOLDER);
                if attributes & ATTR_REPARSE_POINT == 0 && !of_windows() {
                    if depth < max_depth {
                        queue.push_back((entry.path(), depth + 1));
                    } else {
                        complete = false;
                    }
                }
            } else if entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe")) {
                if found.len() >= max_files {
                    complete = false;
                    break 'search;
                }
                found.push(entry.path());
            }
        }
    }
    found.sort();
    FoundExes { exes: found, complete, unreadable }
}

/// The version-info FileDescription of an executable (in its first listed language), trimmed; `None` if absent or empty.
pub fn file_description(path: &Path) -> Option<String> {
    let path = wide(path.as_os_str());
    let path = PCWSTR(path.as_ptr());
    // SAFETY: `path` is NUL-terminated and outlives the call.
    let size = unsafe { GetFileVersionInfoSizeW(path, None) };
    if size == 0 {
        return None;
    }
    let mut block = vec![0u8; size as usize];
    // SAFETY: `block` is valid for writes of `size` bytes; `path` as above.
    unsafe { GetFileVersionInfoW(path, None, size, block.as_mut_ptr().cast()) }.ok()?;

    // Language and code page pairs: those the file lists, then the usual ones for files that list none.
    let mut languages: Vec<(u16, u16)> = version_value(&block, w!("\\VarFileInfo\\Translation"), 1)
        .map(|bytes| bytes.as_chunks::<4>().0.iter().map(|&[l0, l1, c0, c1]| (u16::from_le_bytes([l0, l1]), u16::from_le_bytes([c0, c1]))).collect())
        .unwrap_or_default();
    languages.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
    languages.into_iter().find_map(|(language, code_page)| {
        let key = HSTRING::from(format!("\\StringFileInfo\\{language:04x}{code_page:04x}\\FileDescription"));
        let bytes = version_value(&block, PCWSTR(key.as_ptr()), 2)?;
        let text: Vec<u16> = bytes.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect();
        let text = from_wide(&text);
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    })
}

/// The bytes of one value in a version-info block. `unit` is the size in bytes of what the value's length counts:
/// 1 for binary values, 2 (UTF-16 units) for strings. The range is checked against the block's bounds, so a malformed
/// resource cannot make this read outside `block`.
fn version_value(block: &[u8], key: PCWSTR, unit: usize) -> Option<&[u8]> {
    let mut value: *mut c_void = std::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: `block` was filled by GetFileVersionInfoW, `key` is NUL-terminated, and both out pointers are valid.
    let found = unsafe { VerQueryValueW(block.as_ptr().cast(), key, &mut value, &mut len) }.as_bool();
    if !found || value.is_null() || len == 0 {
        return None;
    }
    // The value lies inside the block: turn the pointer into an offset and let the slice check the bounds.
    let start = (value as usize).checked_sub(block.as_ptr() as usize)?;
    block.get(start..start.checked_add((len as usize).checked_mul(unit)?)?)
}

/// An image as straight (non-premultiplied) RGBA bytes, row-major, top-down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// `width * height * 4` bytes: red, green, blue, alpha per pixel.
    pub pixels: Vec<u8>,
}

/// The file's icon at about `size` pixels (32 or 48 typical): the first icon in the file itself, else the icon the shell shows for it.
pub fn exe_icon(path: &Path, size: u32) -> Option<Rgba> {
    // The shell may load icon handlers, which need COM.
    let _com = ComGuard::new();
    let icon = load_icon(path, size.clamp(8, 256))?;
    icon_pixels(icon.0)
}

/// Destroys an icon when dropped.
struct IconGuard(HICON);

impl Drop for IconGuard {
    fn drop(&mut self) {
        // SAFETY: the guard owns this icon, which the shell created for us.
        let _ = unsafe { DestroyIcon(self.0) };
    }
}

/// Deletes a bitmap when dropped (a null bitmap is left alone).
struct BitmapGuard(HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the guard owns this bitmap (GetIconInfo hands out copies) and it is not selected into any DC.
            let _ = unsafe { DeleteObject(HGDIOBJ(self.0.0)) };
        }
    }
}

/// The screen's device context, released when dropped.
struct ScreenDc(HDC);

impl ScreenDc {
    fn get() -> Option<Self> {
        // SAFETY: no pointers are passed; a null window asks for the screen DC.
        let dc = unsafe { GetDC(None) };
        (!dc.is_invalid()).then_some(Self(dc))
    }
}

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: the DC came from `GetDC(None)` and is released exactly once.
        unsafe { ReleaseDC(None, self.0) };
    }
}

/// Loads the first icon of `path` at `size` pixels, or failing that the icon the shell associates with the file.
fn load_icon(path: &Path, size: u32) -> Option<IconGuard> {
    let path = wide(path.as_os_str());
    let path = PCWSTR(path.as_ptr());
    let mut icon = HICON::default();
    // SAFETY: `path` is NUL-terminated and outlives the call; `icon` is a valid out pointer. The low word of the last argument is the large icon's size.
    let result = unsafe { SHDefExtractIconW(path, 0, 0, Some(&mut icon), None, size) };
    if result == S_OK && !icon.is_invalid() {
        return Some(IconGuard(icon));
    }
    let mut info = SHFILEINFOW::default();
    // SAFETY: `path` as above; `info` is a valid SHFILEINFOW and its size is passed along.
    let found =
        unsafe { SHGetFileInfoW(path, FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON) };
    (found != 0 && !info.hIcon.is_invalid()).then_some(IconGuard(info.hIcon))
}

/// Converts an icon to straight RGBA.
fn icon_pixels(icon: HICON) -> Option<Rgba> {
    let mut info = ICONINFO::default();
    // SAFETY: `icon` is a live icon handle and `info` a valid out pointer; the two bitmaps it returns are owned by the guards below.
    unsafe { GetIconInfo(icon, &mut info) }.ok()?;
    let color = BitmapGuard(info.hbmColor);
    let mask = BitmapGuard(info.hbmMask);
    let dc = ScreenDc::get()?;

    if color.0.is_invalid() {
        // A monochrome icon: the mask bitmap holds the AND mask on top of the XOR mask.
        let (width, double_height) = bitmap_size(mask.0)?;
        let height = double_height / 2;
        let bits = bitmap_bgra(&dc, mask.0, width, double_height)?;
        let (and_mask, xor_mask) = bits.split_at_checked((width * height * 4) as usize)?;
        let pixels = and_mask
            .as_chunks::<4>()
            .0
            .iter()
            .zip(xor_mask.as_chunks::<4>().0)
            .flat_map(|(and, xor)| {
                let (transparent, white) = (and[0] != 0, xor[0] != 0);
                let value = if white { 255 } else { 0 };
                // AND set and XOR clear leaves the background untouched; AND set and XOR set inverts it, shown here as opaque white.
                [value, value, value, if transparent && !white { 0 } else { 255 }]
            })
            .collect();
        return Some(Rgba { width, height, pixels });
    }

    let (width, height) = bitmap_size(color.0)?;
    let mut pixels = bitmap_bgra(&dc, color.0, width, height)?;
    let has_alpha = pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
    // Without an alpha channel the mask decides: white in the mask is transparent. Without a readable mask the icon is opaque.
    let mask_bits = if has_alpha { None } else { bitmap_bgra(&dc, mask.0, width, height) };
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        // BGRA to RGBA; the indexes are in bounds of the four-byte pixel.
        pixel.swap(0, 2);
        if !has_alpha {
            let transparent = mask_bits.as_ref().and_then(|bits| bits.get(index * 4)).is_some_and(|&b| b != 0);
            pixel[3] = if transparent { 0 } else { 255 };
        }
    }
    Some(Rgba { width, height, pixels })
}

/// Width and height of a bitmap, if they are sane for an icon.
fn bitmap_size(bitmap: HBITMAP) -> Option<(u32, u32)> {
    let mut info = BITMAP::default();
    // SAFETY: the pointer and the size describe exactly one BITMAP for GetObjectW to fill.
    let written = unsafe { GetObjectW(HGDIOBJ(bitmap.0), size_of::<BITMAP>() as i32, Some((&raw mut info).cast())) };
    let range = 1..=2048;
    (written != 0 && range.contains(&info.bmWidth) && range.contains(&info.bmHeight)).then_some((info.bmWidth as u32, info.bmHeight as u32))
}

/// The bitmap's pixels as 32-bit BGRA rows, top-down. Monochrome bitmaps come out as black and white.
fn bitmap_bgra(dc: &ScreenDc, bitmap: HBITMAP, width: u32, height: u32) -> Option<Vec<u8>> {
    if bitmap.is_invalid() {
        return None;
    }
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        // Negative: top-down rows.
        biHeight: -(height as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut info = BITMAPINFO { bmiHeader: header, ..Default::default() };
    let mut bits = vec![0u8; (width as usize).checked_mul(height as usize)?.checked_mul(4)?];
    // SAFETY: `bits` holds `height` rows of `width` 32-bit pixels, which is what the header asks for (32-bit BI_RGB has no
    // colour table, so BITMAPINFO is large enough); the DC is live and the bitmap is not selected into any DC.
    let rows = unsafe { GetDIBits(dc.0, bitmap, 0, height, Some(bits.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS) };
    (rows == height as i32).then_some(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_cannot_be_listed_is_reported_and_one_that_is_gone_is_not() {
        // Listing a file fails like listing a folder without access: with something else than "not found".
        let file = std::env::current_exe().expect("own path");
        assert_eq!(exes_in(&file), FoundExes { exes: Vec::new(), complete: true, unreadable: true });
        assert_eq!(exes_in(&file.with_file_name("no such folder")), FoundExes { exes: Vec::new(), complete: true, unreadable: false });
    }
}
