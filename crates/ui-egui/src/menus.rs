//! The menu catalog and the keyboard shortcuts.
//!
//! One static list drives the menu bar and the shortcut table. An id is an engine command id, or
//! starts with `ui.` for things only the window can do (pickers, dialogs, appearance, quitting).
//! Only a `ui.` command may open a dialog.

use egui::{Key, KeyboardShortcut, Modifiers};
use goosesplit_core::RuleKind;
use goosesplit_engine::commands;
use serde_json::{Value, json};

use crate::app::App;
use crate::controller::Controller;
use crate::dialogs::Dialog;
use crate::i18n::tr;
use crate::theme::Appearance;
use crate::{FILE_EXTENSION, PROJECT_URL};

pub const FILE_IMPORT: &str = "ui.file.import";
pub const FILE_EXPORT: &str = "ui.file.export";
pub const APP_SETTINGS: &str = "ui.app.settings";
pub const APP_HIDE: &str = "ui.app.hide";
pub const APP_QUIT: &str = "ui.app.quit";
pub const RULE_ADD_RUNNING: &str = "ui.rule.addRunning";
pub const RULE_ADD_PROGRAM: &str = "ui.rule.addProgram";
pub const RULE_ADD_FOLDER: &str = "ui.rule.addFolder";
pub const RULE_ADD_STORE: &str = "ui.rule.addStore";
pub const PROFILE_RENAME: &str = "ui.profile.rename";
/// Steps through the appearances (like Windows, light, dark): the title bar's button.
pub const VIEW_TOGGLE_MODE: &str = "ui.view.toggleMode";
pub const VIEW_APPEARANCE_SYSTEM: &str = "ui.view.appearanceSystem";
pub const VIEW_APPEARANCE_LIGHT: &str = "ui.view.appearanceLight";
pub const VIEW_APPEARANCE_DARK: &str = "ui.view.appearanceDark";
pub const VIEW_TOGGLE_DOCK: &str = "ui.view.toggleDock";
pub const TEST_RUN: &str = "ui.test.run";
pub const HELP_PROJECT: &str = "ui.help.project";
pub const HELP_UPDATES: &str = "ui.help.checkUpdates";
pub const HELP_ABOUT: &str = "ui.help.about";

pub struct MenuItem {
    pub menu: &'static str,
    /// English label; `None` takes the engine command's label.
    pub label: Option<&'static str>,
    pub id: &'static str,
    /// `None` takes the engine command's default shortcut.
    pub shortcut: Option<&'static str>,
}

const fn item(menu: &'static str, label: &'static str, id: &'static str, shortcut: Option<&'static str>) -> MenuItem {
    MenuItem { menu, label: Some(label), id, shortcut }
}

const fn command(menu: &'static str, id: &'static str) -> MenuItem {
    MenuItem { menu, label: None, id, shortcut: None }
}

pub const MENUS: &[&str] = &["File", "Edit", "Rules", "Profile", "View", "Help"];

pub const CATALOG: &[MenuItem] = &[
    item("File", "Import configuration…", FILE_IMPORT, None),
    item("File", "Export configuration…", FILE_EXPORT, None),
    item("File", "Settings…", APP_SETTINGS, None),
    item("File", "Hide to the notification area", APP_HIDE, Some("Ctrl+W")),
    item("File", "Quit", APP_QUIT, Some("Ctrl+Q")),
    command("Edit", commands::UNDO),
    command("Edit", commands::REDO),
    item("Rules", "Add a running app…", RULE_ADD_RUNNING, Some("Ctrl+R")),
    item("Rules", "Add a program…", RULE_ADD_PROGRAM, Some("Ctrl+O")),
    item("Rules", "Add a folder…", RULE_ADD_FOLDER, Some("Ctrl+Shift+O")),
    item("Rules", "Add a Store app…", RULE_ADD_STORE, None),
    command("Rules", commands::RULE_SET_ENABLED),
    command("Rules", commands::RULE_REMOVE),
    command("Rules", commands::SPLIT_SET_ENABLED),
    command("Profile", commands::PROFILE_ADD),
    command("Profile", commands::PROFILE_DUPLICATE),
    item("Profile", "Rename profile…", PROFILE_RENAME, Some("F2")),
    command("Profile", commands::PROFILE_REMOVE),
    item("View", "Appearance like Windows", VIEW_APPEARANCE_SYSTEM, None),
    item("View", "Light appearance", VIEW_APPEARANCE_LIGHT, None),
    item("View", "Dark appearance", VIEW_APPEARANCE_DARK, None),
    item("View", "Show or hide the side panel", VIEW_TOGGLE_DOCK, Some("F4")),
    item("View", "Test connection", TEST_RUN, Some("F5")),
    item("Help", "Project page", HELP_PROJECT, None),
    item("Help", "Check for updates", HELP_UPDATES, None),
    item("Help", "About GooseSplit", HELP_ABOUT, None),
];

/// The English label of a menu command, for places that show it outside the menu bar.
pub fn label(id: &str) -> &'static str {
    CATALOG.iter().find(|entry| entry.id == id).map_or("", label_of)
}

fn label_of(entry: &MenuItem) -> &'static str {
    entry.label.or_else(|| goosesplit_engine::find(entry.id).map(|spec| spec.label)).unwrap_or(entry.id)
}

fn shortcut_of(entry: &MenuItem) -> Option<KeyboardShortcut> {
    entry.shortcut.or_else(|| goosesplit_engine::find(entry.id).and_then(|spec| spec.shortcut)).and_then(parse_shortcut)
}

/// `"Ctrl+Shift+Z"` as an egui shortcut.
pub fn parse_shortcut(text: &str) -> Option<KeyboardShortcut> {
    let mut modifiers = Modifiers::NONE;
    let mut key = None;
    for part in text.split('+') {
        match part {
            "Ctrl" => modifiers |= Modifiers::COMMAND,
            "Shift" => modifiers |= Modifiers::SHIFT,
            "Alt" => modifiers |= Modifiers::ALT,
            name => key = Key::from_name(name),
        }
    }
    key.map(|key| KeyboardShortcut::new(modifiers, key))
}

/// Whether the command would do something now; items grey out by it.
pub fn enabled(app: &App, c: &Controller, id: &str) -> bool {
    match id {
        FILE_IMPORT => app.services.pick_import.is_some(),
        FILE_EXPORT => app.services.pick_export.is_some(),
        RULE_ADD_PROGRAM => app.services.pick_program.is_some(),
        RULE_ADD_FOLDER => app.services.pick_folder.is_some(),
        APP_HIDE => app.services.hide.is_some(),
        HELP_PROJECT => app.services.open_url.is_some(),
        _ if id.starts_with("ui.") => true,
        _ => c.session.enabled(id),
    }
}

/// For a menu item that is one of several choices: whether it is the chosen one. Such an item is
/// drawn as a radio button.
fn checked(app: &App, id: &str) -> Option<bool> {
    let appearance = match id {
        VIEW_APPEARANCE_SYSTEM => Appearance::System,
        VIEW_APPEARANCE_LIGHT => Appearance::Light,
        VIEW_APPEARANCE_DARK => Appearance::Dark,
        _ => return None,
    };
    Some(app.ui.appearance == appearance)
}

/// Runs a menu command the way a click on its menu item does.
pub fn invoke(app: &mut App, c: &mut Controller, ctx: &egui::Context, id: &str) {
    if app.dialog.is_some() || !enabled(app, c, id) {
        return;
    }
    match id {
        FILE_IMPORT => import(app, c, ctx),
        FILE_EXPORT => export(app, c, ctx),
        APP_SETTINGS => {
            c.backend.query_autostart();
            app.dialog = Some(Dialog::Settings);
        }
        APP_HIDE => {
            if let Some(hide) = &app.services.hide {
                hide();
            }
        }
        APP_QUIT => app.quit(ctx),
        RULE_ADD_RUNNING => {
            c.backend.load_running_apps(&mut c.live);
            app.dialog = Some(Dialog::AddRunning { search: String::new(), picked: None });
        }
        RULE_ADD_STORE => {
            c.backend.load_store_apps(&mut c.live);
            app.dialog = Some(Dialog::AddStore { search: String::new(), picked: None });
        }
        RULE_ADD_PROGRAM => {
            if let Some(path) = app.services.pick_program.as_ref().and_then(|pick| pick()) {
                add_rule(c, RuleKind::Exe, &path);
            }
        }
        RULE_ADD_FOLDER => {
            if let Some(path) = app.services.pick_folder.as_ref().and_then(|pick| pick()) {
                add_rule(c, RuleKind::Folder, &path);
            }
        }
        PROFILE_RENAME => {
            let profile = c.session.document().active_profile();
            app.dialog = Some(Dialog::RenameProfile { id: profile.id, name: profile.name.clone() });
        }
        VIEW_TOGGLE_MODE => app.ui.appearance = app.ui.appearance.next(),
        VIEW_APPEARANCE_SYSTEM => app.ui.appearance = Appearance::System,
        VIEW_APPEARANCE_LIGHT => app.ui.appearance = Appearance::Light,
        VIEW_APPEARANCE_DARK => app.ui.appearance = Appearance::Dark,
        VIEW_TOGGLE_DOCK => app.ui.show_dock = !app.ui.show_dock,
        TEST_RUN => {
            c.backend.run_test(&mut c.live);
            app.dialog = Some(Dialog::Test);
        }
        HELP_PROJECT => {
            if let Some(open) = &app.services.open_url {
                open(PROJECT_URL);
            }
        }
        HELP_UPDATES => c.check_for_updates(),
        HELP_ABOUT => app.dialog = Some(Dialog::About),
        commands::SPLIT_SET_ENABLED => c.toggle_enabled(),
        _ => {
            c.run(id, shown_target(c, id));
        }
    }
}

/// The parameters that name what the user sees. A command first loads what the CLI changed a
/// moment ago; without them it could act on another profile than the one on screen.
fn shown_target(c: &Controller, id: &str) -> Value {
    let document = c.session.document();
    match id {
        commands::PROFILE_REMOVE | commands::PROFILE_DUPLICATE => json!({ "id": document.active }),
        commands::RULE_SET_ENABLED => match c.session.selected().and_then(|selected| document.rule(selected)) {
            Some(rule) => json!({ "id": rule.id, "enabled": !rule.enabled }),
            None => Value::Null,
        },
        _ => Value::Null,
    }
}

fn add_rule(c: &mut Controller, kind: RuleKind, path: &std::path::Path) {
    c.run(commands::RULE_ADD, json!({ "kind": kind.as_str(), "target": path.to_string_lossy() }));
}

fn import(app: &mut App, c: &mut Controller, ctx: &egui::Context) {
    let Some(path) = app.services.pick_import.as_ref().and_then(|pick| pick()) else { return };
    // A file far too large is refused before it is read.
    let read = std::fs::metadata(&path).and_then(|metadata| {
        if metadata.len() > goosesplit_core::MAX_FILE_BYTES as u64 {
            Err(std::io::ErrorKind::FileTooLarge.into())
        } else {
            std::fs::read_to_string(&path)
        }
    });
    match read {
        Ok(text) => {
            if c.run(commands::CONFIG_IMPORT, json!({ "text": text })).is_some() {
                app.toast(ctx, tr("Configuration imported. Undo brings the previous one back."), false);
            }
        }
        Err(error) => app.toast(ctx, format!("Couldn't open {}: {error}", path.display()), true),
    }
}

fn export(app: &mut App, c: &mut Controller, ctx: &egui::Context) {
    let suggested = format!("goosesplit.{FILE_EXTENSION}");
    let Some(path) = app.services.pick_export.as_ref().and_then(|pick| pick(&suggested)) else { return };
    let Some(text) = c.run(commands::CONFIG_EXPORT, Value::Null).and_then(|answer| answer["text"].as_str().map(str::to_owned)) else { return };
    match goosesplit_winsys::files::write_atomic(&path, text.as_bytes()) {
        Ok(()) => app.toast(ctx, tr("Configuration exported."), false),
        Err(error) => app.toast(ctx, format!("Couldn't save {}: {error}", path.display()), true),
    }
}

/// The menu bar. Draw it inside the title bar.
pub fn menu_bar(app: &mut App, c: &mut Controller, ui: &mut egui::Ui) {
    let mut clicked = None;
    ui.scope(|ui| {
        // Menu titles are plain text on the bar until hovered, not boxed buttons.
        let idle = &mut ui.visuals_mut().widgets.inactive;
        idle.weak_bg_fill = egui::Color32::TRANSPARENT;
        idle.bg_stroke = egui::Stroke::NONE;
        ui.spacing_mut().item_spacing.x = 0.0;
        for menu in MENUS {
            ui.menu_button(tr(menu), |ui| {
                for entry in CATALOG.iter().filter(|entry| entry.menu == *menu) {
                    if let Some(checked) = checked(app, entry.id) {
                        if ui.radio(checked, tr(label_of(entry))).clicked() {
                            clicked = Some(entry.id);
                        }
                        continue;
                    }
                    let mut button = egui::Button::new(tr(label_of(entry)));
                    if let Some(shortcut) = shortcut_of(entry) {
                        button = button.shortcut_text(ui.ctx().format_shortcut(&shortcut));
                    }
                    if ui.add_enabled(enabled(app, c, entry.id), button).clicked() {
                        clicked = Some(entry.id);
                    }
                }
            });
        }
    });
    if let Some(id) = clicked {
        let ctx = ui.ctx().clone();
        invoke(app, c, &ctx, id);
    }
}

/// Runs the commands whose shortcuts were pressed. Call once per frame, before the UI.
pub fn shortcuts(app: &mut App, c: &mut Controller, ctx: &egui::Context) {
    let mut table: Vec<(KeyboardShortcut, &'static str)> = CATALOG.iter().filter_map(|entry| Some((shortcut_of(entry)?, entry.id))).collect();
    // Ctrl+Shift+Z before Ctrl+Z: a shortcut also matches with extra Shift held.
    table.sort_by_key(|(shortcut, _)| std::cmp::Reverse(modifier_count(shortcut.modifiers)));
    // Only a text field: a focused row, switch or button has no use for these keys.
    let typing = ctx.text_edit_focused();
    for (shortcut, id) in table {
        // A bare key (Delete, F2) belongs to the text field while one is being edited.
        if typing && !shortcut.modifiers.command {
            continue;
        }
        if ctx.input_mut(|input| input.consume_shortcut(&shortcut)) {
            invoke(app, c, ctx, id);
        }
    }
}

fn modifier_count(modifiers: Modifiers) -> u8 {
    u8::from(modifiers.command) + u8::from(modifiers.shift) + u8::from(modifiers.alt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_menu_item_names_a_real_command_and_a_listed_menu() {
        let mut shortcuts = std::collections::HashMap::new();
        for entry in CATALOG {
            assert!(entry.id.starts_with("ui.") || goosesplit_engine::find(entry.id).is_some(), "{} is not an engine command", entry.id);
            assert!(MENUS.contains(&entry.menu), "{} is in an unlisted menu", entry.id);
            if let Some(text) = entry.shortcut.or_else(|| goosesplit_engine::find(entry.id).and_then(|spec| spec.shortcut)) {
                assert!(parse_shortcut(text).is_some(), "{} has an unreadable shortcut", entry.id);
                // Two commands on one chord would make one of them unreachable.
                assert_eq!(shortcuts.insert(text, entry.id), None, "{text} is used twice");
            }
        }
    }
}
