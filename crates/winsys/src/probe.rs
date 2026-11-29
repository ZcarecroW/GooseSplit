//! "What is my public IP address on this path": asks plain-HTTP echo services over a socket bound to a chosen address.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

/// The echo services, in the order they are tried. Each answers `GET /` with the caller's address as the body.
const SERVICES: [&str; 3] = ["icanhazip.com", "checkip.amazonaws.com", "api.ipify.org"];
/// How much of a response is read at most.
const MAX_RESPONSE: u64 = 4096;
/// How many addresses of one service are tried.
const MAX_ADDRESSES: usize = 2;

/// Asks an IP echo service for the caller's public address, over a socket that is bound to `bind` first if given
/// (binding to a physical adapter's address makes Windows route the connection through that adapter).
///
/// Only addresses of the same family as `bind` are used (IPv4 when `bind` is `None`). `timeout` applies to each connect,
/// write and read; resolving the service names is up to the system resolver and has its own time limits. The error lists
/// what went wrong with every service.
pub fn public_ip(bind: Option<IpAddr>, timeout: Duration) -> Result<IpAddr, String> {
    // A zero timeout is rejected by the socket calls.
    let timeout = timeout.max(Duration::from_millis(1));
    let mut failures = Vec::new();
    for host in SERVICES {
        match ask(host, bind, timeout) {
            Ok(address) => return Ok(address),
            Err(reason) => {
                log::debug!("public address probe via {host} failed: {reason}");
                failures.push(format!("{host}: {reason}"));
            }
        }
    }
    Err(failures.join("; "))
}

/// Asks one service, trying its first few addresses of the wanted family.
fn ask(host: &str, bind: Option<IpAddr>, timeout: Duration) -> Result<IpAddr, String> {
    let want_ipv6 = bind.is_some_and(|address| address.is_ipv6());
    let addresses: Vec<SocketAddr> =
        (host, 80).to_socket_addrs().map_err(|e| format!("cannot resolve: {e}"))?.filter(|address| address.is_ipv6() == want_ipv6).collect();
    let mut failure = format!("no {} address", if want_ipv6 { "IPv6" } else { "IPv4" });
    for address in addresses.into_iter().take(MAX_ADDRESSES) {
        match fetch(address, host, bind, timeout) {
            Ok(found) => return Ok(found),
            Err(reason) => failure = reason,
        }
    }
    Err(failure)
}

/// One HTTP exchange with the service at `address`.
fn fetch(address: SocketAddr, host: &str, bind: Option<IpAddr>, timeout: Duration) -> Result<IpAddr, String> {
    let socket = Socket::new(Domain::for_address(address), Type::STREAM, Some(Protocol::TCP)).map_err(|e| format!("cannot create a socket: {e}"))?;
    if let Some(local) = bind {
        socket.bind(&SocketAddr::new(local, 0).into()).map_err(|e| format!("cannot bind to {local}: {e}"))?;
    }
    socket.connect_timeout(&address.into(), timeout).map_err(|e| format!("cannot connect to {address}: {e}"))?;
    let mut stream = TcpStream::from(socket);
    stream.set_read_timeout(Some(timeout)).and_then(|()| stream.set_write_timeout(Some(timeout))).map_err(|e| format!("cannot set timeouts: {e}"))?;

    let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nUser-Agent: goosesplit\r\nAccept: text/plain\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).map_err(|e| format!("cannot send the request: {e}"))?;
    let mut response = Vec::new();
    // A read error after a complete answer (a server that does not close in time) must not lose the answer.
    let read = (&mut stream).take(MAX_RESPONSE).read_to_end(&mut response);
    match (parse_response(&response), read) {
        (Ok(found), _) => Ok(found),
        (Err(_), Err(e)) => Err(format!("cannot read the answer: {e}")),
        (Err(reason), Ok(_)) => Err(reason),
    }
}

/// Finds the address in an HTTP response: a `200` status, then a body line that is an IP address (the body may be
/// framed as chunks, whose size lines are not addresses).
fn parse_response(response: &[u8]) -> Result<IpAddr, String> {
    let text = String::from_utf8_lossy(response);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("incomplete answer")?;
    let status_line = head.lines().next().unwrap_or_default();
    let mut parts = status_line.split_whitespace();
    if !parts.next().is_some_and(|version| version.starts_with("HTTP/")) || parts.next() != Some("200") {
        return Err(format!("unexpected answer: {}", status_line.chars().take(80).collect::<String>()));
    }
    body.lines().find_map(|line| line.trim().parse().ok()).ok_or_else(|| "the answer holds no IP address".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_plain_body() {
        let response = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 12\r\n\r\n203.0.113.7\n";
        assert_eq!(parse_response(response), Ok("203.0.113.7".parse().expect("literal")));
    }

    #[test]
    fn parses_a_chunked_ipv6_body() {
        let response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nc\r\n2001:db8::17\r\n0\r\n\r\n";
        assert_eq!(parse_response(response), Ok("2001:db8::17".parse().expect("literal")));
    }

    #[test]
    fn rejects_errors_and_garbage() {
        assert!(parse_response(b"HTTP/1.1 503 Service Unavailable\r\n\r\n203.0.113.7").is_err());
        assert!(parse_response(b"HTTP/1.1 200 OK\r\n\r\n<html>captive portal</html>").is_err());
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Le").is_err());
        assert!(parse_response(b"").is_err());
    }
}
