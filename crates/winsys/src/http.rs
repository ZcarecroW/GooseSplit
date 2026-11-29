//! HTTPS requests through WinHTTP: Windows' own HTTP stack, with its certificate checks, its
//! proxy settings and no TLS library of our own.
//!
//! Only `GET` over `https://`, synchronous, for the update check and the installer download.
//! Redirects are followed (GitHub sends release files from another host), never from HTTPS to
//! plain HTTP.

use std::ffi::c_void;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_CONTENT_LENGTH,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::{PCWSTR, w};

use crate::util::wide;

/// Bytes read from the network at a time.
const CHUNK: usize = 64 * 1024;

/// A WinHTTP handle, closed when dropped.
struct Internet(*mut c_void);

impl Internet {
    /// Takes ownership of a handle a WinHTTP call returned; null means that call failed.
    fn new(handle: *mut c_void) -> Result<Self, String> {
        if handle.is_null() { Err(describe(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))) } else { Ok(Self(handle)) }
    }
}

impl Drop for Internet {
    fn drop(&mut self) {
        // SAFETY: the handle came from WinHTTP, is owned by this guard and is closed exactly once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// What a WinHTTP error code means, in a sentence.
fn describe(code: i32) -> String {
    let text = match code {
        12002 => "The server did not answer in time.",
        12007 => "The server's name could not be found.",
        12029 => "No connection to the server could be made.",
        12030 => "The connection was cut.",
        12152 => "The server sent an answer that is not HTTP.",
        12175 => "The secure connection failed: the server's certificate or TLS was not accepted.",
        12156 | 12180 => "The proxy refused the connection.",
        _ => "The request failed.",
    };
    format!("{text} (WinHTTP error {code})")
}

fn failed(error: &windows::core::Error) -> String {
    // WinHTTP's errors come wrapped as HRESULT_FROM_WIN32.
    describe(error.code().0 & 0xffff)
}

/// `https://host/path` as host and path. Anything else (another scheme, a port, user
/// information) is refused: the callers only ever ask fixed HTTPS addresses.
pub(crate) fn split_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let slash = rest.find('/')?;
    let (host, path) = rest.split_at(slash);
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '-';
    (!host.is_empty() && host.chars().all(plain) && !path.chars().any(|c| c.is_whitespace() || c.is_control())).then_some((host, path))
}

/// What to fetch and how.
pub struct Get<'a> {
    pub url: &'a str,
    /// The `User-Agent`: the product and its version, nothing about the user.
    pub agent: &'a str,
    /// Extra request headers, as `("Accept", "application/json")`.
    pub headers: &'a [(&'a str, &'a str)],
    /// A body longer than this is refused.
    pub limit: u64,
    pub timeout: Duration,
}

/// Fetches the URL and writes the body to `sink`. `progress` hears the bytes so far and the
/// length the server announced. Checked between chunks, `cancel` stops the transfer.
/// Returns the number of bytes written.
pub fn get(request: &Get<'_>, sink: &mut dyn Write, cancel: &AtomicBool, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<u64, String> {
    let (host, path) = split_url(request.url).ok_or_else(|| format!("Not an address this app fetches: {}", request.url))?;
    let (agent, host, path) = (wide(request.agent.as_ref()), wide(host.as_ref()), wide(path.as_ref()));
    // SAFETY: the agent string is NUL-terminated and outlives the call; null proxy strings mean "none given".
    let session =
        Internet::new(unsafe { WinHttpOpen(PCWSTR(agent.as_ptr()), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0) })?;
    let millis = i32::try_from(request.timeout.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: `session` is an open session handle.
    unsafe { WinHttpSetTimeouts(session.0, millis, millis, millis, millis) }.map_err(|error| failed(&error))?;
    // SAFETY: as above; the host string is NUL-terminated and outlives the call.
    let connection = Internet::new(unsafe { WinHttpConnect(session.0, PCWSTR(host.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT, 0) })?;
    // SAFETY: an open connection handle; the strings are NUL-terminated or null (HTTP/1.1, no referrer, any type).
    let handle = unsafe {
        WinHttpOpenRequest(connection.0, w!("GET"), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE)
    };
    let http = Internet::new(handle)?;
    for (name, value) in request.headers {
        let line: Vec<u16> = format!("{name}: {value}").encode_utf16().collect();
        // SAFETY: an open request handle; the slice carries its own length.
        unsafe { WinHttpAddRequestHeaders(http.0, &line, WINHTTP_ADDREQ_FLAG_ADD) }.map_err(|error| failed(&error))?;
    }
    // SAFETY: an open request handle; no extra headers or body.
    unsafe { WinHttpSendRequest(http.0, None, None, 0, 0, 0) }.map_err(|error| failed(&error))?;
    // SAFETY: as above, after a sent request.
    unsafe { WinHttpReceiveResponse(http.0, std::ptr::null_mut()) }.map_err(|error| failed(&error))?;

    let mut status = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `status` is a writable u32 and `size` says so; no header name or index is used.
    unsafe {
        WinHttpQueryHeaders(
            http.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
    }
    .map_err(|error| failed(&error))?;
    if status != 200 {
        return Err(format!("The server answered with HTTP status {status}."));
    }
    let mut length = 0u64;
    let mut size = size_of::<u64>() as u32;
    // SAFETY: as above, with a writable u64. The header may be missing (then the call fails).
    let announced = unsafe {
        WinHttpQueryHeaders(
            http.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
            PCWSTR::null(),
            Some((&raw mut length).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
    }
    .ok()
    .map(|()| length);
    if announced.is_some_and(|length| length > request.limit) {
        return Err(format!("The file is larger than expected ({length} bytes)."));
    }

    let mut buffer = vec![0u8; CHUNK];
    let mut total = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled.".to_owned());
        }
        let mut read = 0u32;
        // SAFETY: `buffer` is writable for its whole length, which is what is passed.
        unsafe { WinHttpReadData(http.0, buffer.as_mut_ptr().cast(), CHUNK as u32, &mut read) }.map_err(|error| failed(&error))?;
        let Some(chunk) = buffer.get(..read as usize).filter(|chunk| !chunk.is_empty()) else { break };
        total += chunk.len() as u64;
        if total > request.limit {
            return Err("The file is larger than expected.".to_owned());
        }
        sink.write_all(chunk).map_err(|error| format!("The download could not be saved: {error}"))?;
        progress(total, announced);
    }
    if announced.is_some_and(|length| length != total) {
        return Err("The download ended early.".to_owned());
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_https_addresses_are_fetched() {
        assert_eq!(split_url("https://api.github.com/repos/a/b/releases/latest"), Some(("api.github.com", "/repos/a/b/releases/latest")));
        for refused in [
            "http://api.github.com/x",
            "https://api.github.com",
            "https://user@evil.example/x",
            "https://github.com:8443/x",
            "https:///x",
            "https://github.com/a b",
            "file:///C:/x",
        ] {
            assert_eq!(split_url(refused), None, "{refused}");
        }
    }
}
