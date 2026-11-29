//! GooseSplit's egui shell (layer 2). The only crate that may depend on egui.
//!
//! - `theme`: every colour and size, as tokens. Nothing else holds a literal colour.
//! - `widgets`: the house controls, painted from tokens.
//! - `icons`: the interface icons and the programs' own icons, as textures.
//! - `window`: the app-drawn title bar's drag, caption buttons and resize edges.
//! - `menus`: the menu catalog and the shortcuts, over the engine's command ids.
//! - `i18n`: `tr("English text")`.
//! - `controller`: the app without a window: configuration, saving, the backend.
//! - `backend`: the driver agent and the worker thread behind the window.
//! - `app`: the window's state and frame; `rules`, `dock` and `dialogs` are its parts.
#![forbid(unsafe_code)]
#![cfg(windows)]

pub mod app;
pub mod backend;
pub mod controller;
pub mod dialogs;
pub mod dock;
pub mod i18n;
pub mod icons;
pub mod menus;
pub mod rules;
pub mod theme;
pub mod widgets;
pub mod window;

pub use app::{App, Services, UiState};
pub use backend::Backend;
pub use controller::Controller;

/// Reverse-DNS id: the settings folder and the window class.
pub const APP_ID: &str = "dev.zcarecrow.goosesplit";
/// The name users see.
pub const APP_NAME: &str = "GooseSplit";
/// The extension of an exported configuration, without the dot.
pub const FILE_EXTENSION: &str = "gsplit";
/// Where the project lives.
pub const PROJECT_URL: &str = "https://github.com/ZcarecroW/GooseSplit";
