//! GooseSplit's agent for the split tunnel driver (layer 1, Windows only, no UI).
//!
//! The work is done by Mullvad's open-source kernel driver (`mullvad-split-tunnel.sys`, see
//! `driver/README.md`): for the programs it is told about, and their child processes, it rewrites
//! the local address of every new socket from the VPN adapter's to the physical adapter's.
//! Windows then routes those connections through the physical adapter, and the packets never
//! pass through this process. The driver needs a user-mode agent that tells it which programs,
//! which processes exist, and which addresses the two adapters have right now. This crate is
//! that agent:
//!
//! - [`service`]: installs, starts, stops and removes the driver as a kernel service.
//! - [`driver`]: the driver's control interface (device handle, IOCTLs, events).
//! - [`sublayers`]: the two firewall-platform sublayers the driver files its filters under.
//! - [`net`]: which adapter is the tunnel, which one reaches the internet directly.
//! - [`paths`]: `C:\…` paths to and from the `\Device\…` paths the driver speaks.
//! - [`agent`]: a thread that keeps the driver in step with a [`agent::Plan`] and the network,
//!   and publishes a [`agent::Status`] for the UI and the CLI.
//!
//! `driver.rs` follows the structure of `talpid-core/src/split_tunnel/windows/driver.rs` in the
//! Mullvad VPN app (GPL-3.0-or-later, Copyright Mullvad VPN AB).
#![cfg(windows)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod agent;
pub mod driver;
pub mod net;
pub mod paths;
pub mod service;
pub mod sublayers;
mod win;

pub use agent::{Agent, DriverState, ExcludedProcess, LogLevel, LogLine, Plan, Status};
pub use net::{Adapter, AdapterKind, TunnelSelector};

/// Whether this process runs with administrator rights. Everything that touches the driver needs them.
pub fn is_elevated() -> bool {
    win::is_elevated()
}
