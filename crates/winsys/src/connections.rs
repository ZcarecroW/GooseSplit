//! The open network connections of chosen processes.

use std::collections::HashSet;
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID,
    TCP_TABLE_OWNER_PID_ALL, UDP_TABLE_OWNER_PID,
};

/// `AF_INET`.
const FAMILY_IPV4: u32 = 2;
/// `AF_INET6`.
const FAMILY_IPV6: u32 = 23;
/// `MIB_TCP_STATE_LISTEN`.
const TCP_STATE_LISTEN: u32 = 2;

/// Transport protocol of a [`Connection`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Proto {
    /// TCP.
    Tcp,
    /// UDP.
    Udp,
}

/// One TCP connection (or listening socket) or one bound UDP endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connection {
    /// The process that owns the socket.
    pub pid: u32,
    /// TCP or UDP.
    pub proto: Proto,
    /// Local address and port.
    pub local: SocketAddr,
    /// Remote address and port; `None` for UDP endpoints and listening TCP sockets.
    pub remote: Option<SocketAddr>,
    /// The TCP state name ("Established", "Listen", "SynSent", ...); `None` for UDP.
    pub state: Option<&'static str>,
}

/// The open TCP connections and bound UDP endpoints (IPv4 and IPv6) owned by any process in `pids`.
/// Sorted by pid, then protocol, then local address.
pub fn connections(pids: &HashSet<u32>) -> Vec<Connection> {
    let mut found = Vec::new();
    if pids.is_empty() {
        return found;
    }
    for row in tcp_rows::<MIB_TCPROW_OWNER_PID>(FAMILY_IPV4) {
        if pids.contains(&row.dwOwningPid) {
            let local = SocketAddr::new(ipv4(row.dwLocalAddr), port(row.dwLocalPort));
            let remote = SocketAddr::new(ipv4(row.dwRemoteAddr), port(row.dwRemotePort));
            found.push(tcp(row.dwOwningPid, row.dwState, local, remote));
        }
    }
    for row in tcp_rows::<MIB_TCP6ROW_OWNER_PID>(FAMILY_IPV6) {
        if pids.contains(&row.dwOwningPid) {
            let local = ipv6(row.ucLocalAddr, row.dwLocalPort, row.dwLocalScopeId);
            let remote = ipv6(row.ucRemoteAddr, row.dwRemotePort, row.dwRemoteScopeId);
            found.push(tcp(row.dwOwningPid, row.dwState, local, remote));
        }
    }
    for row in udp_rows::<MIB_UDPROW_OWNER_PID>(FAMILY_IPV4) {
        if pids.contains(&row.dwOwningPid) {
            let local = SocketAddr::new(ipv4(row.dwLocalAddr), port(row.dwLocalPort));
            found.push(Connection { pid: row.dwOwningPid, proto: Proto::Udp, local, remote: None, state: None });
        }
    }
    for row in udp_rows::<MIB_UDP6ROW_OWNER_PID>(FAMILY_IPV6) {
        if pids.contains(&row.dwOwningPid) {
            let local = ipv6(row.ucLocalAddr, row.dwLocalPort, row.dwLocalScopeId);
            found.push(Connection { pid: row.dwOwningPid, proto: Proto::Udp, local, remote: None, state: None });
        }
    }
    found.sort_by_key(|c| (c.pid, c.proto, c.local, c.remote));
    found
}

fn tcp(pid: u32, state: u32, local: SocketAddr, remote: SocketAddr) -> Connection {
    let remote = (state != TCP_STATE_LISTEN).then_some(remote);
    Connection { pid, proto: Proto::Tcp, local, remote, state: Some(tcp_state_name(state)) }
}

/// The table stores an IPv4 address as its four bytes in network order, read as a native integer.
fn ipv4(address: u32) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(address.to_ne_bytes()))
}

fn ipv6(address: [u8; 16], raw_port: u32, scope_id: u32) -> SocketAddr {
    SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(address), port(raw_port), 0, scope_id))
}

/// The table stores a port in network byte order in the low 16 bits; the high bits may hold garbage.
fn port(raw: u32) -> u16 {
    u16::from_be((raw & 0xFFFF) as u16)
}

/// The name of a `MIB_TCP_STATE` value.
fn tcp_state_name(state: u32) -> &'static str {
    match state {
        1 => "Closed",
        2 => "Listen",
        3 => "SynSent",
        4 => "SynReceived",
        5 => "Established",
        6 => "FinWait1",
        7 => "FinWait2",
        8 => "CloseWait",
        9 => "Closing",
        10 => "LastAck",
        11 => "TimeWait",
        12 => "DeleteTcb",
        _ => "Unknown",
    }
}

/// A table row made only of integers and byte arrays without padding: any bit pattern is a valid value.
///
/// # Safety
/// Implement it only for such `#[repr(C)]` types.
unsafe trait Row: Copy {}
// SAFETY: these are `#[repr(C)]` structs of `u32` and `[u8; 16]` fields without padding.
unsafe impl Row for MIB_TCPROW_OWNER_PID {}
// SAFETY: as above.
unsafe impl Row for MIB_TCP6ROW_OWNER_PID {}
// SAFETY: as above.
unsafe impl Row for MIB_UDPROW_OWNER_PID {}
// SAFETY: as above.
unsafe impl Row for MIB_UDP6ROW_OWNER_PID {}

fn tcp_rows<T: Row>(family: u32) -> Vec<T> {
    // SAFETY: `fetch_table` passes either no buffer with size 0, or a buffer that is valid for writes of `*size` bytes.
    let table = fetch_table(|buffer, size| unsafe { GetExtendedTcpTable(buffer, size, false, family, TCP_TABLE_OWNER_PID_ALL, 0) });
    table.map(|table| rows(&table)).unwrap_or_default()
}

fn udp_rows<T: Row>(family: u32) -> Vec<T> {
    // SAFETY: as in `tcp_rows`.
    let table = fetch_table(|buffer, size| unsafe { GetExtendedUdpTable(buffer, size, false, family, UDP_TABLE_OWNER_PID, 0) });
    table.map(|table| rows(&table)).unwrap_or_default()
}

/// Calls a "fill my buffer or tell me the size" API until the buffer is large enough (the table can grow between calls).
/// The buffer is made of `u32`s so that the table in it is aligned.
fn fetch_table(get: impl Fn(Option<*mut c_void>, *mut u32) -> u32) -> Option<Vec<u32>> {
    let mut size = 0u32;
    for _ in 0..5 {
        let mut buffer = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
        size = (buffer.len() * size_of::<u32>()) as u32;
        let pointer = (!buffer.is_empty()).then(|| buffer.as_mut_ptr().cast::<c_void>());
        let status = get(pointer, &mut size);
        if status == NO_ERROR.0 {
            return Some(buffer);
        }
        if status != ERROR_INSUFFICIENT_BUFFER.0 {
            log::debug!("connection table query failed with error {status}");
            return None;
        }
        // Room for sockets opened before the next attempt.
        size = size.saturating_add(4096);
    }
    None
}

/// Copies the rows out of a `MIB_*TABLE_OWNER_PID`: a `u32` row count followed by the rows.
fn rows<T: Row>(table: &[u32]) -> Vec<T> {
    let Some((&count, body)) = table.split_first() else { return Vec::new() };
    let available = size_of_val(body) / size_of::<T>();
    let count = (count as usize).min(available);
    let first = body.as_ptr().cast::<T>();
    // SAFETY: `count` rows of `T` fit into `body` (checked above), any bit pattern is a valid `T` (`Row`), and the read is unaligned-safe.
    (0..count).map(|index| unsafe { first.add(index).read_unaligned() }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_are_converted_from_network_order() {
        // Port 80 is the bytes 00 50; read as a native little-endian integer that is 0x5000.
        assert_eq!(port(u32::from(u16::to_be(80))), 80);
        assert_eq!(port(0xABCD_0000 | u32::from(u16::to_be(443))), 443);
    }

    #[test]
    fn ipv4_addresses_keep_their_byte_order() {
        assert_eq!(ipv4(u32::from_ne_bytes([192, 168, 1, 20])), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)));
    }

    #[test]
    fn rows_never_read_past_the_table() {
        // Claims 1000 rows but holds one and a half.
        let table: Vec<u32> = vec![1000, 5, 0, 0, 0, 0, 77, 9, 9, 9];
        let parsed: Vec<MIB_TCPROW_OWNER_PID> = rows(&table);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed.first().map(|row| (row.dwState, row.dwOwningPid)), Some((5, 77)));
        assert!(rows::<MIB_UDPROW_OWNER_PID>(&[]).is_empty());
    }

    #[test]
    fn listening_sockets_have_no_remote() {
        let any = SocketAddr::new(ipv4(0), 0);
        assert_eq!(tcp(1, TCP_STATE_LISTEN, any, any).remote, None);
        assert_eq!(tcp(1, 5, any, any).state, Some("Established"));
    }
}
