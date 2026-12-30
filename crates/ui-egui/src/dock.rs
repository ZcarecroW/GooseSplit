//! The dock at the end of the window: details of the selected rule, the open connections of
//! excluded apps, what Windows Firewall says about them, and the log.

use std::net::IpAddr;
use std::path::Path;

use egui::{Frame, Margin, RichText, Sense, Ui, vec2};
use goosesplit_core::Rule;
use goosesplit_engine::commands;
use goosesplit_splitdrv::LogLevel;
use goosesplit_winsys::connections::Proto;
use goosesplit_winsys::firewall::Profile;
use serde_json::json;

use crate::app::{App, DockTab, NameDraft};
use crate::backend::{FirewallView, Loadable};
use crate::controller::Controller;
use crate::i18n::{tr, trf, trn};
use crate::icons::Icon;
use crate::rules::{kind_name, rule_status};
use crate::theme::{self, Tokens};
use crate::widgets::{self, Tone, Variant};

/// Seconds between two looks at the connections while their tab is open.
const CONNECTIONS_EVERY: f64 = 2.0;
/// Most lines of one list: a rule's programs and processes, blocked programs, open connections (a
/// download manager has hundreds).
const LISTED: usize = 200;

const TABS: [(DockTab, &str); 4] =
    [(DockTab::Details, "Details"), (DockTab::Connections, "Connections"), (DockTab::Firewall, "Firewall"), (DockTab::Log, "Log")];

pub fn show(app: &mut App, c: &mut Controller, ui: &mut Ui, t: &Tokens) {
    let rect = ui.max_rect();
    ui.painter().vline(rect.left() + 0.5, rect.y_range(), t.hairline());
    ui.spacing_mut().item_spacing.y = 0.0;
    let labels: Vec<&str> = TABS.iter().map(|(_, label)| tr(label)).collect();
    let active = TABS.iter().position(|(tab, _)| *tab == app.ui.dock_tab).unwrap_or(0);
    if let Some(clicked) = widgets::tabs(ui, &labels, active)
        && let Some((tab, _)) = TABS.get(clicked)
    {
        app.ui.dock_tab = *tab;
    }
    let body = Frame::NONE.inner_margin(Margin::same(t.space.pad_panel as i8));
    egui::ScrollArea::vertical().id_salt(("dock", active)).auto_shrink([false, false]).show(ui, |ui| {
        body.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = t.space.stack;
            match app.ui.dock_tab {
                DockTab::Details => details(app, c, ui, t),
                DockTab::Connections => connections(app, c, ui, t),
                DockTab::Firewall => firewall(c, ui, t),
                DockTab::Log => log(c, ui, t),
            }
        });
    });
}

fn muted(text: impl Into<String>, t: &Tokens) -> RichText {
    RichText::new(text).color(t.text.muted)
}

fn faint(text: impl Into<String>, t: &Tokens) -> RichText {
    RichText::new(text).size(t.font.caption).color(t.text.faint)
}

/// A section title inside a panel, over a rule.
fn section(ui: &mut Ui, title: &str, t: &Tokens) {
    ui.add_space(t.space.item);
    ui.label(RichText::new(title).family(theme::semibold()).size(t.font.label));
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, t.hairline());
}

/// A path on one line, cut at the panel's width, with the whole path as its tooltip.
fn path_line(ui: &mut Ui, path: &Path, t: &Tokens) {
    let text = path.display().to_string();
    let name = path.file_name().map_or(text.clone(), |name| name.to_string_lossy().into_owned());
    ui.add(egui::Label::new(RichText::new(name).size(t.font.label)).truncate()).on_hover_text(text);
}

/// One excluded process on a compact line: its id, its program, and a note.
fn process_line(ui: &mut Ui, t: &Tokens, pid: u32, image: &Path, note: &str) {
    let size = vec2(ui.available_width(), t.size.control_sm);
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.label(RichText::new(pid.to_string()).family(egui::FontFamily::Monospace).size(t.font.mono).color(t.text.faint));
        path_line(ui, image, t);
        if !note.is_empty() {
            ui.label(faint(note, t));
        }
    });
}

fn details(app: &mut App, c: &mut Controller, ui: &mut Ui, t: &Tokens) {
    let rule = c.session.selected().and_then(|id| c.session.document().rule(id).cloned());
    let Some(rule) = rule else {
        ui.label(muted(tr("Select a rule to see what it stands for."), t));
        return all_excluded(c, ui, t);
    };
    rule_details(app, c, ui, t, &rule);
}

fn rule_details(app: &mut App, c: &mut Controller, ui: &mut Ui, t: &Tokens, rule: &Rule) {
    widgets::property_row(ui, tr("Name"), |ui, label| {
        // The field's own text lives only while it has focus; otherwise it shows the rule's name
        // as it is now (changed by undo, the CLI or another rule being selected). The id belongs
        // to the rule, so selecting another rule ends the typing run.
        let id = ui.make_persistent_id(("rule-name", rule.id.0));
        if !ui.memory(|memory| memory.has_focus(id)) || app.name_draft.as_ref().is_some_and(|draft| draft.saved != rule.name) {
            app.name_draft = None;
        }
        let draft = app.name_draft.get_or_insert_with(|| NameDraft { text: rule.name.clone(), saved: rule.name.clone() });
        let response = widgets::text_field(ui, id, &mut draft.text, label, false, f32::INFINITY);
        // One typing run is one undo step, saved as typed. `App::step` ends it when the field
        // loses focus; Escape takes it back.
        if response.has_focus() && c.typing != Some(id) {
            c.begin_typing(id);
        }
        // An empty name is not saved, but stays in the field while the new one is typed.
        if response.changed() && !draft.text.trim().is_empty() && draft.text != rule.name {
            c.run(commands::RULE_RENAME, json!({ "id": rule.id.0, "name": draft.text }));
            // The engine tidies names (spaces at the ends): remember what it made of this one.
            draft.saved = c.session.document().rule(rule.id).map_or_else(String::new, |rule| rule.name.clone());
        }
    });
    widgets::property_row(ui, tr("Type"), |ui, _| {
        ui.label(kind_name(rule.kind));
    });
    widgets::property_row(ui, tr("Status"), |ui, _| {
        let (tone, text) = rule_status(c, rule);
        widgets::status_note(ui, tone, &text);
    });
    let target_label = match rule.kind {
        goosesplit_core::RuleKind::StoreApp => tr("Package"),
        _ => tr("Path"),
    };
    section(ui, target_label, t);
    ui.horizontal(|ui| {
        if widgets::icon_button(ui, Icon::Copy, tr("Copy to the clipboard"), t.size.control_md, false).clicked() {
            copy(c, ui, rule.target.clone());
        }
        ui.add(egui::Label::new(RichText::new(&rule.target).family(egui::FontFamily::Monospace).size(t.font.mono).color(t.text.muted)).wrap());
    });

    let resolved = c.live.resolved.get(&rule.id);
    let exes = resolved.map_or(&[][..], |resolved| &resolved.exes);
    if rule.kind != goosesplit_core::RuleKind::Exe {
        section(ui, &trf("Programs ({n})", &[("n", &exes.len())]), t);
        if resolved.is_none() {
            ui.label(faint(tr("Looking…"), t));
        }
        for exe in exes.iter().take(LISTED) {
            path_line(ui, exe, t);
        }
        and_more(ui, t, exes.len());
    }
    let running = c.live.running(rule.id);
    let all = running.len();
    section(ui, &trf("Running now ({n})", &[("n", &all)]), t);
    if all == 0 {
        ui.label(faint(tr("None of its programs is running as an excluded process."), t));
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = t.space.tight;
        for process in running.into_iter().take(LISTED) {
            process_line(ui, t, process.pid, &process.image, "");
        }
        and_more(ui, t, all);
    });
    ui.add_space(t.space.item);
    ui.label(faint(tr("Processes started by an excluded program go around the VPN too. A connection that was open before the rule existed moves over when it is opened again."), t));
}

/// Says how many of `all` lines a list cut at [`LISTED`] leaves out.
fn and_more(ui: &mut Ui, t: &Tokens, all: usize) {
    if all > LISTED {
        ui.label(faint(trf("and {n} more", &[("n", &(all - LISTED))]), t));
    }
}

/// Every excluded process, for when no rule is selected.
fn all_excluded(c: &Controller, ui: &mut Ui, t: &Tokens) {
    let excluded = &c.live.status.excluded;
    section(ui, &trf("Going around the VPN now ({n})", &[("n", &excluded.len())]), t);
    if excluded.is_empty() {
        ui.label(faint(tr("No process."), t));
    }
    ui.spacing_mut().item_spacing.y = t.space.tight;
    for process in excluded.iter().take(LISTED) {
        process_line(ui, t, process.pid, &process.image, if process.inherited { tr("started by an excluded app") } else { "" });
    }
    and_more(ui, t, excluded.len());
}

fn connections(app: &mut App, c: &mut Controller, ui: &mut Ui, t: &Tokens) {
    // Fresh data while the tab can be seen: a hidden window may still draw a frame now and then.
    if c.window_visible {
        let now = ui.input(|input| input.time);
        if now - app.connections_asked >= CONNECTIONS_EVERY {
            app.connections_asked = now;
            c.backend.load_connections(&c.live);
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(CONNECTIONS_EVERY));
    }

    let status = &c.live.status;
    let via = |local: IpAddr| -> (Option<Tone>, &'static str) {
        let of = |adapter: &Option<goosesplit_splitdrv::Adapter>| {
            adapter.as_ref().is_some_and(|adapter| adapter.ipv4.map(IpAddr::V4) == Some(local) || adapter.ipv6.map(IpAddr::V6) == Some(local))
        };
        if of(&status.internet) {
            (Some(Tone::Good), tr("Direct"))
        } else if of(&status.tunnel) {
            (Some(Tone::Warn), tr("VPN"))
        } else if local.is_loopback() {
            (None, tr("Local"))
        } else {
            (None, tr("Other"))
        }
    };
    // Only connections to somewhere: listening sockets and unconnected UDP say nothing about the route.
    let mut shown: Vec<_> =
        c.live.connections.iter().filter(|connection| connection.remote.is_some_and(|remote| !remote.ip().is_loopback())).collect();
    // Those that still use the VPN first: they are what the note below is about, and a download
    // manager's hundreds would push them out of the list.
    shown.sort_by_key(|connection| via(connection.local.ip()).0 != Some(Tone::Warn));
    ui.label(muted(trn("{n} open connection of excluded apps", "{n} open connections of excluded apps", shown.len()), t));
    if status.excluded.is_empty() {
        ui.label(faint(tr("No excluded app is running."), t));
    }
    for connection in shown.iter().take(LISTED) {
        let Some(remote) = connection.remote else { continue };
        let image = status.excluded.iter().find(|process| process.pid == connection.pid).map(|process| process.image.clone());
        let name = image.as_deref().and_then(Path::file_name).map_or_else(|| connection.pid.to_string(), |name| name.to_string_lossy().into_owned());
        let proto = match connection.proto {
            Proto::Tcp => "TCP",
            Proto::Udp => "UDP",
        };
        let (tone, route) = via(connection.local.ip());
        ui.horizontal(|ui| {
            widgets::status_dot(ui, tone, route);
            ui.add(egui::Label::new(RichText::new(name).size(t.font.label)).truncate());
        });
        ui.label(RichText::new(format!("{proto}  {remote}")).family(egui::FontFamily::Monospace).size(t.font.mono).color(t.text.faint));
    }
    and_more(ui, t, shown.len());
    ui.add_space(t.space.item);
    ui.label(faint(tr("\"VPN\" on an excluded app is a connection from before the rule applied. It moves over when the app opens it again."), t));
}

fn profile_name(profile: Profile) -> &'static str {
    match profile {
        Profile::Domain => tr("Domain"),
        Profile::Private => tr("Private"),
        Profile::Public => tr("Public"),
    }
}

/// The report is made by [`Controller::check_firewall`], on its own whenever the programs or the
/// direct adapter change.
fn firewall(c: &mut Controller, ui: &mut Ui, t: &Tokens) {
    ui.label(muted(
        tr("An excluded app leaves through your normal network adapter, so Windows Firewall judges it by the rules for that network."),
        t,
    ));
    ui.horizontal(|ui| {
        if widgets::button_with_icon(ui, Icon::Refresh, tr("Check again"), Variant::Secondary).clicked() {
            c.check_firewall();
        }
    });
    let view = match &c.live.firewall {
        Loadable::Ready(view) => view.clone(),
        Loadable::Loading => return drop(ui.label(faint(tr("Reading the firewall rules…"), t))),
        Loadable::Idle => return drop(ui.label(faint(tr("The firewall rules have not been read yet."), t))),
    };
    firewall_report(c, ui, t, &view);
}

/// Puts `text` on the clipboard and says so: the button itself shows nothing.
fn copy(c: &mut Controller, ui: &Ui, text: String) {
    c.live.notices.push((trf("Copied: {text}", &[("text", &text)]), false));
    ui.ctx().copy_text(text);
}

fn firewall_report(c: &mut Controller, ui: &mut Ui, t: &Tokens, view: &FirewallView) {
    section(ui, tr("Direct connection"), t);
    let adapter = view.direct_adapter.clone().unwrap_or_else(|| tr("none").to_owned());
    widgets::property_row(ui, tr("Adapter"), |ui, _| drop(ui.label(adapter)));
    let Some(profile) = view.direct_profile else {
        ui.label(faint(tr("The firewall profile of the direct connection could not be determined."), t));
        return;
    };
    widgets::property_row(ui, tr("Profile"), |ui, _| drop(ui.label(profile_name(profile))));
    let state = view.report.profiles.iter().find(|state| state.profile == profile);
    let policy = match state {
        Some(state) if !state.firewall_enabled => tr("Firewall off for this profile"),
        Some(state) if state.outbound_blocked_by_default => tr("Blocked unless a rule allows"),
        Some(_) => tr("Allowed unless a rule blocks"),
        None => tr("Unknown"),
    };
    widgets::property_row(ui, tr("Outbound"), |ui, _| drop(ui.label(policy)));

    let blocked = view.blocked();
    section(ui, &trf("Excluded programs ({n})", &[("n", &view.report.apps.len())]), t);
    if view.report.apps.is_empty() {
        ui.label(faint(tr("No rule stands for a program yet."), t));
        return;
    }
    if blocked.is_empty() {
        widgets::status_note(ui, Some(Tone::Good), tr("Windows Firewall lets all of them out on this connection."));
        return;
    }
    widgets::status_note(
        ui,
        Some(Tone::Warn),
        &trn("{n} program is blocked on this connection", "{n} programs are blocked on this connection", blocked.len()),
    );
    let how = if view.needs_rules() {
        trf(
            "Create an outbound allow rule for each program below that covers the {profile} profile. In Windows Firewall Control: Rules Panel, new rule, Program = the path, Direction = Outbound, Action = Allow, Location = {profile} or All.",
            &[("profile", &profile_name(profile))],
        )
    } else {
        trf(
            "A block rule for the {profile} profile stops each program below. Remove or narrow that rule to let the program out.",
            &[("profile", &profile_name(profile))],
        )
    };
    ui.label(muted(how, t));
    for exe in blocked.iter().take(LISTED) {
        ui.horizontal(|ui| {
            let label = trf("Copy the path of {name}", &[("name", &exe.file_name().unwrap_or_default().to_string_lossy())]);
            if widgets::icon_button(ui, Icon::Copy, &label, t.size.control_md, false).clicked() {
                copy(c, ui, exe.display().to_string());
            }
            ui.add(egui::Label::new(RichText::new(exe.display().to_string()).family(egui::FontFamily::Monospace).size(t.font.mono)).wrap());
        });
    }
    and_more(ui, t, blocked.len());
    ui.add_space(t.space.item);
    ui.label(faint(tr("GooseSplit never creates or changes firewall rules."), t));
}

fn log(c: &Controller, ui: &mut Ui, t: &Tokens) {
    let lines = &c.live.status.log;
    if lines.is_empty() {
        ui.label(faint(tr("Nothing has happened yet."), t));
    }
    ui.spacing_mut().item_spacing.y = t.space.inline;
    // Newest first: what just happened is what people look for.
    for line in lines.iter().rev() {
        let ink = match line.level {
            LogLevel::Detail => t.text.faint,
            LogLevel::Info => t.text.muted,
            LogLevel::Warning => t.status.warn.fg,
            LogLevel::Error => t.status.bad.fg,
        };
        ui.horizontal_top(|ui| {
            ui.label(RichText::new(clock(line.time)).family(egui::FontFamily::Monospace).size(t.font.mono).color(t.text.faint));
            ui.add(egui::Label::new(RichText::new(&line.text).size(t.font.label).color(ink)).wrap());
        });
    }
}

/// A moment in local time, by a `strftime` format.
pub(crate) fn local_time(time: std::time::SystemTime, format: &str) -> String {
    jiff::Timestamp::try_from(time)
        .map_or_else(|_| String::new(), |time| time.to_zoned_datetime(jiff::tz::TimeZone::system()).strftime(format).to_string())
}

/// The local time of day of a log line, as `HH:MM:SS`.
fn clock(time: std::time::SystemTime) -> String {
    local_time(time, "%H:%M:%S")
}
