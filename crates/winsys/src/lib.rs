//! GooseSplit's read-only views of Windows (layer 1, Windows only, no UI).

pub mod apps;
pub mod autostart;
pub mod connections;
pub mod console;
pub mod files;
pub mod firewall;
pub mod fonts;
pub mod http;
pub mod probe;
pub mod resolve;
pub mod update;
pub mod window;

mod util;
