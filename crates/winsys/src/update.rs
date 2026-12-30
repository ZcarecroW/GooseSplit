//! Updates from the project's GitHub releases: which version is the newest, fetching and checking
//! its installer, and handing over to it.
//!
//! What an update is trusted on: the release and its files come over HTTPS from github.com, with
//! Windows checking the certificates. The installer must have the SHA-256 that the release's
//! `SHA256SUMS.txt` gives for it. It is saved in the installation folder, where only
//! administrators can write, so nothing else can swap it before Windows Installer runs it. An
//! update is as trustworthy as the GitHub repository it comes from, as a manual download is.
//!
//! Only a copy installed with the MSI updates itself. A portable copy hears about new versions;
//! the user downloads them.

use std::ffi::c_void;
use std::fmt;
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

use crate::http::{self, Get};
use crate::util::windows_dir;

/// Where the releases are published.
pub const RELEASES_PAGE: &str = "https://github.com/ZcarecroW/GooseSplit/releases";
/// GitHub's description of the newest release (drafts and pre-releases are never "latest").
const LATEST: &str = "https://api.github.com/repos/ZcarecroW/GooseSplit/releases/latest";
/// Every release file's address starts like this, followed by the tag and the file name.
const DOWNLOADS: &str = "https://github.com/ZcarecroW/GooseSplit/releases/download/";
const SUMS: &str = "SHA256SUMS.txt";
/// The folder the MSI installs into, under Program Files.
const APP_FOLDER: &str = "GooseSplit";
/// The installation folder's subfolder for downloaded installers and the update helper.
const UPDATES: &str = "updates";
/// The update helper: a copy of the app's own executable, run from [`UPDATES`].
const HELPER: &str = "goosesplit-updater.exe";
const MAX_RELEASE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SUMS_BYTES: u64 = 64 * 1024;
const MAX_INSTALLER_BYTES: u64 = 256 * 1024 * 1024;
/// Release notes longer than this are cut.
const MAX_NOTES_CHARS: usize = 4000;
const TIMEOUT: Duration = Duration::from_secs(30);

/// A release version: `major.minor.patch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// `0.1.2` or `v0.1.2`. Pre-releases (`0.2.0-beta`) and anything else are `None`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts =
            text.split('.').map(|part| (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())).then(|| part.parse().ok()).flatten());
        let version = Version { major: parts.next()??, minor: parts.next()??, patch: parts.next()?? };
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// One file of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// The newest release, with the two files an update needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The release's page, for people.
    pub page: String,
    /// What changed, as the release describes it (Markdown).
    pub notes: String,
    pub installer: Asset,
    pub sums: Asset,
}

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// The installer's file name for a version, as `packaging/windows/package.ps1` names it.
pub fn installer_name(version: Version) -> String {
    format!("goosesplit-{version}-windows-x64.msi")
}

/// Reads GitHub's description of a release. Refuses one that is not a published release of
/// this project, lacks the installer or the checksum list, or points anywhere else.
pub fn parse_release(json: &[u8]) -> Result<Release, String> {
    let raw: RawRelease = serde_json::from_slice(json).map_err(|error| format!("GitHub's answer could not be read: {error}"))?;
    if raw.draft || raw.prerelease {
        return Err("The newest release is not a published one.".to_owned());
    }
    let version = Version::parse(&raw.tag_name).ok_or_else(|| format!("The newest release has a tag that is not a version: {}", raw.tag_name))?;
    let asset = |name: &str| -> Result<Asset, String> {
        let found = raw.assets.iter().find(|asset| asset.name == name).ok_or_else(|| format!("The release {version} has no file {name}."))?;
        // Exactly where this project's release files live, nothing else.
        let expected = format!("{DOWNLOADS}{}/{name}", raw.tag_name);
        if found.browser_download_url != expected {
            return Err(format!("The release file {name} is not where this project's files are."));
        }
        Ok(Asset { name: name.to_owned(), url: expected, size: found.size })
    };
    let installer = asset(&installer_name(version))?;
    let sums = asset(SUMS)?;
    let page = if raw.html_url.starts_with(&format!("{RELEASES_PAGE}/")) { raw.html_url } else { RELEASES_PAGE.to_owned() };
    let notes = raw.body.unwrap_or_default().chars().take(MAX_NOTES_CHARS).collect();
    Ok(Release { version, page, notes, installer, sums })
}

/// The SHA-256 that a `SHA256SUMS.txt` gives for `name` (lines of `<hex>  <name>`).
pub fn expected_sha256(sums: &str, name: &str) -> Option<[u8; 32]> {
    sums.lines().find_map(|line| {
        let (hex, file) = line.trim().split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        if file != name || hex.len() != 64 {
            return None;
        }
        let mut digest = [0u8; 32];
        for (byte, pair) in digest.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(digest)
    })
}

fn user_agent(current: &str) -> String {
    format!("GooseSplit/{current}")
}

fn fetch(url: &str, current: &str, limit: u64, headers: &[(&str, &str)], cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let agent = user_agent(current);
    let mut body = Vec::new();
    http::get(&Get { url, agent: &agent, headers, limit, timeout: TIMEOUT }, &mut body, cancel, &mut |_, _| {})?;
    Ok(body)
}

/// Asks GitHub for the newest release. `current` is this app's version, for the user agent.
pub fn check(current: &str) -> Result<Release, String> {
    let headers = [("Accept", "application/vnd.github+json"), ("X-GitHub-Api-Version", "2022-11-28")];
    let body = fetch(LATEST, current, MAX_RELEASE_BYTES, &headers, &AtomicBool::new(false))?;
    parse_release(&body)
}

/// The folder this copy of the app was installed to by the MSI, or `None` for a portable copy
/// (or one run from anywhere else). Only an installed copy updates itself.
pub fn installed_folder() -> Option<PathBuf> {
    let folder = std::env::current_exe().ok()?.parent()?.to_owned();
    let expected = program_files()?.join(APP_FOLDER);
    folder.as_os_str().eq_ignore_ascii_case(expected.as_os_str()).then_some(folder)
}

/// The Program Files folder, where only administrators can write.
pub(crate) fn program_files() -> Option<PathBuf> {
    // SAFETY: a known folder id and no token; the returned string is freed below.
    let path = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None) }.ok()?;
    // SAFETY: Windows returned a valid NUL-terminated string.
    let program_files = unsafe { path.to_string() }.ok();
    // SAFETY: the string was allocated by the call above and is freed once.
    unsafe { CoTaskMemFree(Some(path.0 as *const c_void)) };
    program_files.map(PathBuf::from)
}

/// The subfolder of the installation folder `folder` for files that an elevated process will use.
/// [`clean_up`] empties it, and the MSI removes it when the app is uninstalled.
pub(crate) fn updates_folder(folder: &Path) -> PathBuf {
    folder.join(UPDATES)
}

/// Writes through to a file and hashes what passes.
struct Hashing<W> {
    inner: W,
    hasher: Sha256,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(bytes.get(..written).unwrap_or_default());
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Downloads the release's installer into `folder\updates` and checks it against the release's
/// checksum list. `progress` hears the bytes so far and the expected total. Returns the
/// installer's path; a file that does not match is deleted.
pub fn download(release: &Release, folder: &Path, current: &str, cancel: &AtomicBool, progress: &mut dyn FnMut(u64, u64)) -> Result<PathBuf, String> {
    let sums = fetch(&release.sums.url, current, MAX_SUMS_BYTES, &[], cancel)?;
    let sums = String::from_utf8_lossy(&sums);
    let expected = expected_sha256(&sums, &release.installer.name).ok_or("The release's checksum list does not name the installer.")?;

    let updates = updates_folder(folder);
    std::fs::create_dir_all(&updates).map_err(|error| format!("The folder {} could not be made: {error}", updates.display()))?;
    let target = updates.join(&release.installer.name);
    let partial = updates.join(format!("{}.part", release.installer.name));
    // Nobody else may write or delete the file while it is written.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .open(&partial)
        .map_err(|error| format!("The installer could not be saved: {error}"))?;
    let mut sink = Hashing { inner: io::BufWriter::new(file), hasher: Sha256::new() };
    let agent = user_agent(current);
    let total = release.installer.size;
    let request = Get { url: &release.installer.url, agent: &agent, headers: &[], limit: MAX_INSTALLER_BYTES, timeout: TIMEOUT };
    let fetched = http::get(&request, &mut sink, cancel, &mut |done, announced| progress(done, announced.unwrap_or(total))).and_then(|_| {
        sink.flush().map_err(|error| format!("The installer could not be saved: {error}"))?;
        Ok(())
    });
    let Hashing { inner, hasher } = sink;
    drop(inner);
    let outcome = fetched.and_then(|()| {
        if hasher.finalize().as_slice() == expected {
            Ok(())
        } else {
            Err("The downloaded installer does not match the release's checksum. It was deleted.".to_owned())
        }
    });
    if let Err(error) = outcome {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    std::fs::rename(&partial, &target).map_err(|error| format!("The installer could not be saved: {error}"))?;
    Ok(target)
}

/// Hands over to the update helper: a copy of this executable, run from `folder\updates`, that
/// waits for this app to close, runs the installer and starts the new version (`--minimized`
/// when `minimized`). The caller closes the app right after.
pub fn start(installer: &Path, folder: &Path, minimized: bool) -> Result<(), String> {
    let helper = updates_folder(folder).join(HELPER);
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    std::fs::copy(&exe, &helper).map_err(|error| format!("The update helper could not be prepared: {error}"))?;
    let mut command = std::process::Command::new(&helper);
    command.arg("--apply-update").arg(installer);
    if minimized {
        command.arg("--minimized");
    }
    command.spawn().map(drop).map_err(|error| format!("The update helper could not be started: {error}"))
}

/// For the update helper: whether `installer` is an installer in the helper's own folder, so
/// the helper runs nothing it was not meant to.
pub fn is_staged_installer(installer: &Path) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let msi = installer.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("msi"));
    let beside = |a: Option<&Path>, b: Option<&Path>| a.zip(b).is_some_and(|(a, b)| a.as_os_str().eq_ignore_ascii_case(b.as_os_str()));
    msi && beside(installer.parent(), exe.parent())
}

/// Runs Windows Installer on `installer` without any window and waits. Returns its exit code;
/// see [`installer_succeeded`]. The log goes to `log`.
pub fn run_installer(installer: &Path, log: &Path) -> Result<u32, String> {
    let msiexec = windows_dir().join("System32").join("msiexec.exe");
    let status = std::process::Command::new(msiexec)
        .arg("/i")
        .arg(installer)
        .args(["/qn", "/norestart", "/l*v"])
        .arg(log)
        .status()
        .map_err(|error| format!("Windows Installer could not be started: {error}"))?;
    Ok(status.code().map_or(u32::MAX, |code| code as u32))
}

/// Whether a Windows Installer exit code means the update is in place (0; or 1641 and 3010:
/// done, a restart finishes it).
pub fn installer_succeeded(code: u32) -> bool {
    matches!(code, 0 | 1641 | 3010)
}

/// The installer log the helper writes.
pub fn installer_log(folder: &Path) -> PathBuf {
    updates_folder(folder).join("install.log")
}

/// Removes downloaded installers, the helper from an earlier update and anything else left in
/// the `updates` folder, except the installer log. Files in use (the helper
/// that just started this app) stay until the next start.
pub fn clean_up(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(updates_folder(folder)) else { return };
    for entry in entries.flatten() {
        let keep = entry.file_name().eq_ignore_ascii_case("install.log");
        if !keep && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release_json(tag: &str, assets: &[(&str, &str)]) -> Vec<u8> {
        let assets: Vec<serde_json::Value> =
            assets.iter().map(|(name, url)| serde_json::json!({ "name": name, "browser_download_url": url, "size": 123 })).collect();
        serde_json::to_vec(&serde_json::json!({
            "tag_name": tag, "html_url": format!("{RELEASES_PAGE}/tag/{tag}"), "body": "Notes", "draft": false, "prerelease": false, "assets": assets,
        }))
        .unwrap()
    }

    #[test]
    fn versions_compare_by_number_and_pre_releases_are_not_versions() {
        let version = |text| Version::parse(text).unwrap();
        assert!(version("v0.10.0") > version("0.9.9"));
        assert!(version("1.0.0") > version("v0.99.99"));
        assert_eq!(version("v0.1.2").to_string(), "0.1.2");
        for refused in ["0.2.0-beta", "0.2", "0.2.0.1", "v", "x.1.2", "0..1", "+1.2.3", "0.1.2 "] {
            assert_eq!(Version::parse(refused), None, "{refused}");
        }
    }

    #[test]
    fn a_release_is_taken_only_with_the_installer_and_the_checksums_at_this_projects_addresses() {
        let msi = "goosesplit-0.2.0-windows-x64.msi";
        let at = |name: &str| format!("{DOWNLOADS}v0.2.0/{name}");
        let good = release_json("v0.2.0", &[(msi, &at(msi)), (SUMS, &at(SUMS)), ("goosesplit-0.2.0-windows-x64-portable.zip", "x")]);
        let release = parse_release(&good).unwrap();
        assert_eq!(release.version, Version { major: 0, minor: 2, patch: 0 });
        assert_eq!(release.installer.url, at(msi));
        assert!(release.page.starts_with(RELEASES_PAGE));

        // No installer; an installer elsewhere; a tag that is no version.
        assert!(parse_release(&release_json("v0.2.0", &[(SUMS, &at(SUMS))])).is_err());
        let elsewhere = release_json("v0.2.0", &[(msi, "https://github.com/someone/else/releases/download/v0.2.0/x.msi"), (SUMS, &at(SUMS))]);
        assert!(parse_release(&elsewhere).is_err());
        assert!(parse_release(&release_json("nightly", &[(msi, &at(msi)), (SUMS, &at(SUMS))])).is_err());
        assert!(parse_release(b"<html>rate limited</html>").is_err());
    }

    #[test]
    fn the_checksum_list_gives_the_hash_of_the_named_file_only() {
        let hash = "819bf460".repeat(8);
        let sums = format!("{}  goosesplit-0.1.1-windows-x64-portable.zip\n{hash}  goosesplit-0.1.1-windows-x64.msi\n", "00".repeat(32));
        let digest = expected_sha256(&sums, "goosesplit-0.1.1-windows-x64.msi").unwrap();
        assert_eq!(digest[..4], [0x81, 0x9b, 0xf4, 0x60]);
        assert_eq!(expected_sha256(&sums, "goosesplit-0.1.1-windows-x64.ms"), None);
        assert_eq!(expected_sha256("zz  a.msi", "a.msi"), None);
    }
}
