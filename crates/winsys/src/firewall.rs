//! Windows Defender Firewall inspection: profile states and the outbound rules for chosen programs.
//!
//! In a strict setup (outbound connections blocked unless a rule allows the program) an app that bypasses the VPN sends
//! through the physical adapter, whose firewall profile may differ from the VPN connection's. This module tells which
//! rules exist for a program on which profile.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{NO_ERROR, S_OK};
use windows::Win32::NetworkManagement::IpHelper::{ConvertInterfaceIndexToLuid, ConvertInterfaceLuidToGuid};
use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, NET_FW_ACTION_ALLOW, NET_FW_ACTION_BLOCK, NET_FW_IP_PROTOCOL_ANY, NET_FW_IP_PROTOCOL_TCP, NET_FW_PROFILE_TYPE2,
    NET_FW_PROFILE2_DOMAIN, NET_FW_PROFILE2_PRIVATE, NET_FW_PROFILE2_PUBLIC, NET_FW_RULE_DIR_OUT, NetFwPolicy2,
};
use windows::Win32::Networking::NetworkListManager::{
    INetworkConnection, INetworkListManager, NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED, NLM_NETWORK_CATEGORY_PRIVATE, NLM_NETWORK_CATEGORY_PUBLIC,
    NetworkListManager,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH, VT_EMPTY, VT_UNKNOWN, VariantClear};
use windows::core::{BSTR, GUID, HSTRING, Interface};

use crate::util::{ComGuard, from_wide};

/// A firewall profile. Windows assigns one to every network connection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    /// A network on which the machine's domain controller is reachable.
    Domain,
    /// A network the user marked as trusted.
    Private,
    /// Any other network.
    Public,
}

impl Profile {
    /// The three profiles, in the order reports list them.
    const ALL: [Profile; 3] = [Profile::Domain, Profile::Private, Profile::Public];

    /// The profile's flag in firewall bit masks.
    fn flag(self) -> NET_FW_PROFILE_TYPE2 {
        match self {
            Profile::Domain => NET_FW_PROFILE2_DOMAIN,
            Profile::Private => NET_FW_PROFILE2_PRIVATE,
            Profile::Public => NET_FW_PROFILE2_PUBLIC,
        }
    }
}

/// The firewall's settings for one profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileState {
    /// Which profile.
    pub profile: Profile,
    /// Whether a connected network currently uses this profile.
    pub active: bool,
    /// Whether the firewall is switched on for this profile.
    pub firewall_enabled: bool,
    /// Whether outbound connections without a matching allow rule are blocked.
    pub outbound_blocked_by_default: bool,
}

/// One enabled outbound rule that names a program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleHit {
    /// The rule's name.
    pub name: String,
    /// The rule's group; may be empty, or an indirect string such as `@FirewallAPI.dll,-28502`.
    pub group: String,
    /// `true` for an allow rule, `false` for a block rule.
    pub allow: bool,
    /// The profiles the rule applies to.
    pub profiles: Vec<Profile>,
    /// Whether the rule applies to every interface type.
    pub all_interface_types: bool,
    /// The rule's interface types as Windows reports them: `All`, or a list of `Lan`, `Wireless`, `RemoteAccess`.
    pub interface_types: String,
    /// Whether the rule covers only part of the program's traffic: it limits the addresses, the ports, the protocol or the
    /// network interfaces, or applies to one service inside the program only. A block rule for all of TCP does not count as
    /// such a part: hardly any program gets anywhere without TCP.
    pub restricted: bool,
}

impl RuleHit {
    /// Whether the rule covers LAN or wireless adapters (interface types "All", or containing "Lan" or "Wireless").
    fn reaches_adapter(&self) -> bool {
        let types = self.interface_types.to_ascii_lowercase();
        self.all_interface_types || types.contains("lan") || types.contains("wireless")
    }
}

/// The rules found for one program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppReport {
    /// The program, as passed to [`inspect`].
    pub exe: PathBuf,
    /// The enabled outbound rules whose program is this one.
    pub rules: Vec<RuleHit>,
}

impl AppReport {
    /// Whether an enabled allow rule for this program applies to `profile` on a LAN or wireless adapter and no block rule
    /// stops the program there (see [`AppReport::blocks_on`]).
    pub fn allowed_on(&self, profile: Profile) -> bool {
        !self.blocks_on(profile) && self.reaching(profile).any(|rule| rule.allow)
    }

    /// Whether an enabled block rule really stops the program on `profile`: it covers LAN or wireless adapters and is not
    /// narrowed to a part of the traffic, as "no QUIC" (UDP to port 443) or "not over the VPN" are.
    pub fn blocks_on(&self, profile: Profile) -> bool {
        self.reaching(profile).any(|rule| !rule.allow && !rule.restricted)
    }

    /// The rules that apply to `profile` on a LAN or wireless adapter.
    fn reaching(&self, profile: Profile) -> impl Iterator<Item = &RuleHit> {
        self.rules.iter().filter(move |rule| rule.profiles.contains(&profile) && rule.reaches_adapter())
    }
}

/// What [`inspect`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// Always the three profiles, in Domain, Private, Public order.
    pub profiles: Vec<ProfileState>,
    /// One entry per inspected program, in the order they were passed.
    pub apps: Vec<AppReport>,
}

/// Reads the firewall's profile settings and, in one pass over all rules, the enabled outbound rules for each of `exes`.
/// A rule's program is compared case-insensitively after expanding environment variables such as `%ProgramFiles%`.
pub fn inspect(exes: &[PathBuf]) -> Result<Report, String> {
    let _com = ComGuard::new();
    // SAFETY: COM is initialised on this thread; the class id and interface belong together.
    let policy: INetFwPolicy2 = unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }
        .map_err(|e| format!("cannot open the firewall policy: {}", e.message()))?;
    let describe = |e: windows::core::Error| format!("cannot read the firewall policy: {}", e.message());

    // SAFETY: `policy` is a live COM object; the calls only read from it.
    let current = unsafe { policy.CurrentProfileTypes() }.map_err(describe)?;
    let mut profiles = Vec::with_capacity(Profile::ALL.len());
    for profile in Profile::ALL {
        let flag = profile.flag();
        // SAFETY: as above.
        let (enabled, outbound) =
            unsafe { (policy.get_FirewallEnabled(flag).map_err(describe)?, policy.get_DefaultOutboundAction(flag).map_err(describe)?) };
        profiles.push(ProfileState {
            profile,
            active: current & flag.0 != 0,
            firewall_enabled: enabled.as_bool(),
            outbound_blocked_by_default: outbound == NET_FW_ACTION_BLOCK,
        });
    }

    let mut wanted: HashMap<String, Vec<RuleHit>> = exes.iter().map(|exe| (path_key(exe), Vec::new())).collect();
    if !wanted.is_empty() {
        collect_rules(&policy, &mut wanted).map_err(describe)?;
    }
    let apps = exes.iter().map(|exe| AppReport { exe: exe.clone(), rules: wanted.get(&path_key(exe)).cloned().unwrap_or_default() }).collect();
    Ok(Report { profiles, apps })
}

/// How two spellings of one program path are made equal: no `\\?\` prefix, lower case.
fn path_key(exe: &Path) -> String {
    let path = exe.to_string_lossy();
    path.strip_prefix(r"\\?\").unwrap_or(&path).to_lowercase()
}

/// A batch of VARIANTs that are cleared (their COM references released) when dropped.
struct VariantBatch([VARIANT; 64]);

impl VariantBatch {
    fn new() -> Self {
        Self(std::array::from_fn(|_| VARIANT::default()))
    }
}

impl Drop for VariantBatch {
    fn drop(&mut self) {
        for variant in &mut self.0 {
            // SAFETY: every element is either still zeroed (VT_EMPTY) or was initialised by IEnumVARIANT::Next.
            let _ = unsafe { VariantClear(variant) };
        }
    }
}

/// Walks all firewall rules once and files every enabled outbound rule under its program, if that program is in `wanted`.
fn collect_rules(policy: &INetFwPolicy2, wanted: &mut HashMap<String, Vec<RuleHit>>) -> windows::core::Result<()> {
    // SAFETY: `policy` is a live COM object; `_NewEnum` returns the collection's enumerator.
    let enumerator: IEnumVARIANT = unsafe { policy.Rules()?._NewEnum()? }.cast()?;
    loop {
        let mut batch = VariantBatch::new();
        let mut fetched = 0u32;
        // SAFETY: the slice is valid for its length (passed along by the wrapper) and `fetched` is a valid out pointer.
        let status = unsafe { enumerator.Next(&mut batch.0, &mut fetched) };
        status.ok()?;
        for variant in batch.0.iter().take(fetched as usize) {
            if let Some(rule) = rule_of(variant) {
                file_rule(&rule, wanted);
            }
        }
        // S_FALSE: fewer elements than asked for, the enumeration is over.
        if status != S_OK || fetched == 0 {
            return Ok(());
        }
    }
}

/// The firewall rule a VARIANT from the rules enumerator holds.
fn rule_of(variant: &VARIANT) -> Option<INetFwRule> {
    // SAFETY: the VARIANT was initialised by IEnumVARIANT::Next (or is zeroed, VT_EMPTY), so the tag is valid, and only the
    // union member that the tag announces is read.
    unsafe {
        let value = &variant.Anonymous.Anonymous;
        if value.vt == VT_DISPATCH {
            value.Anonymous.pdispVal.as_ref()?.cast().ok()
        } else if value.vt == VT_UNKNOWN {
            value.Anonymous.punkVal.as_ref()?.cast().ok()
        } else {
            None
        }
    }
}

/// Adds `rule` to its program's list if it is an enabled outbound rule for a wanted program.
fn file_rule(rule: &INetFwRule, wanted: &mut HashMap<String, Vec<RuleHit>>) {
    let text = |value: windows::core::Result<BSTR>| value.map(|text| text.display().to_string());
    let limited = |value: windows::core::Result<BSTR>| text(value).ok().map(|value| !(value.is_empty() || value == "*"));
    // SAFETY: `rule` is a live COM object; all calls are property reads.
    unsafe {
        if rule.Direction().ok() != Some(NET_FW_RULE_DIR_OUT) || !rule.Enabled().is_ok_and(|enabled| enabled.as_bool()) {
            return;
        }
        let Ok(application) = text(rule.ApplicationName()) else { return };
        if application.is_empty() {
            return;
        }
        let Some(hits) = wanted.get_mut(&path_key(Path::new(&expand_environment(&application)))) else { return };

        let Ok(action) = rule.Action() else { return };
        let mask = rule.Profiles().unwrap_or(0);
        let allow = action == NET_FW_ACTION_ALLOW;
        let interface_types = text(rule.InterfaceTypes()).unwrap_or_default();
        let limits = [
            limited(rule.RemoteAddresses()),
            limited(rule.RemotePorts()),
            limited(rule.LocalAddresses()),
            limited(rule.LocalPorts()),
            limited(rule.ServiceName()),
            names_interfaces(rule),
        ];
        let restricted = is_restricted(allow, rule.Protocol().ok(), &limits);
        hits.push(RuleHit {
            name: text(rule.Name()).unwrap_or_default(),
            group: text(rule.Grouping()).unwrap_or_default(),
            allow,
            profiles: Profile::ALL.into_iter().filter(|profile| mask & profile.flag().0 != 0).collect(),
            all_interface_types: interface_types.eq_ignore_ascii_case("All"),
            interface_types,
            restricted,
        });
    }
}

/// Whether the rule is limited to interfaces it lists by name; `None` if that cannot be read.
fn names_interfaces(rule: &INetFwRule) -> Option<bool> {
    // SAFETY: `rule` is a live COM object and the call is a property read. The VARIANT it returns is initialised, so its tag
    // is valid; it is cleared exactly once.
    unsafe {
        let mut interfaces = rule.Interfaces().ok()?;
        let named = interfaces.Anonymous.Anonymous.vt != VT_EMPTY;
        let _ = VariantClear(&mut interfaces);
        Some(named)
    }
}

/// Whether a rule covers only part of its program's traffic (see [`RuleHit::restricted`]). `limits` says for each property
/// that can narrow the rule whether it does. What cannot be read (`None`) is taken the careful way: it narrows an allow
/// rule, and it does not narrow a block rule.
fn is_restricted(allow: bool, protocol: Option<i32>, limits: &[Option<bool>]) -> bool {
    let protocol_limited = protocol.map(|protocol| protocol != NET_FW_IP_PROTOCOL_ANY.0 && (allow || protocol != NET_FW_IP_PROTOCOL_TCP.0));
    protocol_limited.unwrap_or(allow) || limits.iter().any(|limited| limited.unwrap_or(allow))
}

/// Expands `%Name%` environment references in `text` (unknown names are left as they are).
fn expand_environment(text: &str) -> String {
    if !text.contains('%') {
        return text.to_owned();
    }
    let source = HSTRING::from(text);
    let mut buffer = vec![0u16; 1024];
    for _ in 0..2 {
        // SAFETY: `source` is NUL-terminated and the buffer is valid for its length, which the wrapper passes along.
        let needed = unsafe { ExpandEnvironmentStringsW(&source, Some(&mut buffer)) } as usize;
        if needed == 0 {
            break;
        }
        if needed <= buffer.len() {
            return from_wide(&buffer);
        }
        buffer = vec![0u16; needed];
    }
    text.to_owned()
}

/// The firewall profile of the network that the adapter with this interface index is connected to; `None` if it cannot
/// be determined (no such adapter, or the adapter has no network).
pub fn adapter_profile(if_index: u32) -> Option<Profile> {
    let mut luid = NET_LUID_LH::default();
    let mut adapter = GUID::zeroed();
    // SAFETY: both out pointers are valid, and `luid` is initialised by the first call before the second reads it.
    let status = unsafe {
        let status = ConvertInterfaceIndexToLuid(if_index, &mut luid);
        if status == NO_ERROR { ConvertInterfaceLuidToGuid(&luid, &mut adapter) } else { status }
    };
    if status != NO_ERROR {
        return None;
    }

    let _com = ComGuard::new();
    // SAFETY: COM is initialised on this thread; the class id and interface belong together.
    let manager: INetworkListManager = unsafe { CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL) }.ok()?;
    // SAFETY: `manager` is a live COM object.
    let connections = unsafe { manager.GetNetworkConnections() }.ok()?;
    loop {
        let mut item: [Option<INetworkConnection>; 1] = [None];
        let mut fetched = 0u32;
        // SAFETY: the slice is valid for its length (passed along by the wrapper) and `fetched` is a valid out pointer.
        if unsafe { connections.Next(&mut item, Some(&mut fetched)) }.is_err() || fetched == 0 {
            return None;
        }
        let [Some(connection)] = item else { return None };
        // SAFETY: `connection` is a live COM object; the calls are property reads.
        let category = unsafe {
            if connection.GetAdapterId().ok() != Some(adapter) {
                continue;
            }
            connection.GetNetwork().and_then(|network| network.GetCategory()).ok()?
        };
        return match category {
            NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED => Some(Profile::Domain),
            NLM_NETWORK_CATEGORY_PRIVATE => Some(Profile::Private),
            NLM_NETWORK_CATEGORY_PUBLIC => Some(Profile::Public),
            _ => None,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(allow: bool, profiles: &[Profile], interface_types: &str) -> RuleHit {
        RuleHit {
            name: "test".into(),
            group: String::new(),
            allow,
            profiles: profiles.to_vec(),
            all_interface_types: interface_types.eq_ignore_ascii_case("All"),
            interface_types: interface_types.into(),
            restricted: false,
        }
    }

    fn report(rules: Vec<RuleHit>) -> AppReport {
        AppReport { exe: PathBuf::from(r"C:\app.exe"), rules }
    }

    #[test]
    fn allow_rule_counts_only_on_its_profiles() {
        let app = report(vec![rule(true, &[Profile::Private], "All")]);
        assert!(app.allowed_on(Profile::Private));
        assert!(!app.allowed_on(Profile::Public));
        assert!(!report(Vec::new()).allowed_on(Profile::Private));
    }

    #[test]
    fn allow_rule_must_reach_a_physical_interface_type() {
        assert!(!report(vec![rule(true, &[Profile::Public], "RemoteAccess")]).allowed_on(Profile::Public));
        assert!(report(vec![rule(true, &[Profile::Public], "Lan,RemoteAccess")]).allowed_on(Profile::Public));
        assert!(report(vec![rule(true, &[Profile::Public], "Wireless")]).allowed_on(Profile::Public));
    }

    #[test]
    fn block_rule_on_the_profile_wins() {
        let app = report(vec![rule(true, &Profile::ALL, "All"), rule(false, &[Profile::Public], "All")]);
        assert!(!app.allowed_on(Profile::Public));
        assert!(app.allowed_on(Profile::Private));
    }

    #[test]
    fn block_rule_for_a_part_of_the_traffic_does_not_stop_the_program() {
        const UDP: i32 = 17;
        let blocked_by = |protocol: i32, port_limited: bool, interface_types: &str| {
            let restricted = is_restricted(false, Some(protocol), &[Some(port_limited), Some(false)]);
            let app = report(vec![rule(true, &Profile::ALL, "All"), RuleHit { restricted, ..rule(false, &Profile::ALL, interface_types) }]);
            assert_eq!(app.allowed_on(Profile::Public), !app.blocks_on(Profile::Public));
            app.blocks_on(Profile::Public)
        };
        assert!(blocked_by(NET_FW_IP_PROTOCOL_ANY.0, false, "All"));
        assert!(blocked_by(NET_FW_IP_PROTOCOL_ANY.0, false, "Lan,Wireless"));
        assert!(blocked_by(NET_FW_IP_PROTOCOL_TCP.0, false, "All"), "all of TCP stops most programs");
        assert!(!blocked_by(NET_FW_IP_PROTOCOL_TCP.0, true, "All"), "one TCP port");
        assert!(!blocked_by(UDP, true, "All"), "QUIC");
        assert!(!blocked_by(NET_FW_IP_PROTOCOL_ANY.0, false, "RemoteAccess"), "VPN connections only");
    }

    #[test]
    fn unreadable_rule_properties_are_taken_the_careful_way() {
        let any = Some(NET_FW_IP_PROTOCOL_ANY.0);
        assert!(is_restricted(true, any, &[None]) && is_restricted(true, None, &[]));
        assert!(!is_restricted(false, any, &[None]) && !is_restricted(false, None, &[]));
        assert!(is_restricted(true, Some(NET_FW_IP_PROTOCOL_TCP.0), &[]), "an allow rule for TCP leaves out the rest");
    }

    #[test]
    fn program_paths_compare_without_case_and_prefix() {
        assert_eq!(path_key(Path::new(r"\\?\C:\Program Files\App\App.EXE")), r"c:\program files\app\app.exe");
    }

    #[test]
    fn environment_references_are_expanded() {
        let expanded = expand_environment(r"%SystemRoot%\system32\svchost.exe");
        assert!(!expanded.contains('%'), "{expanded}");
        assert!(expanded.to_lowercase().ends_with(r"\system32\svchost.exe"));
        assert_eq!(expand_environment(r"C:\plain.exe"), r"C:\plain.exe");
    }
}
