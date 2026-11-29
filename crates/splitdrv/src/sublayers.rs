//! The two Windows Filtering Platform sublayers the driver files its filters under.
//!
//! Since version 1.3 the driver takes the sublayers from its agent instead of bringing its own.
//! They are plain containers: this app adds no filters of its own to them. The filters the
//! driver adds there are *soft* permits and blocks for excluded apps only, so Windows Firewall
//! and other firewalls keep the last word on whether an excluded app may connect at all.
//!
//! The sublayers are added outside a dynamic session, so they outlive this process (until the
//! next boot). That is deliberate: the driver's filters reference them, and the driver may still
//! be engaged if this process dies.

use std::io;

use windows::Win32::Foundation::{ERROR_SUCCESS, FWP_E_ALREADY_EXISTS, FWP_E_SUBLAYER_NOT_FOUND, HANDLE};
use windows::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FWPM_DISPLAY_DATA0, FWPM_SUBLAYER0, FwpmEngineClose0, FwpmEngineOpen0, FwpmSubLayerAdd0, FwpmSubLayerDeleteByKey0,
};
use windows::core::{GUID, PCWSTR, PWSTR};

use crate::win::wide;

/// {5B0C7E0A-3C5E-4E0B-9E53-6F2D3C0D7A11}: where the driver redirects, permits and blocks.
pub const BASELINE: GUID = GUID::from_u128(0x5b0c7e0a_3c5e_4e0b_9e53_6f2d3c0d7a11);
/// {5B0C7E0A-3C5E-4E0B-9E53-6F2D3C0D7A12}: where the driver permits excluded apps' DNS.
pub const DNS: GUID = GUID::from_u128(0x5b0c7e0a_3c5e_4e0b_9e53_6f2d3c0d7a12);
/// `RPC_C_AUTHN_DEFAULT`.
const AUTHN_DEFAULT: u32 = 0xffff_ffff;
/// Sublayer weights. High, so the driver's hard block of excluded apps *inside* the tunnel is
/// seen early; the permits are soft and cannot override anyone else's block at any weight.
const BASELINE_WEIGHT: u16 = 0xf000;
const DNS_WEIGHT: u16 = 0xf001;

/// An open filtering-engine session that is closed when dropped.
struct Engine(HANDLE);

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value and closed exactly once.
        let _ = unsafe { FwpmEngineClose0(self.0) };
    }
}

fn failure(action: &str, code: u32) -> io::Error {
    io::Error::other(format!("{action} (firewall platform error {code:#010x})"))
}

fn engine() -> io::Result<Engine> {
    let mut handle = HANDLE::default();
    // SAFETY: a null server name is the local engine; `handle` is a valid out pointer.
    let code = unsafe { FwpmEngineOpen0(PCWSTR::null(), AUTHN_DEFAULT, None, None, &mut handle) };
    if code == ERROR_SUCCESS.0 { Ok(Engine(handle)) } else { Err(failure("could not open the Windows filtering platform", code)) }
}

/// Makes sure both sublayers exist.
pub fn ensure() -> io::Result<()> {
    let engine = engine()?;
    for (key, name, weight) in [(BASELINE, "GooseSplit split tunnel", BASELINE_WEIGHT), (DNS, "GooseSplit split tunnel (DNS)", DNS_WEIGHT)] {
        let mut name = wide(name);
        let mut description = wide("Holds the filters of the split tunnel driver for apps that go around the VPN.");
        let sublayer = FWPM_SUBLAYER0 {
            subLayerKey: key,
            displayData: FWPM_DISPLAY_DATA0 { name: PWSTR(name.as_mut_ptr()), description: PWSTR(description.as_mut_ptr()) },
            weight,
            ..Default::default()
        };
        // SAFETY: `engine` is open, and `sublayer` and the strings it points to outlive the call.
        let code = unsafe { FwpmSubLayerAdd0(engine.0, &sublayer, None) };
        if code != ERROR_SUCCESS.0 && code != FWP_E_ALREADY_EXISTS.0 as u32 {
            return Err(failure("could not add the split tunnel sublayer", code));
        }
    }
    Ok(())
}

/// Removes both sublayers. Call only after the driver was reset, so no filter uses them.
pub fn remove() -> io::Result<()> {
    let engine = engine()?;
    for key in [BASELINE, DNS] {
        // SAFETY: `engine` is open and `key` is a valid GUID.
        let code = unsafe { FwpmSubLayerDeleteByKey0(engine.0, &key) };
        if code != ERROR_SUCCESS.0 && code != FWP_E_SUBLAYER_NOT_FOUND.0 as u32 {
            return Err(failure("could not remove the split tunnel sublayer", code));
        }
    }
    Ok(())
}
