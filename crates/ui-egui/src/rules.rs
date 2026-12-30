//! The centre of the window: the active profile's rules, one row per app that goes around the VPN.

use std::path::{Path, PathBuf};

use egui::{FontId, Rect, RichText, Sense, Ui, pos2, vec2};
use goosesplit_core::{Rule, RuleKind};
use goosesplit_engine::commands;
use goosesplit_splitdrv::{DriverState, ExcludedProcess};
use serde_json::{Value, json};

use crate::app::App;
use crate::controller::Controller;
use crate::i18n::{tr, trf, trn};
use crate::icons::{self, AppIcon, Icon};
use crate::menus;
use crate::theme::{self, Tokens};
use crate::widgets::{self, Tone, Variant};

/// Width of the status column of a rule row.
const STATUS_COLUMN: f32 = 190.0;
/// Width of the empty state's text block.
const EMPTY_WIDTH: f32 = 420.0;

/// The icon that stands for a kind of rule.
pub fn kind_icon(kind: RuleKind) -> Icon {
    match kind {
        RuleKind::Exe => Icon::Window,
        RuleKind::Folder => Icon::Folder,
        RuleKind::StoreApp => Icon::Shop,
    }
}

pub fn kind_name(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::Exe => tr("Program"),
        RuleKind::Folder => tr("Folder"),
        RuleKind::StoreApp => tr("Store app"),
    }
}

/// The program whose own icon represents a rule: the program itself, or the first one a folder
/// or Store-app rule stands for.
fn icon_source(c: &Controller, rule: &Rule) -> Option<PathBuf> {
    match rule.kind {
        RuleKind::Exe => Some(PathBuf::from(&rule.target)),
        RuleKind::Folder => None,
        RuleKind::StoreApp => c.live.resolved.get(&rule.id).and_then(|resolved| resolved.exes.first().cloned()),
    }
}

/// Paints a program's own icon, or `fallback` until it is there. Asks the backend for it once.
pub fn paint_app_icon(ui: &Ui, c: &Controller, exe: Option<&Path>, fallback: Icon, rect: Rect, t: &Tokens) {
    if let Some(exe) = exe {
        let (square, pixels) = icons::pixel_square(ui.ctx(), rect.center(), rect.width());
        match icons::app_icon(ui.ctx(), exe, pixels) {
            AppIcon::Ready(texture) => {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter().image(texture, square, uv, egui::Color32::WHITE);
                return;
            }
            AppIcon::Unknown => {
                c.backend.load_icon(exe, pixels);
                icons::requested(ui.ctx(), exe, pixels);
            }
            AppIcon::Missing => {}
        }
    }
    icons::paint(ui, fallback, rect.center(), rect.width().min(t.size.icon_md), t.text.muted);
}

/// The excluded processes that run one of `exes`.
pub fn running_of<'a>(c: &'a Controller, exes: &'a [PathBuf]) -> impl Iterator<Item = &'a ExcludedProcess> {
    c.live.status.excluded.iter().filter(|process| exes.iter().any(|exe| exe.as_os_str().eq_ignore_ascii_case(process.image.as_os_str())))
}

/// What a rule is doing right now, in a few words.
pub fn rule_status(c: &Controller, rule: &Rule) -> (Option<Tone>, String) {
    if !rule.enabled {
        return (None, tr("Paused").to_owned());
    }
    if !c.enabled() {
        return (None, tr("Off").to_owned());
    }
    let resolved = c.live.resolved.get(&rule.id);
    if let Some(problem) = resolved.and_then(|resolved| resolved.problem.as_deref()) {
        return (Some(Tone::Warn), problem.to_owned());
    }
    let status = &c.live.status;
    match status.driver {
        DriverState::Engaged => {}
        DriverState::Ready | DriverState::Unknown if status.tunnel.is_none() => return (None, tr("Waiting for the VPN").to_owned()),
        DriverState::Ready | DriverState::Unknown => return (None, tr("Starting…").to_owned()),
        _ => return (None, tr("Driver not ready").to_owned()),
    }
    match resolved.map_or(0, |resolved| running_of(c, &resolved.exes).count()) {
        0 => (None, tr("Not running").to_owned()),
        n => (Some(Tone::Good), trn("Active: {n} process", "Active: {n} processes", n)),
    }
}

pub fn show(app: &mut App, c: &mut Controller, ui: &mut Ui, t: &Tokens) {
    let rules = c.session.document().active_profile().rules.clone();
    if rules.is_empty() {
        return empty_state(app, c, ui, t);
    }
    let selected = c.session.selected();
    // A click on the empty area below the rows clears the selection.
    let background = ui.interact(ui.max_rect(), ui.scope_id().with("rules-background"), Sense::click());
    let mut actions = Vec::new();
    egui::ScrollArea::vertical().id_salt("rules").auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for rule in &rules {
            row(c, ui, t, rule, selected == Some(rule.id), &mut actions);
        }
    });
    if actions.is_empty() && background.clicked() {
        actions.push((commands::RULE_SELECT, Value::Null));
    }
    for (id, params) in actions {
        c.run(id, params);
    }
}

fn row(c: &Controller, ui: &mut Ui, t: &Tokens, rule: &Rule, selected: bool, actions: &mut Vec<(&'static str, Value)>) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), t.size.row_tall), Sense::click());
    let fill = match (selected, response.hovered()) {
        (true, true) => t.state.selected_hover,
        (true, false) => t.state.selected,
        (false, true) => t.state.hover,
        (false, false) => t.surface.panel,
    };
    ui.painter().rect_filled(rect, 0.0, fill);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, t.hairline());
    widgets::row_focus_ring(ui, &response, rect, t);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, &rule.name));
    if response.clicked() {
        actions.push((commands::RULE_SELECT, json!({ "id": rule.id.0 })));
    }

    let mut content = ui.new_child(
        egui::UiBuilder::new().max_rect(rect.shrink2(vec2(t.space.pad_panel, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let ui = &mut content;
    ui.spacing_mut().item_spacing.x = t.space.item;
    let label = if rule.enabled { trf("Pause {name}", &[("name", &rule.name)]) } else { trf("Resume {name}", &[("name", &rule.name)]) };
    if widgets::switch(ui, rule.enabled, &label).clicked() {
        actions.push((commands::RULE_SET_ENABLED, json!({ "id": rule.id.0, "enabled": !rule.enabled })));
    }
    let (icon_rect, _) = ui.allocate_exact_size(vec2(t.size.icon_lg, t.size.icon_lg), Sense::hover());
    paint_app_icon(ui, c, icon_source(c, rule).as_deref(), kind_icon(rule.kind), icon_rect, t);

    // Name over target, both cut to the room between the icon and the status column.
    let text_left = ui.cursor().left();
    let text_width = (rect.right() - t.space.pad_panel - STATUS_COLUMN - t.size.control_md - text_left - t.space.item).max(0.0);
    let ink = if rule.enabled && c.enabled() { t.text.normal } else { t.text.faint };
    let name = widgets::elided(ui, &rule.name, FontId::new(t.font.body, theme::semibold()), ink, text_width);
    let target = widgets::elided(ui, &rule.target, FontId::new(t.font.caption, egui::FontFamily::Proportional), t.text.faint, text_width);
    let gap = t.space.tight;
    let top = rect.center().y - (name.size().y + gap + target.size().y) / 2.0;
    ui.painter().galley(pos2(text_left, top), name.clone(), ink);
    ui.painter().galley(pos2(text_left, top + name.size().y + gap), target, t.text.faint);

    let mut end = ui.new_child(
        egui::UiBuilder::new().max_rect(rect.shrink2(vec2(t.space.pad_panel, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    let ui = &mut end;
    if response.hovered() || selected || ui.rect_contains_pointer(rect) {
        if widgets::icon_button(ui, Icon::Trash, &trf("Remove {name}", &[("name", &rule.name)]), t.size.control_md, false).clicked() {
            actions.push((commands::RULE_REMOVE, json!({ "id": rule.id.0 })));
        }
    } else {
        ui.add_space(t.size.control_md);
    }
    let (tone, text) = rule_status(c, rule);
    ui.allocate_ui_with_layout(vec2(STATUS_COLUMN, t.size.control_md), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.set_min_width(STATUS_COLUMN);
        let font = FontId::new(t.font.label, egui::FontFamily::Proportional);
        let ink = tone.map_or(t.text.faint, |tone| tone.colors(t).fg);
        /// Room the status dot takes before the text.
        const DOT_ROOM: f32 = 12.0;
        let galley = widgets::elided(ui, &text, font, ink, STATUS_COLUMN - DOT_ROOM);
        let (area, status) = ui.allocate_exact_size(vec2(STATUS_COLUMN, t.size.control_sm), Sense::hover());
        let dot = tone.map_or(t.line.control_edge, |tone| tone.colors(t).solid);
        ui.painter().circle_filled(pos2(area.left() + DOT_ROOM / 3.0, area.center().y), DOT_ROOM / 3.0, dot);
        ui.painter().galley(pos2(area.left() + DOT_ROOM, area.center().y - galley.size().y / 2.0), galley, ink);
        status.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &text));
        status.on_hover_text(&text);
    });
}

fn empty_state(app: &mut App, c: &mut Controller, ui: &mut Ui, t: &Tokens) {
    let ctx = ui.ctx().clone();
    let area = ui.max_rect();
    let block = Rect::from_center_size(area.center(), vec2(EMPTY_WIDTH.min(area.width() - 2.0 * t.space.section), 160.0));
    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(block).layout(egui::Layout::top_down(egui::Align::Center)));
    let ui = &mut content;
    ui.spacing_mut().item_spacing.y = t.space.item;
    // Twice the large icon: the 24-grid drawing at a whole multiple of its grid stays sharp.
    let (mark, _) = ui.allocate_exact_size(vec2(t.size.icon_lg * 2.0, t.size.icon_lg * 2.0), Sense::hover());
    icons::paint(ui, Icon::Split, mark.center(), mark.width(), t.text.faint);
    ui.label(RichText::new(tr("No apps go around the VPN yet")).family(theme::semibold()).size(t.font.heading));
    ui.label(RichText::new(tr("Add an app and its traffic uses your normal connection while everything else stays in the VPN.")).color(t.text.muted));
    ui.add_space(t.space.item);
    let font = FontId::new(t.font.label, egui::FontFamily::Proportional);
    let hint = ui.painter().layout_no_wrap(tr("or add a program, a folder or a Store app from the toolbar").to_owned(), font, t.text.faint);
    if widgets::button_with_icon(ui, Icon::WindowPlus, tr("Add a running app…"), Variant::Primary).clicked() {
        menus::invoke(app, c, &ctx, menus::RULE_ADD_RUNNING);
    }
    let (hint_rect, _) = ui.allocate_exact_size(hint.size(), Sense::hover());
    ui.painter().galley(hint_rect.min, hint, t.text.faint);
}
