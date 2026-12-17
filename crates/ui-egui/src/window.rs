//! Window chrome for the app-drawn title bar: moving and maximizing from the bar, the caption
//! buttons, and resizing from the edges. macOS keeps its own traffic lights.

use egui::{Color32, Rect, Response, Sense, Stroke, Ui, vec2};

use crate::theme::{CAPTION_CLOSE_HOVER, CAPTION_CLOSE_TEXT, Tokens};

/// How far in from the window's edges a drag resizes.
const RESIZE_EDGE: f32 = 5.0;
/// A corner takes this much of each edge next to it.
const RESIZE_CORNER: f32 = 15.0;
/// Width of one caption button.
const CAPTION_WIDTH: f32 = 46.0;
/// Half the side of a caption glyph.
const GLYPH: f32 = 5.0;
/// Room for the macOS traffic lights at the start of the title bar.
const MAC_LIGHTS: f32 = 76.0;

/// Whether the app draws the caption buttons (not on macOS, which keeps its traffic lights).
pub fn draws_caption_buttons() -> bool {
    !cfg!(target_os = "macos")
}

/// The viewport settings that hand the title bar to the app.
pub fn chromeless(viewport: egui::ViewportBuilder) -> egui::ViewportBuilder {
    if cfg!(target_os = "macos") {
        viewport.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false)
    } else {
        viewport.with_decorations(false)
    }
}

/// Space to leave at the start of the title bar.
pub fn leading_inset() -> f32 {
    if cfg!(target_os = "macos") { MAC_LIGHTS } else { 0.0 }
}

/// Dragging the bar's empty space moves the window; a double click maximizes or restores it.
/// Call before drawing the bar's controls so they stay on top.
pub fn title_bar_drag(ui: &mut Ui) {
    let bar = ui.max_rect();
    let rect = Rect::from_min_max(bar.min + vec2(RESIZE_EDGE, RESIZE_EDGE), bar.max - vec2(RESIZE_EDGE, 0.0));
    let response = ui.interact(rect, ui.scope_id().with("title-bar-drag"), Sense::click_and_drag());
    if response.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if response.double_clicked() {
        let maximized = ui.input(|input| input.viewport().maximized.unwrap_or(false));
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Caption {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// Close, maximize or restore, and minimize, for a right-to-left layout so close ends at the edge.
pub fn caption_buttons(ui: &mut Ui, height: f32) {
    let ctx = ui.ctx().clone();
    let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
    if caption_button(ui, Caption::Close, height).clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
    let size = if maximized { Caption::Restore } else { Caption::Maximize };
    if caption_button(ui, size, height).clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
    }
    if caption_button(ui, Caption::Minimize, height).clicked() {
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
    }
}

fn caption_button(ui: &mut Ui, button: Caption, height: f32) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(CAPTION_WIDTH, height), Sense::hover());
    // The resize band along the top (and the end edge, for close) stays free.
    let end = if button == Caption::Close { RESIZE_EDGE } else { 0.0 };
    let hit = Rect::from_min_max(rect.min + vec2(0.0, RESIZE_EDGE), rect.max - vec2(end, 0.0));
    let response = ui.interact(hit, ui.scope_id().with(("caption", button as u8)), Sense::click());
    let (fill, ink) = match (button, response.hovered()) {
        (Caption::Close, true) => (CAPTION_CLOSE_HOVER, CAPTION_CLOSE_TEXT),
        (_, true) => (tokens.state.hover, tokens.text.normal),
        (_, false) => (Color32::TRANSPARENT, tokens.text.muted),
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 0.0, fill);
    let (c, s, stroke) = (rect.center(), GLYPH, Stroke::new(1.0, ink));
    let label = match button {
        Caption::Minimize => {
            painter.hline(c.x - s..=c.x + s, c.y, stroke);
            "Minimize"
        }
        Caption::Maximize => {
            painter.rect_stroke(Rect::from_center_size(c, vec2(2.0 * s, 2.0 * s)), 0.0, stroke, egui::StrokeKind::Inside);
            "Maximize"
        }
        Caption::Restore => {
            let front = Rect::from_min_size(c + vec2(-s, -s + 2.0), vec2(2.0 * s - 2.0, 2.0 * s - 2.0));
            painter.rect_stroke(front, 0.0, stroke, egui::StrokeKind::Inside);
            painter.hline(c.x - s + 2.0..=c.x + s, c.y - s, stroke);
            painter.vline(c.x + s, c.y - s..=c.y + s - 2.0, stroke);
            "Restore"
        }
        Caption::Close => {
            painter.line_segment([c + vec2(-s, -s), c + vec2(s, s)], stroke);
            painter.line_segment([c + vec2(-s, s), c + vec2(s, -s)], stroke);
            "Close"
        }
    };
    crate::widgets::row_focus_ring(ui, &response, rect, &tokens);
    let label = crate::i18n::tr(label);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    response.on_hover_text(label)
}

/// A hairline round the window and resizing from its edges and corners. Call last in the frame.
pub fn window_edges(ctx: &egui::Context) {
    use egui::CursorIcon as Cursor;
    use egui::viewport::ResizeDirection as Direction;
    let (maximized, fullscreen) = ctx.input(|input| (input.viewport().maximized.unwrap_or(false), input.viewport().fullscreen.unwrap_or(false)));
    if maximized || fullscreen || !draws_caption_buttons() {
        return;
    }
    let tokens = Tokens::get(ctx);
    let window = ctx.content_rect();
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("window-border"));
    ctx.layer_painter(layer).rect_stroke(window, 0.0, Stroke::new(1.0, tokens.line.border), egui::StrokeKind::Inside);
    let Some(pointer) = ctx.input(|input| input.pointer.hover_pos()).filter(|pointer| window.contains(*pointer)) else {
        return;
    };
    let (near, corner) = (|distance: f32| distance < RESIZE_EDGE, |distance: f32| distance < RESIZE_CORNER);
    let (left, right, top, bottom) = (pointer.x - window.left(), window.right() - pointer.x, pointer.y - window.top(), window.bottom() - pointer.y);
    let hit = if (near(top) && corner(left)) || (near(left) && corner(top)) {
        Some((Direction::NorthWest, Cursor::ResizeNorthWest))
    } else if (near(top) && corner(right)) || (near(right) && corner(top)) {
        Some((Direction::NorthEast, Cursor::ResizeNorthEast))
    } else if (near(bottom) && corner(left)) || (near(left) && corner(bottom)) {
        Some((Direction::SouthWest, Cursor::ResizeSouthWest))
    } else if (near(bottom) && corner(right)) || (near(right) && corner(bottom)) {
        Some((Direction::SouthEast, Cursor::ResizeSouthEast))
    } else if near(top) {
        Some((Direction::North, Cursor::ResizeNorth))
    } else if near(bottom) {
        Some((Direction::South, Cursor::ResizeSouth))
    } else if near(left) {
        Some((Direction::West, Cursor::ResizeWest))
    } else if near(right) {
        Some((Direction::East, Cursor::ResizeEast))
    } else {
        None
    };
    if let Some((direction, cursor)) = hit {
        ctx.set_cursor_icon(cursor);
        if ctx.input(|input| input.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
        }
    }
}
