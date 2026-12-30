//! Which adapter is the VPN tunnel, and which one reaches the internet without it.
//!
//! The driver redirects sockets from the tunnel adapter's address to the "internet" adapter's
//! address. Windows then picks the route by that source address, so the physical adapter must
//! still have a default route while the VPN is up. GooseVPN leaves it in place (its IKEv2
//! connection only adds a better one), as most VPN clients do.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::mpsc::Sender;

use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS, HANDLE};

use crate::driver::Addresses;
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    GetAdaptersAddresses, GetIpInterfaceEntry, IP_ADAPTER_ADDRESSES_LH, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW,
    NotifyIpInterfaceChange, NotifyUnicastIpAddressChange, SetIpInterfaceEntry,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, IpDadStatePreferred, IpSuffixOriginRandom, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
};

/// `IF_TYPE_*` values this module tells apart.
const IF_TYPE_ETHERNET: u32 = 6;
const IF_TYPE_PPP: u32 = 23;
const IF_TYPE_LOOPBACK: u32 = 24;
const IF_TYPE_WIFI: u32 = 71;
const IF_TYPE_TUNNEL: u32 = 131;
/// The name GooseVPN gives its IKEv2, L2TP and PPTP connection.
const GOOSE_CONNECTION: &str = "GOOSEVPN";
/// Words in an adapter's description that mark a VPN's virtual adapter.
const VPN_WORDS: &[&str] =
    &["tap-windows", "wintun", "wireguard", "openvpn", "vpn", "tunnel", "nordlynx", "anyconnect", "fortinet", "zerotier", "tailscale"];
/// Tunnel-type adapters that carry IPv6 transition traffic, not a VPN.
const NOT_VPN_WORDS: &[&str] = &["teredo", "6to4", "isatap", "ip-https"];
/// Most adapters GetAdaptersAddresses is asked to describe before giving up on a growing list.
const MAX_ADAPTER_BYTES: u32 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterKind {
    Ethernet,
    Wifi,
    /// A VPN's connection or virtual adapter.
    Vpn,
    Loopback,
    Other,
}

/// One network adapter that is up, with what the driver and the UI need to know about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    /// The name in "Network connections" (`Ethernet`, `GOOSEVPN`).
    pub name: String,
    /// The device description (`Intel(R) Ethernet Connection`, `TAP-Windows Adapter V9`).
    pub description: String,
    pub if_index: u32,
    pub kind: AdapterKind,
    pub ipv4: Option<Ipv4Addr>,
    /// A global IPv6 address; link-local ones do not reach the internet.
    pub ipv6: Option<Ipv6Addr>,
    pub gateway_v4: bool,
    pub gateway_v6: bool,
    /// Windows prefers the adapter with the lower metric.
    pub metric_v4: u32,
    /// A connection of Windows' own VPN client (IKEv2, L2TP, PPTP, SSTP), which is what makes
    /// Windows ignore the other adapters' default routes while it is up.
    pub windows_vpn: bool,
}

/// Which adapter the user wants treated as the tunnel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TunnelSelector {
    /// GooseVPN's connection first, then any other VPN adapter that is up.
    #[default]
    Auto,
    /// The adapter with this name.
    Named(String),
}

fn kind_of(if_type: u32, name: &str, description: &str) -> AdapterKind {
    let description = description.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| description.contains(word));
    if if_type == IF_TYPE_LOOPBACK {
        AdapterKind::Loopback
    } else if has(NOT_VPN_WORDS) {
        AdapterKind::Other
    } else if if_type == IF_TYPE_PPP || if_type == IF_TYPE_TUNNEL || has(VPN_WORDS) || name.eq_ignore_ascii_case(GOOSE_CONNECTION) {
        AdapterKind::Vpn
    } else if if_type == IF_TYPE_ETHERNET {
        AdapterKind::Ethernet
    } else if if_type == IF_TYPE_WIFI {
        AdapterKind::Wifi
    } else {
        AdapterKind::Other
    }
}

enum Ip {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

/// # Safety
///
/// `address` must be null or point to a socket address of at least `length` bytes.
unsafe fn ip_of(address: *const SOCKADDR, length: i32) -> Option<Ip> {
    if address.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees `address` is readable; every socket address starts with its family.
    let family = unsafe { (*address).sa_family };
    if family == AF_INET && length as usize >= size_of::<SOCKADDR_IN>() {
        // SAFETY: the family and the length say this is a SOCKADDR_IN; the union's bytes are plain data.
        let octets = unsafe { (*address.cast::<SOCKADDR_IN>()).sin_addr.S_un.S_un_b };
        Some(Ip::V4(Ipv4Addr::new(octets.s_b1, octets.s_b2, octets.s_b3, octets.s_b4)))
    } else if family == AF_INET6 && length as usize >= size_of::<SOCKADDR_IN6>() {
        // SAFETY: the family and the length say this is a SOCKADDR_IN6; the union's bytes are plain data.
        let octets = unsafe { (*address.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte };
        Some(Ip::V6(Ipv6Addr::from(octets)))
    } else {
        None
    }
}

/// Every adapter that is up.
pub fn adapters() -> io::Result<Vec<Adapter>> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut size = 64 * 1024u32;
    // The list is a chain of structs with pointers into the same buffer; u64 storage keeps it aligned.
    let mut buffer: Vec<u64>;
    loop {
        buffer = vec![0u64; (size as usize).div_ceil(8)];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `first` points to `size` writable, suitably aligned bytes and `size` is a valid in/out pointer.
        let code = unsafe { GetAdaptersAddresses(u32::from(AF_UNSPEC.0), flags, None, Some(first), &mut size) };
        if code == ERROR_SUCCESS.0 {
            break;
        }
        if code != ERROR_BUFFER_OVERFLOW.0 || size > MAX_ADAPTER_BYTES {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
    }
    let mut found = Vec::new();
    let mut next = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while !next.is_null() {
        // SAFETY: `next` is the buffer's first entry or a `Next` pointer Windows wrote into the
        // same buffer, which stays alive and unmodified until this function returns.
        let adapter = unsafe { &*next };
        next = adapter.Next;
        if adapter.OperStatus != IfOperStatusUp {
            continue;
        }
        // SAFETY: Windows wrote NUL-terminated strings (or null) into the live buffer.
        let (name, description) = unsafe { (text(adapter.FriendlyName.0), text(adapter.Description.0)) };
        let (mut ipv4, mut ipv6, mut temporary_v6) = (None, None, None);
        let mut unicast = adapter.FirstUnicastAddress;
        while !unicast.is_null() {
            // SAFETY: as for `adapter`: a pointer Windows wrote into the live buffer.
            let address = unsafe { &*unicast };
            unicast = address.Next;
            if address.DadState != IpDadStatePreferred {
                continue;
            }
            // SAFETY: Windows wrote the socket address and its true length into the live buffer.
            match unsafe { ip_of(address.Address.lpSockaddr, address.Address.iSockaddrLength) } {
                Some(Ip::V4(ip)) if ipv4.is_none() && !ip.is_link_local() => ipv4 = Some(ip),
                Some(Ip::V6(ip)) if !is_global(&ip) => {}
                // A stable address is preferred to a temporary (privacy) one, which changes daily.
                Some(Ip::V6(ip)) if address.SuffixOrigin == IpSuffixOriginRandom => temporary_v6 = temporary_v6.or(Some(ip)),
                Some(Ip::V6(ip)) => ipv6 = ipv6.or(Some(ip)),
                _ => {}
            }
        }
        let (mut gateway_v4, mut gateway_v6) = (false, false);
        let mut gateway = adapter.FirstGatewayAddress;
        while !gateway.is_null() {
            // SAFETY: as for `adapter`: a pointer Windows wrote into the live buffer.
            let address = unsafe { &*gateway };
            gateway = address.Next;
            // SAFETY: Windows wrote the socket address and its true length into the live buffer.
            match unsafe { ip_of(address.Address.lpSockaddr, address.Address.iSockaddrLength) } {
                Some(Ip::V4(_)) => gateway_v4 = true,
                Some(Ip::V6(_)) => gateway_v6 = true,
                None => {}
            }
        }
        // SAFETY: the union's two views both start with the length and the interface index.
        let if_index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
        found.push(Adapter {
            kind: kind_of(adapter.IfType, &name, &description),
            name,
            description,
            if_index: if if_index != 0 { if_index } else { adapter.Ipv6IfIndex },
            ipv4,
            ipv6: ipv6.or(temporary_v6),
            gateway_v4,
            gateway_v6,
            metric_v4: adapter.Ipv4Metric,
            windows_vpn: adapter.IfType == IF_TYPE_PPP,
        });
    }
    Ok(found)
}

/// # Safety
///
/// `text` must be null or point to a NUL-terminated UTF-16 string.
unsafe fn text(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    let mut length = 0;
    // SAFETY: the caller guarantees a terminator, so every unit up to it is readable.
    while unsafe { *text.add(length) } != 0 {
        length += 1;
    }
    // SAFETY: `length` units were just read.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) })
}

/// Global unicast: not link-local (`fe80::/10`), loopback, unspecified or multicast.
fn is_global(ip: &Ipv6Addr) -> bool {
    !(ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || (ip.segments()[0] & 0xffc0) == 0xfe80)
}

/// The tunnel among `adapters`: the named one, or GooseVPN's connection, or the preferred VPN
/// adapter that has an address.
pub fn pick_tunnel<'a>(adapters: &'a [Adapter], selector: &TunnelSelector) -> Option<&'a Adapter> {
    let addressed = |adapter: &&Adapter| adapter.ipv4.is_some() || adapter.ipv6.is_some();
    match selector {
        TunnelSelector::Named(name) => adapters.iter().filter(addressed).find(|adapter| adapter.name.eq_ignore_ascii_case(name)),
        TunnelSelector::Auto => {
            let vpns = || adapters.iter().filter(addressed).filter(|adapter| adapter.kind == AdapterKind::Vpn);
            vpns().find(|adapter| adapter.name.eq_ignore_ascii_case(GOOSE_CONNECTION)).or_else(|| vpns().min_by_key(|adapter| adapter.metric_v4))
        }
    }
}

/// The adapter that reaches the internet without the VPN: not the tunnel, not another VPN, with
/// an address and a gateway; the one Windows prefers if there are several.
pub fn pick_internet<'a>(adapters: &'a [Adapter], tunnel: Option<&Adapter>) -> Option<&'a Adapter> {
    adapters
        .iter()
        .filter(|adapter| Some(adapter.if_index) != tunnel.map(|tunnel| tunnel.if_index))
        .filter(|adapter| !matches!(adapter.kind, AdapterKind::Vpn | AdapterKind::Loopback))
        .filter(|adapter| (adapter.ipv4.is_some() && adapter.gateway_v4) || (adapter.ipv6.is_some() && adapter.gateway_v6))
        .min_by_key(|adapter| (!adapter.gateway_v4, adapter.metric_v4))
}

/// The addresses to give the driver for a tunnel and the adapter that goes around it.
///
/// Java and .NET programs open one IPv6 socket for IPv4 and IPv6 alike (a "dual-stack" socket).
/// The driver moves such a socket's connections on its IPv6 layer, which it only watches when it
/// has IPv6 addresses. Without them the connection stays on the tunnel, where the driver's own
/// filter refuses it: the program sees "permission denied" and gets no connection at all.
///
/// So the IPv6 slots always get an address. The direct adapter's is its IPv4 address in IPv6 form
/// (`::ffff:a.b.c.d`): a dual-stack socket moved there reaches IPv4 servers through the direct
/// adapter. The tunnel's is its own IPv6 address if it has one, else its IPv4 address in IPv6
/// form. Excluded programs then go around the VPN over IPv4 only; native IPv6 fails for them and
/// they fall back to IPv4, as they do on any network without IPv6.
pub fn driver_addresses(tunnel: &Adapter, internet: &Adapter) -> Addresses {
    let internet_v4 = internet.ipv4.filter(|_| internet.gateway_v4);
    match (tunnel.ipv4, internet_v4) {
        (Some(tunnel_v4), Some(internet_v4)) => Addresses {
            tunnel_v4: Some(tunnel_v4),
            tunnel_v6: Some(tunnel.ipv6.unwrap_or(tunnel_v4.to_ipv6_mapped())),
            internet_v4: Some(internet_v4),
            internet_v6: Some(internet_v4.to_ipv6_mapped()),
        },
        // Not both on IPv4: the IPv6 addresses are all there is to go by.
        _ => Addresses { tunnel_v4: tunnel.ipv4, tunnel_v6: tunnel.ipv6, internet_v4, internet_v6: internet.ipv6.filter(|_| internet.gateway_v6) },
    }
}

fn interface_row(if_index: u32, v6: bool) -> io::Result<MIB_IPINTERFACE_ROW> {
    let mut row = MIB_IPINTERFACE_ROW { Family: if v6 { AF_INET6 } else { AF_INET }, InterfaceIndex: if_index, ..Default::default() };
    // SAFETY: `row` is a valid, writable row with the family and the index filled in, as the call requires.
    let code = unsafe { GetIpInterfaceEntry(&mut row) };
    if code == ERROR_SUCCESS { Ok(row) } else { Err(io::Error::from_raw_os_error(code.0 as i32)) }
}

/// Whether Windows ignores the default routes of an adapter for one address family.
///
/// While a Windows VPN connection (IKEv2, L2TP, PPTP: what GooseVPN uses by default) is up with
/// "use default gateway on remote network", Windows sets this on every other adapter. A socket
/// bound to the physical adapter's address then finds no route to the internet at all, so
/// redirecting sockets there is not enough: the flag has to go while apps are excluded.
pub fn default_routes_ignored(if_index: u32, v6: bool) -> io::Result<bool> {
    interface_row(if_index, v6).map(|row| row.DisableDefaultRoutes != 0)
}

/// Sets or clears that flag. Needs administrator rights. The change lasts until the next
/// restart or until Windows changes the flag itself (when the VPN connects or disconnects).
pub fn set_default_routes_ignored(if_index: u32, v6: bool, ignored: bool) -> io::Result<()> {
    let mut row = interface_row(if_index, v6)?;
    row.DisableDefaultRoutes = ignored.into();
    if !v6 {
        // Documented quirk: an IPv4 row is refused unless this member, which the read filled in, is zero.
        row.SitePrefixLength = 0;
    }
    // SAFETY: `row` came from GetIpInterfaceEntry and is a valid, writable row.
    let code = unsafe { SetIpInterfaceEntry(&mut row) };
    if code == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(code.0 as i32)) }
}

/// Tells a channel whenever an adapter appears, disappears or changes address, until dropped.
pub struct Watch<T: Clone + Send + 'static> {
    handles: Vec<HANDLE>,
    context: *mut (Sender<T>, T),
}

// SAFETY: the context is only read by the callbacks (through a shared reference to a `Sender`,
// which is `Sync`) and freed in `drop` after the callbacks were cancelled.
unsafe impl<T: Clone + Send + 'static> Send for Watch<T> {}

impl<T: Clone + Send + Sync + 'static> Watch<T> {
    /// Sends a clone of `message` to `sender` on every change.
    pub fn start(sender: Sender<T>, message: T) -> Self {
        let context = Box::into_raw(Box::new((sender, message)));
        let mut handles = Vec::new();
        let mut handle = HANDLE::default();
        // SAFETY: the callback matches the expected signature; `context` stays allocated until
        // `drop` has cancelled the notification; `handle` is a valid out pointer.
        if unsafe { NotifyIpInterfaceChange(AF_UNSPEC, Some(interface_changed::<T>), Some(context.cast()), 0, &mut handle) }.is_ok() {
            handles.push(handle);
        }
        let mut handle = HANDLE::default();
        // SAFETY: as above.
        if unsafe { NotifyUnicastIpAddressChange(AF_UNSPEC, Some(address_changed::<T>), Some(context.cast()), 0, &mut handle) }.is_ok() {
            handles.push(handle);
        }
        Self { handles, context }
    }
}

impl<T: Clone + Send + 'static> Drop for Watch<T> {
    fn drop(&mut self) {
        for handle in self.handles.drain(..) {
            // SAFETY: the handle came from a Notify* call. The cancel waits for running callbacks.
            let _ = unsafe { CancelMibChangeNotify2(handle) };
        }
        // SAFETY: `context` came from `Box::into_raw` and no callback can run any more.
        drop(unsafe { Box::from_raw(self.context) });
    }
}

/// # Safety
///
/// `context` must be the pointer a [`Watch`] registered, still allocated.
unsafe fn notify<T: Clone + Send + 'static>(context: *const core::ffi::c_void) {
    // SAFETY: the caller guarantees `context` is a live `(Sender<T>, T)`.
    let (sender, message) = unsafe { &*context.cast::<(Sender<T>, T)>() };
    let _ = sender.send(message.clone());
}

unsafe extern "system" fn interface_changed<T: Clone + Send + 'static>(
    context: *const core::ffi::c_void,
    _: *const MIB_IPINTERFACE_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: Windows passes back the context registered in `Watch::start`, which outlives the registration.
    unsafe { notify::<T>(context) }
}

unsafe extern "system" fn address_changed<T: Clone + Send + 'static>(
    context: *const core::ffi::c_void,
    _: *const MIB_UNICASTIPADDRESS_ROW,
    _: MIB_NOTIFICATION_TYPE,
) {
    // SAFETY: as for `interface_changed`.
    unsafe { notify::<T>(context) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, description: &str, if_type: u32, index: u32, ip: Option<[u8; 4]>, gateway: bool, metric: u32) -> Adapter {
        Adapter {
            name: name.to_owned(),
            description: description.to_owned(),
            if_index: index,
            kind: kind_of(if_type, name, description),
            ipv4: ip.map(Ipv4Addr::from),
            ipv6: None,
            gateway_v4: gateway,
            gateway_v6: false,
            metric_v4: metric,
            windows_vpn: if_type == IF_TYPE_PPP,
        }
    }

    /// The adapters of a PC with GooseVPN connected over IKEv2, as Windows reports them.
    fn goose_ikev2() -> Vec<Adapter> {
        vec![
            adapter("vEthernet (Default Switch)", "Hyper-V Virtual Ethernet Adapter", IF_TYPE_ETHERNET, 14, Some([172, 20, 0, 1]), false, 5000),
            adapter("Ethernet", "Intel(R) Ethernet Controller", IF_TYPE_ETHERNET, 16, Some([192, 168, 1, 20]), true, 4250),
            adapter("Loopback Pseudo-Interface 1", "Software Loopback Interface 1", IF_TYPE_LOOPBACK, 1, Some([127, 0, 0, 1]), false, 75),
            adapter("GOOSEVPN", "GOOSEVPN", IF_TYPE_PPP, 31, Some([10, 8, 0, 2]), false, 25),
        ]
    }

    #[test]
    fn goosevpn_is_the_tunnel_and_the_adapter_with_a_gateway_is_the_way_around_it() {
        let adapters = goose_ikev2();
        let tunnel = pick_tunnel(&adapters, &TunnelSelector::Auto).unwrap();
        assert_eq!(tunnel.name, "GOOSEVPN");
        // Not the Hyper-V switch (no gateway), not the loopback, not the tunnel itself.
        assert_eq!(pick_internet(&adapters, Some(tunnel)).unwrap().name, "Ethernet");
    }

    #[test]
    fn goosevpn_over_openvpn_is_found_by_its_tap_adapter_and_its_own_connection_wins() {
        let mut adapters = goose_ikev2();
        adapters.retain(|adapter| adapter.name != "GOOSEVPN");
        assert_eq!(pick_tunnel(&adapters, &TunnelSelector::Auto), None);
        adapters.push(adapter("Ethernet 2", "TAP-Windows Adapter V9", IF_TYPE_ETHERNET, 8, Some([10, 8, 0, 6]), false, 25));
        assert_eq!(pick_tunnel(&adapters, &TunnelSelector::Auto).unwrap().name, "Ethernet 2");
        // Among several VPN adapters the one Windows prefers is taken, unless one is named.
        adapters.push(adapter("OtherVPN", "WireGuard Tunnel", 53, 40, Some([10, 64, 0, 2]), false, 5));
        assert_eq!(pick_tunnel(&adapters, &TunnelSelector::Auto).unwrap().name, "OtherVPN");
        assert_eq!(pick_tunnel(&adapters, &TunnelSelector::Named("ethernet 2".to_owned())).unwrap().description, "TAP-Windows Adapter V9");
        // With GooseVPN's own connection up as well, it wins whatever the metrics say.
        adapters.push(adapter("GOOSEVPN", "GOOSEVPN", IF_TYPE_PPP, 31, Some([10, 8, 0, 2]), false, 9000));
        assert_eq!(pick_tunnel(&adapters, &TunnelSelector::Auto).unwrap().name, "GOOSEVPN");
        // A second VPN is never taken for the way around the first.
        let tunnel = pick_tunnel(&adapters, &TunnelSelector::Auto).cloned();
        assert_eq!(pick_internet(&adapters, tunnel.as_ref()).unwrap().name, "Ethernet");
    }

    #[test]
    fn a_vpn_adapter_without_an_address_and_a_transition_tunnel_are_not_tunnels() {
        let adapters = vec![
            adapter("Ethernet 2", "TAP-Windows Adapter V9", IF_TYPE_ETHERNET, 8, None, false, 25),
            adapter("Teredo Tunneling Pseudo-Interface", "Microsoft Teredo Tunneling Adapter", IF_TYPE_TUNNEL, 9, Some([10, 0, 0, 9]), false, 75),
        ];
        assert_eq!(pick_tunnel(&adapters, &TunnelSelector::Auto), None);
        assert_eq!(pick_tunnel(&adapters, &TunnelSelector::Named("Ethernet 2".to_owned())), None);
    }

    #[test]
    fn the_driver_always_gets_ipv6_addresses_so_that_dual_stack_sockets_are_moved_too() {
        // Found with JDownloader (Java): without IPv6 addresses the driver left its IPv6 layer
        // alone, and every connection of a dual-stack socket was refused on the tunnel.
        let adapters = goose_ikev2();
        let tunnel = pick_tunnel(&adapters, &TunnelSelector::Auto).unwrap().clone();
        let mut internet = pick_internet(&adapters, Some(&tunnel)).unwrap().clone();
        let addresses = driver_addresses(&tunnel, &internet);
        assert_eq!(addresses.tunnel_v4, tunnel.ipv4);
        assert_eq!(addresses.internet_v4, internet.ipv4);
        assert_eq!(addresses.tunnel_v6, tunnel.ipv4.map(|ip| ip.to_ipv6_mapped()));
        assert_eq!(addresses.internet_v6, internet.ipv4.map(|ip| ip.to_ipv6_mapped()));

        // A real IPv6 address of the direct adapter would take dual-stack IPv4 connections to an
        // IPv6 source; the tunnel's own IPv6 address is what its traffic really uses.
        let mut tunnel_v6 = tunnel.clone();
        tunnel_v6.ipv6 = Some("fd00::2".parse().unwrap());
        internet.ipv6 = Some("2001:db8::20".parse().unwrap());
        internet.gateway_v6 = true;
        let addresses = driver_addresses(&tunnel_v6, &internet);
        assert_eq!(addresses.tunnel_v6, tunnel_v6.ipv6);
        assert_eq!(addresses.internet_v6, internet.ipv4.map(|ip| ip.to_ipv6_mapped()));

        // Without IPv4 on the direct adapter its IPv6 address is all there is.
        internet.ipv4 = None;
        let addresses = driver_addresses(&tunnel_v6, &internet);
        assert_eq!((addresses.internet_v4, addresses.internet_v6), (None, internet.ipv6));
    }

    #[test]
    fn the_live_system_lists_its_adapters() {
        let adapters = adapters().unwrap();
        assert!(adapters.iter().any(|adapter| adapter.kind == AdapterKind::Loopback), "{adapters:?}");
        assert!(adapters.iter().all(|adapter| !adapter.name.is_empty() && adapter.if_index != 0), "{adapters:?}");
    }
}
