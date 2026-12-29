//! The dialogs. One is open at a time; while it is, menus and shortcuts are off.
//!
//! Every dialog is drawn by [`frame`]: the same surface, padding and width, a title, a footer of
//! fixed height. Escape or a click beside the dialog cancels, Enter takes the primary action
//! (never one that cannot be taken back).

use std::collections::HashSet;
use std::path::PathBuf;

use egui::{Align, Frame, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};
use goosesplit_core::{ProfileId, RuleKind, TunnelChoice, UpdateMode, target_key};
use goosesplit_engine::commands;
use goosesplit_splitdrv::{AdapterKind, DriverState};
use serde_json::{Value, json};

use crate::app::{App, driver_summary};
use crate::backend::{Loadable, UpdateState, VERSION};
use crate::controller::Controller;
use crate::i18n::{tr, trf, trn};
use crate::icons::Icon;
use crate::rules::paint_app_icon;
use crate::theme::{self, Appearance, Tokens};
use crate::widgets::{self, Tone, Variant};
use crate::{APP_NAME, PROJECT_URL};

/// Height of the list in the two "add" dialogs.
const LIST_HEIGHT: f32 = 340.0;
/// Width of the two "add" dialogs, which hold a list of paths.
const WIDE: f32 = 560.0;

pub enum Dialog {
    /// Pick a running app to exclude.
    AddRunning {
        search: String,
        picked: Option<PathBuf>,
    },
    /// Pick a Microsoft Store app to exclude.
    AddStore {
        search: String,
        picked: Option<String>,
    },
    Settings,
    RenameProfile {
        id: ProfileId,
        name: String,
    },
    /// The connection test and its outcome.
    Test,
    About,
    /// "Remove the driver?"
    RemoveDriver,
}

/// What the user did with a dialog this frame.
enum Outcome {
    Open,
    Cancel,
    Confirm,
}

/// Draws a dialog and reports how it was left. `body` returns `Some(true)` to confirm,
/// `Some(false)` to cancel.
fn frame(ctx: &egui::Context, t: &Tokens, id: &'static str, title: &str, width: f32, body: impl FnOnce(&mut Ui) -> Option<bool>) -> Outcome {
    let frame = Frame::new()
        .fill(t.surface.raised)
        .stroke(Stroke::new(1.0, t.line.border))
        .corner_radius(egui::CornerRadius::same(t.radius.window))
        .shadow(ctx.global_style().visuals.window_shadow)
        .inner_margin(Margin::same(t.space.pad_dialog as i8));
    let mut answer = None;
    let modal = egui::Modal::new(egui::Id::unique(id)).frame(frame).backdrop_color(t.surface.scrim).show(ctx, |ui| {
        ui.set_width(width.min(ctx.content_rect().width() - 4.0 * t.space.pad_dialog));
        ui.spacing_mut().item_spacing.y = t.space.stack;
        ui.label(RichText::new(title).family(theme::semibold()).size(t.font.title));
        ui.add_space(t.space.inline);
        answer = body(ui);
    });
    match answer {
        Some(true) => Outcome::Confirm,
        Some(false) => Outcome::Cancel,
        None if modal.should_close() => Outcome::Cancel,
        None => Outcome::Open,
    }
}

/// A dialog's footer: buttons at the end, the primary one last. Returns the index of the
/// clicked button. Enter clicks the primary button when `enter` is set and it is enabled, unless
/// the focus is on another control: there Enter presses that one, and nothing else.
fn footer(ui: &mut Ui, t: &Tokens, buttons: &[(&str, Variant, bool)], enter: bool) -> Option<usize> {
    ui.add_space(t.space.item);
    let mut clicked = None;
    let size = vec2(ui.available_width(), t.size.control_md);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        for (index, (label, variant, enabled)) in buttons.iter().enumerate().rev() {
            ui.add_enabled_ui(*enabled, |ui| {
                if widgets::button_at_least(ui, label, *variant, t.size.dialog_button).clicked() {
                    clicked = Some(index);
                }
            });
        }
    });
    let main_field = ui.data(|data| data.get_temp::<egui::Id>(main_field_key()));
    let elsewhere = ui.memory(|memory| memory.focused()).is_some_and(|focused| Some(focused) != main_field);
    if clicked.is_none() && enter && !elsewhere && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
        clicked = buttons.iter().position(|(_, variant, enabled)| *variant == Variant::Primary && *enabled);
    }
    clicked
}

/// One row of a pick list.
struct PickRow<'a> {
    /// The program whose icon stands for the row.
    exe: Option<&'a std::path::Path>,
    name: &'a str,
    /// A fainter second line under the name.
    second: &'a str,
    /// A note at the row's end.
    note: &'a str,
    picked: bool,
    enabled: bool,
}

/// Draws a pick-list row: icon, name over the second line, the note at the end.
fn pick_row(ui: &mut Ui, t: &Tokens, c: &Controller, row: &PickRow<'_>) -> egui::Response {
    let sense = if row.enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), t.size.row_tall), sense);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, row.enabled, row.picked, row.name));
    // The list may hold hundreds of apps, and drawing a row asks Windows for its icon.
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let fill = match (row.picked, response.hovered() && row.enabled) {
        (true, true) => t.state.selected_hover,
        (true, false) => t.state.selected,
        (false, true) => t.state.hover,
        (false, false) => egui::Color32::TRANSPARENT,
    };
    ui.painter().rect_filled(rect, t.radius.control, fill);
    widgets::row_focus_ring(ui, &response, rect, t);
    let icon_center = egui::pos2(rect.left() + t.space.item + t.size.icon_lg / 2.0, rect.center().y);
    let icon = egui::Rect::from_center_size(icon_center, vec2(t.size.icon_lg, t.size.icon_lg));
    paint_app_icon(ui, c, row.exe, Icon::Window, icon, t);
    let ink = if row.enabled { t.text.normal } else { t.text.disabled };
    let font = egui::FontId::new(t.font.label, egui::FontFamily::Proportional);
    let note = ui.painter().layout_no_wrap(row.note.to_owned(), font, t.text.faint);
    let left = icon.right() + t.space.item;
    let width = (rect.right() - t.space.item - note.size().x - t.space.item - left).max(0.0);
    let name = widgets::elided(ui, row.name, egui::FontId::new(t.font.body, egui::FontFamily::Proportional), ink, width);
    let second = widgets::elided(ui, row.second, egui::FontId::new(t.font.caption, egui::FontFamily::Proportional), t.text.faint, width);
    let top = rect.center().y - (name.size().y + t.space.tight + second.size().y) / 2.0;
    let second_at = egui::pos2(left, top + name.size().y + t.space.tight);
    ui.painter().galley(egui::pos2(left, top), name, ink);
    ui.painter().galley(second_at, second, t.text.faint);
    ui.painter().galley(egui::pos2(rect.right() - t.space.item - note.size().x, rect.center().y - note.size().y / 2.0), note, t.text.faint);
    response
}

/// Whether one of `texts` contains `search`, which is in lower case already.
fn matches(search: &str, texts: &[&str]) -> bool {
    search.is_empty() || texts.iter().any(|text| text.to_lowercase().contains(search))
}

/// The keys (see [`target_key`]) of what the active profile's rules of this kind name.
fn taken(c: &Controller, kind: RuleKind) -> HashSet<String> {
    c.session.document().active_profile().rules.iter().filter(|rule| rule.kind == kind).map(|rule| target_key(&rule.target)).collect()
}

pub fn show(app: &mut App, c: &mut Controller, ctx: &egui::Context, t: &Tokens) {
    let Some(mut dialog) = app.dialog.take() else { return };
    let keep = match &mut dialog {
        Dialog::AddRunning { search, picked } => add_running(c, ctx, t, search, picked),
        Dialog::AddStore { search, picked } => add_store(c, ctx, t, search, picked),
        Dialog::Settings => settings(app, c, ctx, t),
        Dialog::RenameProfile { id, name } => rename_profile(c, ctx, t, *id, name),
        Dialog::Test => test(c, ctx, t),
        Dialog::About => about(app, ctx, t),
        Dialog::RemoveDriver => remove_driver(c, ctx, t),
    };
    // A dialog may have opened another one (Settings opens "Remove the driver?").
    if keep && app.dialog.is_none() {
        app.dialog = Some(dialog);
    }
}

fn add_running(c: &mut Controller, ctx: &egui::Context, t: &Tokens, search: &mut String, picked: &mut Option<PathBuf>) -> bool {
    let apps = c.live.running_apps.ready().cloned();
    let taken = taken(c, RuleKind::Exe);
    let mut double_clicked = false;
    // The picked app can be added only while the search still lists it.
    let mut picked_listed = false;
    let outcome = frame(ctx, t, "add-running", tr("Add a running app"), WIDE, |ui| {
        ui.horizontal(|ui| {
            let refresh = t.size.control_md + t.space.item;
            widgets::search_field(ui, search, tr("Search running apps"), ui.available_width() - refresh).request_focus_once(ui);
            if widgets::icon_button(ui, Icon::Refresh, tr("Refresh the list"), t.size.control_md, false).clicked() {
                c.backend.load_running_apps(&mut c.live);
            }
        });
        egui::ScrollArea::vertical().id_salt("running").max_height(LIST_HEIGHT).min_scrolled_height(LIST_HEIGHT).auto_shrink([false, false]).show(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.y = t.space.tight;
                let Some(apps) = &apps else {
                    ui.label(RichText::new(tr("Looking for running apps…")).color(t.text.faint));
                    return;
                };
                let search = search.trim().to_lowercase();
                let mut background_header = false;
                for app in apps
                    .iter()
                    .filter(|app| matches(&search, &[&app.name, &app.exe.to_string_lossy(), app.window_title.as_deref().unwrap_or_default()]))
                {
                    if !app.has_window && !background_header {
                        background_header = true;
                        ui.add_space(t.space.item);
                        ui.label(RichText::new(tr("Background processes")).size(t.font.caption).color(t.text.faint));
                    }
                    let path = app.exe.to_string_lossy();
                    let exists = taken.contains(&target_key(&path));
                    let note = if exists {
                        tr("Already added").to_owned()
                    } else if app.instances > 1 {
                        trf("{n} processes", &[("n", &app.instances)])
                    } else {
                        String::new()
                    };
                    let is_picked = picked.as_deref() == Some(app.exe.as_path());
                    let row = PickRow { exe: Some(&app.exe), name: &app.name, second: &path, note: &note, picked: is_picked, enabled: !exists };
                    let response = pick_row(ui, t, c, &row);
                    if response.clicked() {
                        *picked = Some(app.exe.clone());
                    }
                    picked_listed |= !exists && picked.as_ref() == Some(&app.exe);
                    double_clicked |= response.double_clicked();
                }
            },
        );
        footer(ui, t, &[(tr("Cancel"), Variant::Ghost, true), (tr("Add"), Variant::Primary, picked_listed)], true).map(|index| index == 1)
    });
    let confirm = matches!(outcome, Outcome::Confirm) || double_clicked;
    if confirm && let Some(exe) = picked.as_ref() {
        let name = apps.as_ref().and_then(|apps| apps.iter().find(|app| &app.exe == exe)).map(|app| app.name.clone()).unwrap_or_default();
        c.run(commands::RULE_ADD, json!({ "kind": "exe", "target": exe.to_string_lossy(), "name": name }));
        return false;
    }
    matches!(outcome, Outcome::Open)
}

fn add_store(c: &mut Controller, ctx: &egui::Context, t: &Tokens, search: &mut String, picked: &mut Option<String>) -> bool {
    let apps = c.live.store_apps.ready().cloned();
    let taken = taken(c, RuleKind::StoreApp);
    let mut double_clicked = false;
    let mut picked_listed = false;
    let outcome = frame(ctx, t, "add-store", tr("Add a Store app"), WIDE, |ui| {
        widgets::search_field(ui, search, tr("Search Store apps"), ui.available_width()).request_focus_once(ui);
        egui::ScrollArea::vertical().id_salt("store").max_height(LIST_HEIGHT).min_scrolled_height(LIST_HEIGHT).auto_shrink([false, false]).show(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.y = t.space.tight;
                let Some(apps) = &apps else {
                    ui.label(RichText::new(tr("Looking for installed Store apps…")).color(t.text.faint));
                    return;
                };
                let search = search.trim().to_lowercase();
                for app in apps.iter().filter(|app| matches(&search, &[&app.display_name, &app.family_name])) {
                    let exists = taken.contains(&target_key(&app.family_name));
                    let note = if exists { tr("Already added").to_owned() } else { trn("{n} program", "{n} programs", app.exes.len()) };
                    let is_picked = picked.as_deref() == Some(app.family_name.as_str());
                    let exe = app.exes.first().map(PathBuf::as_path);
                    let row = PickRow { exe, name: &app.display_name, second: &app.family_name, note: &note, picked: is_picked, enabled: !exists };
                    let response = pick_row(ui, t, c, &row);
                    if response.clicked() {
                        *picked = Some(app.family_name.clone());
                    }
                    picked_listed |= !exists && picked.as_ref() == Some(&app.family_name);
                    double_clicked |= response.double_clicked();
                }
            },
        );
        ui.label(
            RichText::new(tr("A Store app is remembered by its package name, so the rule survives updates that move the app's files."))
                .size(t.font.caption)
                .color(t.text.faint),
        );
        footer(ui, t, &[(tr("Cancel"), Variant::Ghost, true), (tr("Add"), Variant::Primary, picked_listed)], true).map(|index| index == 1)
    });
    let confirm = matches!(outcome, Outcome::Confirm) || double_clicked;
    if confirm && let Some(family) = picked.as_ref() {
        let name =
            apps.as_ref().and_then(|apps| apps.iter().find(|app| &app.family_name == family)).map(|app| app.display_name.clone()).unwrap_or_default();
        c.run(commands::RULE_ADD, json!({ "kind": "storeApp", "target": family, "name": name }));
        return false;
    }
    matches!(outcome, Outcome::Open)
}

/// A settings row: a switch, then what it does.
fn setting_switch(ui: &mut Ui, t: &Tokens, enabled: bool, on: bool, label: &str, note: &str) -> bool {
    let mut clicked = false;
    ui.horizontal(|ui| {
        clicked = ui.add_enabled_ui(enabled, |ui| widgets::switch(ui, on, label)).inner.clicked();
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(label);
            if !note.is_empty() {
                ui.add(egui::Label::new(RichText::new(note).size(t.font.caption).color(t.text.faint)).wrap());
            }
        });
    });
    clicked
}

fn heading(ui: &mut Ui, t: &Tokens, text: &str) {
    ui.add_space(t.space.item);
    ui.label(RichText::new(text).family(theme::semibold()).size(t.font.label).color(t.text.muted));
}

fn settings(app: &mut App, c: &mut Controller, ctx: &egui::Context, t: &Tokens) -> bool {
    let settings = c.session.document().settings.clone();
    let mut remove_driver = false;
    // Room for the dialog's margins, title and buttons and a gap to the window's edges: below
    // that the settings scroll, and the buttons stay in view.
    let chrome = 4.0 * t.space.pad_dialog + 2.0 * t.font.title + t.size.control_md + 2.0 * t.space.item;
    let max_body = (ctx.content_rect().height() - chrome).max(t.size.row_tall);
    let outcome = frame(ctx, t, "settings", tr("Settings"), t.size.dialog_width, |ui| {
        egui::ScrollArea::vertical().id_salt("settings-body").max_height(max_body).auto_shrink([false, true]).show(ui, |ui| {
            settings_body(c, ui, t, &settings, &mut app.ui.appearance, &mut remove_driver);
        });
        footer(ui, t, &[(tr("Close"), Variant::Primary, true)], true).map(|_| true)
    });
    if remove_driver {
        app.dialog = Some(Dialog::RemoveDriver);
        return false;
    }
    matches!(outcome, Outcome::Open)
}

fn settings_body(
    c: &mut Controller,
    ui: &mut Ui,
    t: &Tokens,
    settings: &goosesplit_core::Settings,
    appearance: &mut Appearance,
    remove_driver: &mut bool,
) {
    let adapters = c.live.status.adapters.clone();
    let detected = c.live.status.tunnel.as_ref().map(|adapter| adapter.name.clone());
    {
        heading(ui, t, tr("VPN adapter"));
        let auto = match &detected {
            Some(name) if settings.tunnel == TunnelChoice::Auto => trf("Find it automatically (now: {name})", &[("name", name)]),
            _ => tr("Find it automatically").to_owned(),
        };
        if ui.radio(settings.tunnel == TunnelChoice::Auto, auto).clicked() {
            c.run(commands::SETTINGS_SET_TUNNEL, Value::Null);
        }
        for adapter in adapters.iter().filter(|adapter| adapter.kind != AdapterKind::Loopback) {
            let chosen = settings.tunnel == TunnelChoice::Adapter(adapter.name.clone());
            let label =
                if adapter.name == adapter.description { adapter.name.clone() } else { format!("{}  ({})", adapter.name, adapter.description) };
            if ui.radio(chosen, label).clicked() {
                c.run(commands::SETTINGS_SET_TUNNEL, json!({ "adapter": adapter.name }));
            }
        }
        if let TunnelChoice::Adapter(name) = &settings.tunnel
            && !adapters.iter().any(|adapter| &adapter.name == name)
        {
            let _ = ui.radio(true, trf("{name}  (not connected)", &[("name", name)]));
        }

        heading(ui, t, tr("Start"));
        let unsafe_here = c.live.autostart_unsafe;
        let note = match c.live.autostart {
            _ if unsafe_here => tr(
                "Not possible for this copy: any program could replace it in this folder and would then be started with administrator rights. Use the installer instead.",
            ),
            Some(exists) if exists != settings.autostart => tr("The Windows task for this is out of step; switch it off and on again."),
            _ => tr("Starts with administrator rights at sign-in, without a Windows prompt."),
        };
        // Switching it off is always possible.
        if setting_switch(ui, t, !unsafe_here || settings.autostart, settings.autostart, tr("Start with Windows"), note) {
            c.run(commands::SETTINGS_SET_AUTOSTART, json!({ "enabled": !settings.autostart }));
        }
        if setting_switch(
            ui,
            t,
            settings.autostart,
            settings.start_minimized,
            tr("Start in the notification area"),
            tr("When it starts with Windows, the window stays hidden until you open it from the icon."),
        ) {
            c.run(commands::SETTINGS_SET_START_MINIMIZED, json!({ "enabled": !settings.start_minimized }));
        }

        // A preference of this window, not configuration: no engine command, no undo step.
        heading(ui, t, tr("Appearance"));
        let looks = [
            (Appearance::System, tr("Like Windows (light or dark, as set in Windows)")),
            (Appearance::Light, tr("Light")),
            (Appearance::Dark, tr("Dark")),
        ];
        for (look, label) in looks {
            if ui.radio(*appearance == look, label).clicked() {
                *appearance = look;
            }
        }

        heading(ui, t, tr("Updates"));
        let itself = c.updates_itself();
        let modes = [
            (UpdateMode::Install, tr("Install new versions automatically"), "install"),
            (UpdateMode::Notify, tr("Tell me about new versions"), "notify"),
            (UpdateMode::Off, tr("Do not look for new versions"), "off"),
        ];
        for (mode, label, id) in modes {
            // A portable copy cannot install anything; it can only say.
            let possible = mode != UpdateMode::Install || itself;
            if ui.add_enabled(possible, egui::RadioButton::new(settings.updates == mode, label)).clicked() {
                c.run(commands::SETTINGS_SET_UPDATES, json!({ "mode": id }));
            }
        }
        let (tone, text) = update_summary(c, settings.updates);
        widgets::status_note(ui, tone, &text);
        ui.horizontal(|ui| {
            let busy = c.live.update.busy();
            if ui.add_enabled_ui(!busy, |ui| widgets::button_with_icon(ui, Icon::Refresh, tr("Check now"), Variant::Secondary)).inner.clicked() {
                c.check_for_updates();
            }
            let offered = match &c.live.update {
                UpdateState::Available(release) | UpdateState::Failed { release: Some(release), .. } => Some(release.version),
                _ => None,
            };
            if let Some(version) = offered.filter(|_| itself) {
                let label = trf("Install {version}", &[("version", &version)]);
                if widgets::button_with_icon(ui, Icon::Download, &label, Variant::Secondary).clicked() {
                    c.install_update();
                }
            }
        });
        let note = if itself {
            tr(
                "New versions come from the project's releases on GitHub. The installer is checked against the release's checksums, then GooseSplit closes and starts again.",
            )
        } else {
            tr(
                "This copy was not installed with the installer, so it cannot update itself. It tells you about new versions; download them from the project page.",
            )
        };
        ui.add(egui::Label::new(RichText::new(note).size(t.font.caption).color(t.text.faint)).wrap());

        heading(ui, t, tr("Driver"));
        let (tone, text) = driver_summary(c);
        widgets::status_note(ui, tone, &text);
        let version = trf("Mullvad split tunnel driver {version}, used unchanged", &[("version", &goosesplit_splitdrv::service::DRIVER_VERSION)]);
        ui.label(RichText::new(version).size(t.font.caption).color(t.text.faint));
        ui.horizontal(|ui| {
            let installed = matches!(c.live.status.driver, DriverState::Ready | DriverState::Engaged | DriverState::Failed(_));
            if c.live.status.driver == DriverState::NotInstalled {
                if widgets::button_with_icon(ui, Icon::Download, tr("Install driver"), Variant::Secondary).clicked() {
                    c.backend.install_driver();
                }
            } else if installed && widgets::button_with_icon(ui, Icon::Trash, tr("Remove driver…"), Variant::Secondary).clicked() {
                *remove_driver = true;
            }
        });
    }
}

/// Where updating stands, in a few words, for the settings.
fn update_summary(c: &Controller, mode: UpdateMode) -> (Option<Tone>, String) {
    match &c.live.update {
        UpdateState::Unknown if mode == UpdateMode::Off => (None, tr("Not looking for new versions").to_owned()),
        UpdateState::Unknown => (None, tr("Looks for new versions a minute after the start").to_owned()),
        UpdateState::Checking => (None, tr("Looking for new versions…").to_owned()),
        UpdateState::UpToDate(when) => {
            let when = crate::dock::local_time(*when, "%H:%M");
            (Some(Tone::Good), trf("GooseSplit {version} is the newest version (looked at {when})", &[("version", &VERSION), ("when", &when)]))
        }
        UpdateState::Available(release) => (Some(Tone::Info), trf("GooseSplit {version} is available", &[("version", &release.version)])),
        UpdateState::Downloading { release, done, total } => {
            let percent = (done.saturating_mul(100) / (*total).max(1)).min(100);
            (Some(Tone::Info), trf("Downloading GooseSplit {version}… {percent}%", &[("version", &release.version), ("percent", &percent)]))
        }
        UpdateState::Ready { release, .. } => (Some(Tone::Info), trf("GooseSplit {version} is ready to install", &[("version", &release.version)])),
        UpdateState::Installing(release) => (Some(Tone::Info), trf("Installing GooseSplit {version}…", &[("version", &release.version)])),
        UpdateState::Failed { error, .. } => (Some(Tone::Bad), error.clone()),
    }
}

fn remove_driver(c: &mut Controller, ctx: &egui::Context, t: &Tokens) -> bool {
    let outcome = frame(ctx, t, "remove-driver", tr("Remove the split tunnel driver?"), t.size.dialog_width, |ui| {
        ui.label(RichText::new(tr("No app can go around the VPN until the driver is installed again. Your rules stay.")).color(t.text.muted));
        // Enter does not remove the driver: only a click on the button does.
        footer(ui, t, &[(tr("Cancel"), Variant::Ghost, true), (tr("Remove"), Variant::Danger, true)], false).map(|index| index == 1)
    });
    if matches!(outcome, Outcome::Confirm) {
        c.backend.remove_driver();
    }
    matches!(outcome, Outcome::Open)
}

fn rename_profile(c: &mut Controller, ctx: &egui::Context, t: &Tokens, profile: ProfileId, name: &mut String) -> bool {
    let outcome = frame(ctx, t, "rename-profile", tr("Rename profile"), t.size.dialog_width, |ui| {
        let label = ui.label(RichText::new(tr("Name")).size(t.font.label).color(t.text.muted)).id;
        let id = ui.make_persistent_id("profile-name");
        widgets::text_field(ui, id, name, label, false, ui.available_width()).request_focus_once(ui);
        footer(ui, t, &[(tr("Cancel"), Variant::Ghost, true), (tr("Rename"), Variant::Primary, !name.trim().is_empty())], true)
            .map(|index| index == 1)
    });
    if matches!(outcome, Outcome::Confirm) {
        c.run(commands::PROFILE_RENAME, json!({ "id": profile, "name": name }));
    }
    matches!(outcome, Outcome::Open)
}

fn test(c: &mut Controller, ctx: &egui::Context, t: &Tokens) -> bool {
    let result = c.live.test.clone();
    let mut again = false;
    let outcome = frame(ctx, t, "test", tr("Test connection"), t.size.dialog_width, |ui| {
        ui.label(RichText::new(tr("Asks a public service which address it sees: once from this app, which stays in the VPN, and once from a helper program that is always excluded.")).color(t.text.muted));
        ui.add_space(t.space.item);
        let show = |ui: &mut Ui, label: &str, value: Option<&Result<std::net::IpAddr, String>>| {
            widgets::property_row(ui, label, |ui, _| match value {
                None => drop(ui.label(RichText::new(tr("Asking…")).color(t.text.faint))),
                Some(Ok(address)) => drop(ui.label(RichText::new(address.to_string()).family(egui::FontFamily::Monospace).size(t.font.mono))),
                Some(Err(error)) => drop(ui.add(egui::Label::new(RichText::new(error).color(t.status.bad.fg)).wrap())),
            });
        };
        let ready = result.ready();
        show(ui, tr("Normal apps"), ready.map(|result| &result.normal));
        show(ui, tr("Excluded"), ready.map(|result| &result.excluded));
        ui.add_space(t.space.item);
        match ready {
            None => {}
            Some(result) if result.split() => {
                widgets::status_note(ui, Some(Tone::Good), tr("Split tunneling works: excluded apps leave another way."))
            }
            Some(result) if result.normal.is_ok() && result.normal == result.excluded => {
                let why = if c.live.status.tunnel.is_none() {
                    tr("Both addresses are the same because no VPN is connected.")
                } else if !c.enabled() {
                    tr("Both addresses are the same because split tunneling is off.")
                } else {
                    tr("Both addresses are the same: excluded apps are not leaving another way.")
                };
                widgets::status_note(ui, Some(Tone::Warn), why);
            }
            Some(_) => widgets::status_note(ui, Some(Tone::Bad), tr("The test could not be completed.")),
        }
        let running = matches!(result, Loadable::Loading);
        footer(ui, t, &[(tr("Test again"), Variant::Secondary, !running), (tr("Close"), Variant::Primary, true)], true).map(|index| {
            again = index == 0;
            index == 1
        })
    });
    if again {
        c.backend.run_test(&mut c.live);
        return true;
    }
    matches!(outcome, Outcome::Open)
}

fn about(app: &mut App, ctx: &egui::Context, t: &Tokens) -> bool {
    let mut open_project = false;
    let outcome = frame(ctx, t, "about", &trf("About {app}", &[("app", &APP_NAME)]), t.size.dialog_width, |ui| {
        ui.label(trf("{app} {version}", &[("app", &APP_NAME), ("version", &env!("CARGO_PKG_VERSION"))]));
        ui.label(RichText::new(tr("Lets chosen apps go around your VPN on Windows.")).color(t.text.muted));
        ui.add_space(t.space.item);
        let small = |text: &str| RichText::new(text.to_owned()).size(t.font.caption).color(t.text.faint);
        ui.label(small(tr("An unofficial tool. Not affiliated with, endorsed by or supported by GOOSE B.V. or Mullvad VPN AB.")));
        ui.label(small(tr("Free software under the GNU General Public License, version 3 or later, without warranty.")));
        ui.label(small(tr("The split tunnel driver is made by Mullvad VPN AB and used unchanged. Icons by Nucleo.")));
        ui.add_space(t.space.item);
        if widgets::button_with_icon(ui, Icon::ExternalLink, tr("Project page"), Variant::Secondary).clicked() {
            open_project = true;
        }
        footer(ui, t, &[(tr("Close"), Variant::Primary, true)], true).map(|_| true)
    });
    if open_project && let Some(open) = &app.services.open_url {
        open(PROJECT_URL);
    }
    matches!(outcome, Outcome::Open)
}

/// Where a dialog's main text field leaves its id for [`footer`].
fn main_field_key() -> egui::Id {
    egui::Id::unique("dialog-main-field")
}

/// Keeps the keyboard in a dialog's main field: it takes the focus whenever nothing else has it,
/// so the user can type at once and after clicking a row.
trait FocusOnce {
    fn request_focus_once(self, ui: &Ui);
}

impl FocusOnce for egui::Response {
    fn request_focus_once(self, ui: &Ui) {
        ui.data_mut(|data| data.insert_temp(main_field_key(), self.id));
        if ui.memory(|memory| memory.focused().is_none()) {
            self.request_focus();
        }
    }
}
