//! The command catalog: the one list of everything the app can do to its configuration.
//!
//! Buttons, shortcuts, the CLI and automation all name commands by these ids. Ids are stable
//! API: rename a label freely, never an id. To add a feature, add one spec with its `run`
//! function: the CLI, automation and the hostile-parameter sweep then reach it with no further
//! wiring. A command that belongs in a menu also gets one line in the shell's menu catalog
//! (`crates/ui-egui/src/menus.rs`), which decides the order users see.
//!
//! A command called without parameters uses defaults: it acts on the selection (a rule) or the
//! active profile, and never asks.

use goosesplit_core::{ProfileId, RuleId, RuleKind, TunnelChoice, UpdateMode};
use serde_json::{Value, json};

use crate::{CommandError, Session};

pub const UNDO: &str = "edit.undo";
pub const REDO: &str = "edit.redo";
pub const SPLIT_SET_ENABLED: &str = "split.setEnabled";
pub const PROFILE_ADD: &str = "profile.add";
pub const PROFILE_DUPLICATE: &str = "profile.duplicate";
pub const PROFILE_REMOVE: &str = "profile.remove";
pub const PROFILE_RENAME: &str = "profile.rename";
pub const PROFILE_ACTIVATE: &str = "profile.activate";
pub const RULE_ADD: &str = "rule.add";
pub const RULE_SELECT: &str = "rule.select";
pub const RULE_REMOVE: &str = "rule.remove";
pub const RULE_SET_ENABLED: &str = "rule.setEnabled";
pub const RULE_RENAME: &str = "rule.rename";
pub const SETTINGS_SET_TUNNEL: &str = "settings.setTunnel";
pub const SETTINGS_SET_AUTOSTART: &str = "settings.setAutostart";
pub const SETTINGS_SET_START_MINIMIZED: &str = "settings.setStartMinimized";
pub const SETTINGS_SET_UPDATES: &str = "settings.setUpdates";
pub const CONFIG_EXPORT: &str = "config.export";
pub const CONFIG_IMPORT: &str = "config.import";

pub type Run = fn(&mut Session, &Value) -> Result<Value, CommandError>;
/// `Err` says why the command cannot run now, in a sentence a user can read.
pub type Enabled = fn(&Session) -> Result<(), &'static str>;

/// Everything the UI, the CLI and the documentation need to know about a command.
#[derive(Clone, Copy)]
pub struct CommandSpec {
    pub id: &'static str,
    /// English label; it is also the translation key.
    pub label: &'static str,
    /// Menu placement, for example `["Edit"]`. Empty: not in the menus.
    pub menu: &'static [&'static str],
    /// Default shortcut (`"Ctrl+Shift+Z"`).
    pub shortcut: Option<&'static str>,
    /// The parameters, for people and automation clients. `?` marks an optional one.
    pub params: &'static str,
    /// The names in `params`. A call with any other name is refused.
    pub keys: &'static [&'static str],
    pub enabled: Enabled,
    /// `enabled` only asks for a selected rule, and an `id` parameter names the rule instead:
    /// with an `id` the command runs whatever is selected.
    pub on_selection: bool,
    pub run: Run,
}

const fn spec(
    id: &'static str,
    label: &'static str,
    menu: &'static [&'static str],
    shortcut: Option<&'static str>,
    params: &'static str,
    enabled: Enabled,
    run: Run,
) -> CommandSpec {
    CommandSpec { id, label, menu, shortcut, params, keys: &[], enabled, on_selection: false, run }
}

impl CommandSpec {
    /// Names the parameters the command takes. Without this it takes none.
    const fn takes(mut self, keys: &'static [&'static str]) -> Self {
        self.keys = keys;
        self
    }
}

/// Marks a command that acts on the selected rule unless an `id` is given.
const fn on_selection(mut spec: CommandSpec) -> CommandSpec {
    spec.on_selection = true;
    spec
}

const CATALOG: &[CommandSpec] = &[
    spec(UNDO, "Undo", &["Edit"], Some("Ctrl+Z"), "{}", can_undo, undo),
    spec(REDO, "Redo", &["Edit"], Some("Ctrl+Shift+Z"), "{}", can_redo, redo),
    spec(SPLIT_SET_ENABLED, "Turn split tunneling on or off", &["Rules"], Some("Ctrl+E"), "{enabled?} (none: toggle)", always, set_enabled)
        .takes(&["enabled"]),
    spec(PROFILE_ADD, "New profile", &["Profile"], None, "{name?, activate?: true}", always, profile_add).takes(&["name", "activate"]),
    spec(PROFILE_DUPLICATE, "Duplicate profile", &["Profile"], None, "{id?, name?} (default: the active profile)", always, profile_duplicate)
        .takes(&["id", "name"]),
    spec(PROFILE_REMOVE, "Remove profile", &["Profile"], None, "{id?} (default: the active profile)", more_than_one_profile, profile_remove)
        .takes(&["id"]),
    spec(PROFILE_RENAME, "Rename profile", &[], None, "{id?, name}", always, profile_rename).takes(&["id", "name"]),
    spec(PROFILE_ACTIVATE, "Switch profile", &[], None, "{id}", always, profile_activate).takes(&["id"]),
    spec(RULE_ADD, "Add rule", &[], None, "{kind: exe|folder|storeApp, target, name?, profile?}", always, rule_add)
        .takes(&["kind", "target", "name", "profile"]),
    spec(RULE_SELECT, "Select rule", &[], None, "{id?} (none: clear)", always, rule_select).takes(&["id"]),
    on_selection(
        spec(RULE_REMOVE, "Remove rule", &["Rules"], Some("Delete"), "{id?} (default: the selection)", has_selection, rule_remove).takes(&["id"]),
    ),
    on_selection(
        spec(
            RULE_SET_ENABLED,
            "Pause or resume rule",
            &["Rules"],
            Some("Ctrl+P"),
            "{id?, enabled?} (default: the selection, toggled)",
            has_selection,
            rule_set_enabled,
        )
        .takes(&["id", "enabled"]),
    ),
    on_selection(
        spec(RULE_RENAME, "Rename rule", &[], None, "{id?, name} (default: the selection)", has_selection, rule_rename).takes(&["id", "name"]),
    ),
    spec(SETTINGS_SET_TUNNEL, "Choose the VPN adapter", &[], None, "{adapter?} (none: find it automatically)", always, set_tunnel)
        .takes(&["adapter"]),
    spec(SETTINGS_SET_AUTOSTART, "Start with Windows", &[], None, "{enabled?} (none: toggle)", always, set_autostart).takes(&["enabled"]),
    spec(SETTINGS_SET_START_MINIMIZED, "Start in the notification area", &[], None, "{enabled?} (none: toggle)", always, set_start_minimized)
        .takes(&["enabled"]),
    spec(SETTINGS_SET_UPDATES, "Choose how to update", &[], None, "{mode?: install|notify|off} (none: notify)", always, set_updates).takes(&["mode"]),
    spec(CONFIG_EXPORT, "Export configuration", &[], None, "{} -> {text}", always, config_export),
    spec(CONFIG_IMPORT, "Import configuration", &[], None, "{text}", always, config_import).takes(&["text"]),
];

/// Every command.
pub fn catalog() -> &'static [CommandSpec] {
    CATALOG
}

pub fn find(id: &str) -> Option<&'static CommandSpec> {
    CATALOG.iter().find(|spec| spec.id == id)
}

/// The catalog as JSON, for `goosesplit-cli commands` and automation clients.
pub fn list(session: &Session) -> Value {
    CATALOG
        .iter()
        .map(|spec| {
            let enabled = (spec.enabled)(session);
            json!({
                "id": spec.id, "label": spec.label, "menu": spec.menu, "shortcut": spec.shortcut, "params": spec.params,
                "enabled": enabled.is_ok(), "why": enabled.err(),
            })
        })
        .collect()
}

fn always(_: &Session) -> Result<(), &'static str> {
    Ok(())
}

fn can_undo(session: &Session) -> Result<(), &'static str> {
    if session.can_undo() { Ok(()) } else { Err("There is nothing to undo.") }
}

fn can_redo(session: &Session) -> Result<(), &'static str> {
    if session.can_redo() { Ok(()) } else { Err("There is nothing to redo.") }
}

fn has_selection(session: &Session) -> Result<(), &'static str> {
    if session.selected().is_some() { Ok(()) } else { Err("No rule is selected.") }
}

fn more_than_one_profile(session: &Session) -> Result<(), &'static str> {
    if session.document().profiles.len() > 1 { Ok(()) } else { Err("The last profile cannot be removed.") }
}

fn undo(session: &mut Session, _: &Value) -> Result<Value, CommandError> {
    Ok(json!({ "undone": session.undo() }))
}

fn redo(session: &mut Session, _: &Value) -> Result<Value, CommandError> {
    Ok(json!({ "redone": session.redo() }))
}

fn set_enabled(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let enabled = flag(params, SPLIT_SET_ENABLED, "enabled")?.unwrap_or(!session.document().enabled);
    session.edit(|document| {
        document.enabled = enabled;
        Ok(json!({ "enabled": enabled }))
    })
}

fn profile_add(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let activate = flag(params, PROFILE_ADD, "activate")?.unwrap_or(true);
    let given = optional_text(params, PROFILE_ADD, "name")?;
    let id = session.edit(|document| {
        let name = given.unwrap_or_else(|| free_profile_name(document, "Profile"));
        let id = document.add_profile(&name)?;
        if activate {
            document.activate(id)?;
        }
        Ok(id)
    })?;
    Ok(json!({ "id": id.0 }))
}

fn profile_duplicate(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let source = profile_target(session, params, PROFILE_DUPLICATE)?;
    let given = optional_text(params, PROFILE_DUPLICATE, "name")?;
    let id = session.edit(|document| {
        let base = document.profile(source).map(|profile| profile.name.clone()).unwrap_or_default();
        let name = given.unwrap_or_else(|| free_profile_name(document, &format!("{base} copy")));
        let id = document.duplicate_profile(source, &name)?;
        document.activate(id)?;
        Ok(id)
    })?;
    Ok(json!({ "id": id.0 }))
}

fn profile_remove(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let profile = profile_target(session, params, PROFILE_REMOVE)?;
    session.edit(|document| {
        document.remove_profile(profile)?;
        Ok(json!({ "active": document.active.0 }))
    })
}

fn profile_rename(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let profile = profile_target(session, params, PROFILE_RENAME)?;
    let name = text(params, PROFILE_RENAME, "name")?;
    session.edit(|document| {
        document.rename_profile(profile, &name)?;
        Ok(Value::Null)
    })
}

fn profile_activate(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let profile = params.get("id").and_then(Value::as_u64).map(ProfileId).ok_or(CommandError::BadParam {
        command: PROFILE_ACTIVATE,
        name: "id",
        expected: "a profile id",
    })?;
    session.edit(|document| {
        document.activate(profile)?;
        Ok(Value::Null)
    })
}

fn rule_add(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let kind = params.get("kind").and_then(Value::as_str).and_then(RuleKind::parse).ok_or(CommandError::BadParam {
        command: RULE_ADD,
        name: "kind",
        expected: "exe, folder or storeApp",
    })?;
    let target = text(params, RULE_ADD, "target")?;
    let name = optional_text(params, RULE_ADD, "name")?.unwrap_or_default();
    let profile = match params.get("profile") {
        Some(id) => id.as_u64().map(ProfileId).ok_or(CommandError::BadParam { command: RULE_ADD, name: "profile", expected: "a profile id" })?,
        None => session.document().active,
    };
    let id = session.edit(|document| Ok(document.add_rule(profile, kind, &target, &name)?))?;
    // What was just added is what the user looks at next.
    session.select(Some(id));
    Ok(json!({ "id": id.0 }))
}

/// Selecting is not an edit: it leaves no undo step and does not make the configuration dirty.
fn rule_select(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let wanted = match params.get("id") {
        None | Some(Value::Null) => None,
        Some(id) => Some(id.as_u64().map(RuleId).ok_or(CommandError::BadParam { command: RULE_SELECT, name: "id", expected: "a rule id" })?),
    };
    if let Some(id) = wanted
        && !session.document().active_profile().rules.iter().any(|rule| rule.id == id)
    {
        return Err(goosesplit_core::ModelError::NoSuchRule(id.0).into());
    }
    session.select(wanted);
    Ok(Value::Null)
}

fn rule_remove(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let rule = rule_target(session, params, RULE_REMOVE)?;
    session.edit(|document| {
        document.remove_rule(rule)?;
        Ok(Value::Null)
    })
}

fn rule_set_enabled(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let rule = rule_target(session, params, RULE_SET_ENABLED)?;
    let wanted = flag(params, RULE_SET_ENABLED, "enabled")?;
    session.edit(|document| {
        let now = document.rule(rule).ok_or(goosesplit_core::ModelError::NoSuchRule(rule.0))?.enabled;
        let enabled = wanted.unwrap_or(!now);
        document.set_rule_enabled(rule, enabled)?;
        Ok(json!({ "enabled": enabled }))
    })
}

fn rule_rename(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let rule = rule_target(session, params, RULE_RENAME)?;
    let name = text(params, RULE_RENAME, "name")?;
    session.edit(|document| {
        document.rename_rule(rule, &name)?;
        Ok(Value::Null)
    })
}

fn set_tunnel(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let choice = match params.get("adapter") {
        None | Some(Value::Null) => TunnelChoice::Auto,
        Some(Value::String(name)) if !name.trim().is_empty() && name.chars().count() <= goosesplit_core::MAX_NAME_CHARS * 4 => {
            TunnelChoice::Adapter(name.trim().to_owned())
        }
        Some(_) => return Err(CommandError::BadParam { command: SETTINGS_SET_TUNNEL, name: "adapter", expected: "an adapter name" }),
    };
    session.edit(|document| {
        document.settings.tunnel = choice;
        Ok(Value::Null)
    })
}

fn set_autostart(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let enabled = flag(params, SETTINGS_SET_AUTOSTART, "enabled")?.unwrap_or(!session.document().settings.autostart);
    session.edit(|document| {
        document.settings.autostart = enabled;
        Ok(json!({ "enabled": enabled }))
    })
}

fn set_start_minimized(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let enabled = flag(params, SETTINGS_SET_START_MINIMIZED, "enabled")?.unwrap_or(!session.document().settings.start_minimized);
    session.edit(|document| {
        document.settings.start_minimized = enabled;
        Ok(json!({ "enabled": enabled }))
    })
}

fn set_updates(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let mode = match params.get("mode") {
        None | Some(Value::Null) => UpdateMode::default(),
        Some(Value::String(mode)) if mode == "install" => UpdateMode::Install,
        Some(Value::String(mode)) if mode == "notify" => UpdateMode::Notify,
        Some(Value::String(mode)) if mode == "off" => UpdateMode::Off,
        Some(_) => return Err(CommandError::BadParam { command: SETTINGS_SET_UPDATES, name: "mode", expected: "install, notify or off" }),
    };
    session.edit(|document| {
        document.settings.updates = mode;
        Ok(json!({ "mode": mode }))
    })
}

/// A query: the configuration as the text of a `.gsplit` file. The caller writes it where the
/// user said; the engine has no file system.
fn config_export(session: &mut Session, _: &Value) -> Result<Value, CommandError> {
    let bytes = session.save().map_err(|error| CommandError::Import(error.to_string()))?;
    Ok(json!({ "text": String::from_utf8_lossy(&bytes) }))
}

/// Replaces the whole configuration with the content of a `.gsplit` file, as one undo step.
fn config_import(session: &mut Session, params: &Value) -> Result<Value, CommandError> {
    let content = text(params, CONFIG_IMPORT, "text")?;
    let imported = goosesplit_core::read(content.as_bytes()).map_err(|error| CommandError::Import(error.to_string()))?;
    session.edit(|document| {
        *document = imported;
        Ok(json!({ "profiles": document.profiles.len() }))
    })
}

/// `base`, or `base 2`, `base 3`… until no profile has that name.
fn free_profile_name(document: &goosesplit_core::Document, base: &str) -> String {
    let taken = |name: &str| document.profiles.iter().any(|profile| profile.name.eq_ignore_ascii_case(name));
    if !taken(base) {
        return base.to_owned();
    }
    (2..).map(|n| format!("{base} {n}")).find(|name| !taken(name)).unwrap_or_else(|| base.to_owned())
}

/// The rule a command acts on: the `id` parameter, or the selection when there is none.
fn rule_target(session: &Session, params: &Value, command: &'static str) -> Result<RuleId, CommandError> {
    match params.get("id") {
        Some(id) => id.as_u64().map(RuleId).ok_or(CommandError::BadParam { command, name: "id", expected: "a rule id" }),
        None => session.selected().ok_or(CommandError::BadParam { command, name: "id", expected: "a rule id, or a selected rule" }),
    }
}

/// The profile a command acts on: the `id` parameter, or the active profile when there is none.
fn profile_target(session: &Session, params: &Value, command: &'static str) -> Result<ProfileId, CommandError> {
    match params.get("id") {
        Some(id) => id.as_u64().map(ProfileId).ok_or(CommandError::BadParam { command, name: "id", expected: "a profile id" }),
        None => Ok(session.document().active),
    }
}

fn text(params: &Value, command: &'static str, name: &'static str) -> Result<String, CommandError> {
    params.get(name).and_then(Value::as_str).map(str::to_owned).ok_or(CommandError::BadParam { command, name, expected: "a string" })
}

/// An optional text parameter: absent is `None`, anything but a string is an error.
fn optional_text(params: &Value, command: &'static str, name: &'static str) -> Result<Option<String>, CommandError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(CommandError::BadParam { command, name, expected: "a string" }),
    }
}

/// An optional boolean parameter: absent is `None`, anything but a boolean is an error.
fn flag(params: &Value, command: &'static str, name: &'static str) -> Result<Option<bool>, CommandError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(CommandError::BadParam { command, name, expected: "true or false" }),
    }
}
