//! The house controls, painted from theme tokens. Screens use these, not ad hoc styling, so the
//! look changes in one place. Every control reports a role and a name to the accessibility tree.

use std::ops::RangeInclusive;

use egui::{Align2, Color32, CornerRadius, FontId, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

use crate::icons::{self, Icon};
use crate::theme::{self, Tokens};

/// Side padding of a push button.
const BUTTON_PAD: f32 = 12.0;
/// Width of the focus ring.
const FOCUS: f32 = 2.0;
/// Thickness of a slider's groove.
const SLIDER_GROOVE: f32 = 3.0;
/// Radius of a slider's knob.
const SLIDER_KNOB: f32 = 6.0;
/// Seconds a hover, press or switch change takes.
const MOTION_FAST: f32 = 0.08;

/// How loud a push button is. At most one primary per surface.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// Strong accent fill, for the surface's main action.
    Primary,
    /// Control fill with an edge.
    Secondary,
    /// No fill until hovered.
    Ghost,
    /// The bad status colours, for an action that cannot be taken back. Never the default
    /// button: Enter does not press it.
    Danger,
}

/// Shows that a control has the keyboard focus.
pub(crate) fn focus_ring(ui: &Ui, response: &Response, rect: Rect, radius: CornerRadius, tokens: &Tokens) {
    if response.has_focus() {
        ui.painter().rect_stroke(rect.expand(FOCUS), radius, Stroke::new(FOCUS, tokens.line.focus), egui::StrokeKind::Outside);
    }
}

fn button_colors(tokens: &Tokens, variant: Variant, response: &Response, enabled: bool) -> (Color32, Color32, Color32) {
    let (hovered, pressed) = (response.hovered() && enabled, response.is_pointer_button_down_on() && enabled);
    let pick = |rest: Color32, hover: Color32, press: Color32| {
        if pressed {
            press
        } else if hovered {
            hover
        } else {
            rest
        }
    };
    let (fill, edge, ink) = match variant {
        Variant::Primary => {
            (pick(tokens.accent.strong, tokens.accent.strong_hover, tokens.accent.strong_pressed), Color32::TRANSPARENT, tokens.text.on_accent)
        }
        Variant::Secondary => (pick(tokens.surface.control, tokens.state.hover, tokens.state.pressed), tokens.line.control_edge, tokens.text.normal),
        Variant::Ghost => (pick(Color32::TRANSPARENT, tokens.state.hover, tokens.state.pressed), Color32::TRANSPARENT, tokens.text.normal),
        Variant::Danger => {
            let bad = &tokens.status.bad;
            (pick(bad.bg, bad.border, bad.border), bad.border, bad.fg)
        }
    };
    if enabled { (fill, edge, ink) } else { (tokens.surface.panel, tokens.line.divider, tokens.text.disabled) }
}

/// A pill-shaped push button, as wide as its label.
pub fn button(ui: &mut Ui, label: &str, variant: Variant) -> Response {
    button_at_least(ui, label, variant, 0.0)
}

/// A pill-shaped push button that is at least `least_width` wide: a dialog's footer buttons.
pub fn button_at_least(ui: &mut Ui, label: &str, variant: Variant, least_width: f32) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let enabled = ui.is_enabled();
    let font = FontId::new(tokens.font.label, egui::FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, tokens.text.normal);
    let size = vec2((galley.size().x + 2.0 * BUTTON_PAD).max(least_width), tokens.size.control_md);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let (fill, edge, ink) = button_colors(&tokens, variant, &response, enabled);
    // A pill: the radius is half the height.
    let radius = CornerRadius::same((rect.height() / 2.0) as u8);
    ui.painter().rect(rect, radius, fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    ui.painter().galley_with_override_text_color(rect.center() - galley.size() / 2.0, galley, ink);
    focus_ring(ui, &response, rect, radius, &tokens);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    response
}

/// The focus ring of a row that fills its list's width: inside the row, where no neighbour covers it.
pub(crate) fn row_focus_ring(ui: &Ui, response: &Response, rect: Rect, tokens: &Tokens) {
    focus_ring(ui, response, rect.shrink(2.0 * FOCUS), CornerRadius::ZERO, tokens);
}

/// A pill-shaped push button with an icon before its label.
pub fn button_with_icon(ui: &mut Ui, icon: Icon, label: &str, variant: Variant) -> Response {
    button_with_icon_at_most(ui, icon, label, variant, f32::INFINITY)
}

/// The same with room for at most `text_width` points of text: for names the user chose.
pub fn button_with_icon_at_most(ui: &mut Ui, icon: Icon, label: &str, variant: Variant, text_width: f32) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let enabled = ui.is_enabled();
    let font = FontId::new(tokens.font.label, egui::FontFamily::Proportional);
    let galley = elided(ui, label, font, tokens.text.normal, text_width);
    let icon_size = tokens.size.icon_sm;
    let size = vec2(galley.size().x + icon_size + tokens.space.inline + 2.0 * BUTTON_PAD, tokens.size.control_md);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let (fill, edge, ink) = button_colors(&tokens, variant, &response, enabled);
    let radius = CornerRadius::same((rect.height() / 2.0) as u8);
    ui.painter().rect(rect, radius, fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    icons::paint(ui, icon, pos2(rect.left() + BUTTON_PAD + icon_size / 2.0, rect.center().y), icon_size, ink);
    let text_at = pos2(rect.left() + BUTTON_PAD + icon_size + tokens.space.inline, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley_with_override_text_color(text_at, galley, ink);
    focus_ring(ui, &response, rect, radius, &tokens);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    response
}

/// A square button that shows only an icon. `label` names it for assistive technology and the
/// tooltip; `on` shows a toggled state.
pub fn icon_button(ui: &mut Ui, icon: Icon, label: &str, side: f32, on: bool) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::click());
    let fill = if on {
        tokens.accent.soft
    } else if response.is_pointer_button_down_on() && enabled {
        tokens.state.pressed
    } else if response.hovered() && enabled {
        tokens.state.hover
    } else {
        Color32::TRANSPARENT
    };
    let ink = if !enabled {
        tokens.text.disabled
    } else if on || response.hovered() {
        tokens.text.normal
    } else {
        tokens.text.muted
    };
    let radius = CornerRadius::same(tokens.radius.control);
    ui.painter().rect_filled(rect, radius, fill);
    icons::paint(ui, icon, rect.center(), tokens.size.icon_md.min(side - 4.0), ink);
    focus_ring(ui, &response, rect, radius, &tokens);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, on, label));
    response.on_hover_text(label)
}

/// An on/off switch: a pill with a knob, filled with the accent when on. Returns the response;
/// `clicked()` means the user asked to flip it. `label` names it for assistive technology.
pub fn switch(ui: &mut Ui, on: bool, label: &str) -> Response {
    /// Width and height of the switch's pill.
    const SIZE: egui::Vec2 = vec2(28.0, 16.0);
    /// Gap between the knob and the pill's edge.
    const INSET: f32 = 2.0;
    let tokens = Tokens::get(ui.ctx());
    let enabled = ui.is_enabled();
    let (rect, response) = ui.allocate_exact_size(vec2(SIZE.x, tokens.size.control_md.max(SIZE.y)), Sense::click());
    let pill = Rect::from_center_size(rect.center(), SIZE);
    let radius = CornerRadius::same((SIZE.y / 2.0) as u8);
    let travel = ui.ctx().animate_bool_with_time(response.id, on, MOTION_FAST);
    let fill = if !enabled {
        tokens.surface.control
    } else if on {
        tokens.accent.solid
    } else {
        tokens.surface.sunken
    };
    let edge = if on && enabled { Color32::TRANSPARENT } else { tokens.line.control_edge };
    ui.painter().rect(pill, radius, fill, Stroke::new(1.0, edge), egui::StrokeKind::Inside);
    let knob_radius = SIZE.y / 2.0 - INSET;
    let (start, end) = (pill.left() + INSET + knob_radius, pill.right() - INSET - knob_radius);
    let knob = pos2(start + (end - start) * travel, pill.center().y);
    ui.painter().circle_filled(knob, knob_radius, if enabled { tokens.surface.knob } else { tokens.text.disabled });
    focus_ring(ui, &response, pill, radius, &tokens);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, enabled, on, label));
    response.on_hover_text(label)
}

/// A row of tabs over a panel. Returns the tab that was clicked. The strip is drawn on the
/// window background; the active tab sits on the panel surface.
pub fn tabs(ui: &mut Ui, labels: &[&str], active: usize) -> Option<usize> {
    let tokens = Tokens::get(ui.ctx());
    let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), tokens.size.panel_header), Sense::hover());
    ui.painter().rect_filled(strip, 0.0, tokens.surface.background);
    ui.painter().hline(strip.x_range(), strip.bottom() - 0.5, tokens.hairline());
    let font = FontId::new(tokens.font.label, egui::FontFamily::Proportional);
    let mut clicked = None;
    let mut left = strip.left();
    for (index, label) in labels.iter().enumerate() {
        let galley = ui.painter().layout_no_wrap((*label).to_owned(), font.clone(), tokens.text.normal);
        let rect = Rect::from_min_size(pos2(left, strip.top()), vec2(galley.size().x + 2.0 * BUTTON_PAD, strip.height()));
        left = rect.right();
        let response = ui.interact(rect, ui.scope_id().with(("tab", index)), Sense::click());
        let selected = index == active;
        if selected {
            ui.painter().rect_filled(rect, 0.0, tokens.surface.panel);
            ui.painter().vline(rect.right() - 0.5, rect.y_range(), tokens.hairline());
        } else if response.hovered() {
            ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), 0.0, tokens.state.hover);
        }
        let ink = if selected { tokens.text.normal } else { tokens.text.faint };
        ui.painter().galley_with_override_text_color(rect.center() - galley.size() / 2.0, galley, ink);
        focus_ring(ui, &response, rect.shrink(FOCUS), CornerRadius::ZERO, &tokens);
        response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, *label));
        if response.clicked() {
            clicked = Some(index);
        }
    }
    clicked
}

/// How a message is coloured.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Good,
    Warn,
    Bad,
}

impl Tone {
    pub fn colors(self, tokens: &Tokens) -> &theme::Tone {
        match self {
            Tone::Info => &tokens.status.info,
            Tone::Good => &tokens.status.good,
            Tone::Warn => &tokens.status.warn,
            Tone::Bad => &tokens.status.bad,
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Tone::Info => Icon::Info,
            Tone::Good => Icon::CircleCheck,
            Tone::Warn | Tone::Bad => Icon::Warning,
        }
    }
}

/// A full-width message bar under the toolbar, with buttons at its right end: the first is the
/// main one and sits rightmost. Returns the index of the button clicked.
pub fn banner(ui: &mut Ui, tone: Tone, text: &str, actions: &[&str]) -> Option<usize> {
    let tokens = Tokens::get(ui.ctx());
    let colors = tone.colors(&tokens);
    let mut clicked = None;
    let margin = egui::Margin::symmetric(tokens.space.pad_panel as i8, tokens.space.inline as i8);
    let frame = egui::Frame::NONE.fill(colors.bg).inner_margin(margin).show(ui, |ui| {
        ui.horizontal(|ui| {
            let (icon_rect, _) = ui.allocate_exact_size(vec2(tokens.size.icon_md, tokens.size.control_md), Sense::hover());
            icons::paint(ui, tone.icon(), icon_rect.center(), tokens.size.icon_md, colors.fg);
            let message = egui::Label::new(egui::RichText::new(text).color(colors.fg)).truncate();
            if actions.is_empty() {
                ui.add(message);
            } else {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    for (index, action) in actions.iter().enumerate() {
                        let variant = if index == 0 { Variant::Secondary } else { Variant::Ghost };
                        if button(ui, action, variant).clicked() {
                            clicked = Some(index);
                        }
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| ui.add(message));
                });
            }
        });
    });
    let rect = frame.response.rect;
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, colors.border));
    clicked
}

/// Radius of the dot before a status.
const DOT: f32 = 3.5;

/// A small status word with a coloured dot before it, on one line. `None` is the quiet, neutral
/// state. For a sentence, or a text from Windows, use [`status_note`].
pub fn status_dot(ui: &mut Ui, tone: Option<Tone>, text: &str) {
    let tokens = Tokens::get(ui.ctx());
    let ink = tone.map_or(tokens.text.faint, |tone| tone.colors(&tokens).fg);
    let font = FontId::new(tokens.font.label, egui::FontFamily::Proportional);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, ink);
    let size = vec2(galley.size().x + 2.0 * DOT + tokens.space.inline, tokens.size.control_sm);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let dot = tone.map_or(tokens.line.control_edge, |tone| tone.colors(&tokens).solid);
    ui.painter().circle_filled(pos2(rect.left() + DOT, rect.center().y), DOT, dot);
    ui.painter().galley(pos2(rect.left() + 2.0 * DOT + tokens.space.inline, rect.center().y - galley.size().y / 2.0), galley, ink);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
}

/// Like [`status_dot`], but wrapped at the width that is left, with the dot beside the first line.
pub fn status_note(ui: &mut Ui, tone: Option<Tone>, text: &str) {
    let tokens = Tokens::get(ui.ctx());
    let ink = tone.map_or(tokens.text.faint, |tone| tone.colors(&tokens).fg);
    let font = FontId::new(tokens.font.label, egui::FontFamily::Proportional);
    let left = 2.0 * DOT + tokens.space.inline;
    let galley = ui.painter().layout(text.to_owned(), font, ink, (ui.available_width() - left).max(0.0));
    let line = galley.rows.first().map_or(0.0, |row| row.height());
    // One line takes as much room as `status_dot` does.
    let pad = ((tokens.size.control_sm - line) / 2.0).max(0.0);
    let (rect, response) = ui.allocate_exact_size(vec2(left + galley.size().x, galley.size().y + 2.0 * pad), Sense::hover());
    let dot = tone.map_or(tokens.line.control_edge, |tone| tone.colors(&tokens).solid);
    ui.painter().circle_filled(pos2(rect.left() + DOT, rect.top() + pad + line / 2.0), DOT, dot);
    ui.painter().galley(pos2(rect.left() + left, rect.top() + pad), galley, ink);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
}

/// A search field with a magnifier and a hint text, which also names it for assistive technology.
pub fn search_field(ui: &mut Ui, text: &mut String, hint: &str, width: f32) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let font = FontId::new(tokens.font.body, egui::FontFamily::Proportional);
    let icon_room = tokens.size.icon_md + tokens.space.item;
    let response = ui
        .scope(|ui| {
            ui.visuals_mut().selection.stroke = Stroke::new(1.0, tokens.line.control_edge);
            let hint = egui::RichText::new(hint).color(tokens.text.faint);
            let margin = egui::Margin { left: icon_room as i8, right: tokens.space.pad_control as i8, top: 2, bottom: 2 };
            let field = egui::TextEdit::singleline(text).desired_width(width - icon_room).font(font).hint_text(hint).margin(margin);
            ui.add(field.align(Align2::LEFT_CENTER))
        })
        .inner;
    let icon_at = pos2(response.rect.left() + icon_room / 2.0 + 1.0, response.rect.center().y);
    icons::paint(ui, Icon::Magnifier, icon_at, tokens.size.icon_sm, tokens.text.faint);
    focus_ring(ui, &response, response.rect, CornerRadius::same(tokens.radius.control), &tokens);
    response
}

/// A docked panel's header: the title in the title role over a divider.
pub fn panel_header(ui: &mut Ui, title: &str) {
    let tokens = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), tokens.size.panel_header), Sense::hover());
    let font = FontId::new(tokens.font.title, theme::semibold());
    ui.painter().text(pos2(rect.left() + tokens.space.pad_panel, rect.center().y), Align2::LEFT_CENTER, title, font, tokens.text.normal);
    ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, tokens.hairline());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, title));
}

/// One row of a list. Selection is the neutral selected fill, not the accent.
pub fn list_row(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), tokens.size.control_md), Sense::click());
    let fill = match (selected, response.hovered()) {
        (true, true) => tokens.state.selected_hover,
        (true, false) => tokens.state.selected,
        (false, true) => tokens.state.hover,
        (false, false) => Color32::TRANSPARENT,
    };
    let ink = if selected { tokens.text.on_selected } else { tokens.text.normal };
    ui.painter().rect_filled(rect, 0.0, fill);
    let font = FontId::new(tokens.font.body, egui::FontFamily::Proportional);
    ui.painter().text(pos2(rect.left() + tokens.space.pad_panel, rect.center().y), Align2::LEFT_CENTER, label, font, ink);
    focus_ring(ui, &response, rect.shrink(FOCUS), CornerRadius::ZERO, &tokens);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, label));
    response
}

/// A property row: the label in an aligned column, then the control. The closure gets the label's
/// id so the control can name itself (`text_field` takes it; other controls call
/// `response.labelled_by(id)`): an unnamed control is invisible to a screen reader.
pub fn property_row(ui: &mut Ui, label: &str, control: impl FnOnce(&mut Ui, egui::Id)) {
    /// Width of the label column of a property row.
    const LABEL_COLUMN: f32 = 72.0;
    let tokens = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        let size = vec2(LABEL_COLUMN, tokens.size.control_md);
        let text = egui::RichText::new(label).size(tokens.font.label).color(tokens.text.muted);
        let column = ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
            // The column keeps its width under a short label, so the controls of all rows line up.
            ui.set_min_width(LABEL_COLUMN);
            ui.label(text)
        });
        control(ui, column.inner.id);
    });
}

/// One line of text laid out to at most `width`, ending in an ellipsis where it would not fit.
pub fn elided(ui: &Ui, text: &str, font: FontId, ink: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, ink);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    ui.painter().layout_job(job)
}

/// A single-line text field in the house style, named by the label beside it. `mono` is for
/// numbers and codes. Derive `id` from what the field edits, never from text that changes with
/// state: a new id loses the keyboard focus.
pub fn text_field(ui: &mut Ui, id: egui::Id, text: &mut String, labelled_by: egui::Id, mono: bool, width: f32) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let font =
        if mono { FontId::new(tokens.font.mono, egui::FontFamily::Monospace) } else { FontId::new(tokens.font.body, egui::FontFamily::Proportional) };
    let response = ui
        .scope(|ui| {
            // The house focus ring below is the focus cue; the field's own edge stays as it is.
            ui.visuals_mut().selection.stroke = Stroke::new(1.0, tokens.line.control_edge);
            ui.add(egui::TextEdit::singleline(text).id(id).desired_width(width).font(font).align(Align2::LEFT_CENTER))
        })
        .inner
        .labelled_by(labelled_by);
    focus_ring(ui, &response, response.rect, CornerRadius::same(tokens.radius.control), &tokens);
    response
}

/// A horizontal slider: a thin groove, filled in the accent up to a round knob. Arrow keys move
/// it by `step` while it has focus. The caller shows the value as text beside it.
///
/// It senses drags only: a press on the groove starts a drag at once, so `drag_started` and
/// `drag_stopped` bracket every pointer change and the caller can make it one undo step.
pub fn slider(ui: &mut Ui, value: &mut f32, range: RangeInclusive<f32>, step: f32, width: f32, label: &str) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let enabled = ui.is_enabled();
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, tokens.size.control_md), Sense::drag());
    let (low, high) = (*range.start(), *range.end());
    let before = *value;
    // The knob's centre travels inside the widget, so the knob never hangs over either end.
    let travel = rect.shrink2(vec2(SLIDER_KNOB, 0.0)).x_range();
    if let Some(pointer) = response.interact_pointer_pos()
        && travel.span() > 0.0
    {
        *value = low + ((pointer.x - travel.min) / travel.span()).clamp(0.0, 1.0) * (high - low);
    }
    if response.has_focus() {
        // Left and right belong to the slider while it has focus, not to focus navigation.
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() }));
        let presses = ui.input(|input| input.num_presses(egui::Key::ArrowRight) as f32 - input.num_presses(egui::Key::ArrowLeft) as f32);
        *value += presses * step;
    }
    *value = ((*value / step).round() * step).clamp(low, high);
    if *value != before {
        response.mark_changed();
    }

    let fraction = if high > low { (*value - low) / (high - low) } else { 0.0 };
    let knob = pos2(travel.min + fraction * travel.span(), rect.center().y);
    let groove = Rect::from_min_max(pos2(travel.min, knob.y - SLIDER_GROOVE / 2.0), pos2(travel.max, knob.y + SLIDER_GROOVE / 2.0));
    let painter = ui.painter();
    painter.rect_filled(groove, SLIDER_GROOVE / 2.0, tokens.line.control_edge);
    let filled = Rect::from_min_max(groove.min, pos2(knob.x, groove.max.y));
    painter.rect_filled(filled, SLIDER_GROOVE / 2.0, if enabled { tokens.accent.solid } else { tokens.text.disabled });
    painter.circle(knob, SLIDER_KNOB, tokens.surface.knob, Stroke::new(1.0, tokens.line.border));
    if response.has_focus() {
        painter.circle_stroke(knob, SLIDER_KNOB + FOCUS, Stroke::new(FOCUS, tokens.line.focus));
    }
    response.widget_info(|| egui::WidgetInfo::slider(enabled, f64::from(*value), label));
    response
}
