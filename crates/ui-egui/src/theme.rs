//! Theme tokens: the one place a colour or a size is written down.
//!
//! Screens ask for meaning (`tokens.surface.panel`, `tokens.size.bar_title`), never for a hex
//! value or a pixel count. The values are the resolved "ArtCraft" suite theme at standard
//! contrast (see the skill's `references/design-system.md`); change the accent here to give the
//! app its own colour.

use std::sync::Arc;

use egui::{Color32, CornerRadius, FontFamily, FontId, Stroke, TextStyle, Visuals};
use serde::{Deserialize, Serialize};

const fn hex(rgb: u32) -> Color32 {
    let [_, r, g, b] = rgb.to_be_bytes();
    Color32::from_rgb(r, g, b)
}

const fn hexa(rgb: u32, a: u8) -> Color32 {
    let [_, r, g, b] = rgb.to_be_bytes();
    Color32::from_rgba_unmultiplied_const(r, g, b, a)
}

/// The colours the window is drawn in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    #[default]
    Dark,
    Light,
}

/// The appearance the user chose: like Windows (its app mode, which can change while the app
/// runs), or always light or dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    /// The colours to draw in, given the mode Windows reports (`None`: not known, drawn dark).
    pub fn mode(self, system: Option<egui::Theme>) -> Mode {
        match self {
            Appearance::Light => Mode::Light,
            Appearance::Dark => Mode::Dark,
            Appearance::System if system == Some(egui::Theme::Light) => Mode::Light,
            Appearance::System => Mode::Dark,
        }
    }

    /// The next one in the order the title bar's button steps through.
    pub fn next(self) -> Self {
        match self {
            Appearance::System => Appearance::Light,
            Appearance::Light => Appearance::Dark,
            Appearance::Dark => Appearance::System,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Density {
    #[default]
    Compact,
    Comfortable,
}

pub struct Surface {
    /// Window background behind panels.
    pub background: Color32,
    /// Around the document.
    pub canvas: Color32,
    /// Docked panels.
    pub panel: Color32,
    /// Title bar, bars and rails.
    pub chrome: Color32,
    /// Popups, menus, dialogs, cards.
    pub raised: Color32,
    /// Fields and wells.
    pub sunken: Color32,
    /// Resting fill of secondary controls.
    pub control: Color32,
    /// Slider knobs.
    pub knob: Color32,
    /// The dimmer behind a modal dialog.
    pub scrim: Color32,
    pub shadow: Color32,
}

pub struct TextColors {
    pub normal: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub disabled: Color32,
    pub on_accent: Color32,
    pub on_selected: Color32,
}

pub struct Line {
    pub divider: Color32,
    pub border: Color32,
    pub control_edge: Color32,
    pub focus: Color32,
}

pub struct Accent {
    /// Fills without text: marks, slider fill, selection outlines.
    pub solid: Color32,
    /// Fills that carry text: the primary button, the menu highlight.
    pub strong: Color32,
    pub strong_hover: Color32,
    pub strong_pressed: Color32,
    /// A quiet "on" state: the active tool.
    pub soft: Color32,
    pub text: Color32,
}

pub struct State {
    pub hover: Color32,
    pub pressed: Color32,
    pub selected: Color32,
    pub selected_hover: Color32,
    pub text_selection: Color32,
}

pub struct Tone {
    pub fg: Color32,
    pub bg: Color32,
    pub border: Color32,
    /// For marks without text: status dots.
    pub solid: Color32,
}

pub struct Status {
    pub good: Tone,
    pub warn: Tone,
    pub bad: Tone,
    pub info: Tone,
}

pub struct Sizes {
    pub control_sm: f32,
    pub control_md: f32,
    pub icon_sm: f32,
    pub icon_md: f32,
    pub icon_lg: f32,
    /// A list row with a name over a second, fainter line.
    pub row_tall: f32,
    pub bar_title: f32,
    pub bar_options: f32,
    pub bar_status: f32,
    pub panel_header: f32,
    pub rail_width: f32,
    pub rail_button: f32,
    pub dock_column: f32,
    /// Width of a dialog's content.
    pub dialog_width: f32,
    /// Least width of a dialog's footer button.
    pub dialog_button: f32,
}

pub struct Space {
    pub tight: f32,
    pub inline: f32,
    pub stack: f32,
    pub item: f32,
    pub section: f32,
    pub pad_control: f32,
    pub pad_panel: f32,
    pub pad_dialog: f32,
}

pub struct Radius {
    pub control: u8,
    pub surface: u8,
    pub window: u8,
}

pub struct Type {
    pub caption: f32,
    pub label: f32,
    pub body: f32,
    pub title: f32,
    pub heading: f32,
    pub mono: f32,
}

pub struct Tokens {
    pub mode: Mode,
    pub surface: Surface,
    pub text: TextColors,
    pub line: Line,
    pub accent: Accent,
    pub state: State,
    pub status: Status,
    pub size: Sizes,
    pub space: Space,
    pub radius: Radius,
    pub font: Type,
}

/// The close button's hover fill, the same in every theme.
pub const CAPTION_CLOSE_HOVER: Color32 = hex(0xc42b1c);
/// The close glyph on that fill.
pub const CAPTION_CLOSE_TEXT: Color32 = hex(0xffffff);

impl Tokens {
    pub fn resolve(mode: Mode, density: Density) -> Self {
        let dark = mode == Mode::Dark;
        let pick = |d: u32, l: u32| hex(if dark { d } else { l });
        let compact = density == Density::Compact;
        let size = |c: f32, l: f32| if compact { c } else { l };
        Tokens {
            mode,
            surface: Surface {
                background: pick(0x424242, 0xe2e2e2),
                canvas: pick(0x282828, 0xd6d6d6),
                panel: pick(0x535353, 0xf0f0f0),
                chrome: pick(0x535353, 0xf0f0f0),
                raised: pick(0x5e5e5e, 0xf6f6f6),
                sunken: pick(0x454545, 0xffffff),
                control: pick(0x626262, 0xe2e2e2),
                knob: pick(0xebebeb, 0xfcfcfc),
                scrim: if dark { hexa(0x000000, 0x80) } else { hexa(0x000000, 0x59) },
                shadow: if dark { hexa(0x000000, 0x96) } else { hexa(0x000000, 0x32) },
            },
            text: TextColors {
                normal: pick(0xeeeeee, 0x141414),
                muted: pick(0xdfdfdf, 0x404040),
                faint: pick(0xc8c8c8, 0x585858),
                disabled: hex(0x868686),
                on_accent: hex(0xffffff),
                on_selected: pick(0xffffff, 0x262626),
            },
            line: Line {
                divider: pick(0x3e3e3e, 0xd6d6d6),
                border: pick(0x424242, 0xd6d6d6),
                control_edge: pick(0x686868, 0xbababa),
                focus: pick(0x7db3fc, 0x4f82c8),
            },
            accent: Accent {
                solid: hex(0x378ef0),
                strong: hex(0x1b77d7),
                strong_hover: pick(0x0065c0, 0x00478a),
                strong_pressed: pick(0x005aac, 0x003b75),
                soft: pick(0x6e6e6e, 0xd6d6d6),
                text: pick(0xbfd9ff, 0x1062c4),
            },
            state: State {
                hover: pick(0x626262, 0xe2e2e2),
                pressed: pick(0x707070, 0xcecece),
                selected: pick(0x6b6b6b, 0xcccccc),
                selected_hover: pick(0x767676, 0xc1c1c1),
                text_selection: hexa(0x378ef0, 0x46),
            },
            status: Status {
                good: Tone { fg: pick(0xa0ea8a, 0x297008), bg: pick(0x12250c, 0xdef7d6), border: pick(0x226300, 0x9ade85), solid: hex(0x85dc6a) },
                warn: Tone { fg: pick(0xffd07e, 0x7a5600), bg: pick(0x291d06, 0xfdecd0), border: pick(0x6c4c00, 0xe6b96b), solid: hex(0xe8b046) },
                bad: Tone { fg: pick(0xffcbc8, 0x9a383b), bg: pick(0x321515, 0xffe8e7), border: pick(0x8a2f33, 0xffa5a2), solid: hex(0xff8080) },
                info: Tone { fg: pick(0xbfd9ff, 0x355e96), bg: pick(0x142030, 0xe4f0ff), border: pick(0x2d5387, 0x99c4ff), solid: hex(0x78adf6) },
            },
            size: Sizes {
                control_sm: size(20.0, 24.0),
                control_md: size(24.0, 30.0),
                // Grid sizes of the icon drawings (16 and 24): other sizes blur. See `icons.rs`.
                icon_sm: 16.0,
                icon_md: 16.0,
                icon_lg: 24.0,
                row_tall: size(40.0, 48.0),
                bar_title: size(32.0, 38.0),
                bar_options: size(36.0, 42.0),
                bar_status: size(24.0, 30.0),
                panel_header: size(28.0, 34.0),
                rail_width: size(40.0, 50.0),
                rail_button: size(30.0, 36.0),
                dock_column: 340.0,
                dialog_width: 440.0,
                dialog_button: 84.0,
            },
            space: Space {
                tight: 2.0,
                inline: size(4.0, 6.0),
                stack: size(6.0, 8.0),
                item: 8.0,
                section: size(12.0, 16.0),
                pad_control: size(6.0, 8.0),
                pad_panel: size(8.0, 12.0),
                pad_dialog: size(16.0, 20.0),
            },
            radius: Radius { control: if compact { 3 } else { 6 }, surface: if compact { 4 } else { 8 }, window: if compact { 6 } else { 12 } },
            font: Type {
                caption: size(10.5, 11.5),
                label: size(11.5, 12.5),
                body: size(12.0, 13.0),
                title: size(13.0, 14.0),
                heading: size(15.0, 17.0),
                mono: size(11.5, 12.5),
            },
        }
    }

    /// The tokens installed on `ctx` by [`apply`]. Falls back to dark and compact before that.
    pub fn get(ctx: &egui::Context) -> Arc<Tokens> {
        ctx.data(|data| data.get_temp::<Arc<Tokens>>(egui::Id::NULL)).unwrap_or_else(|| Arc::new(Tokens::resolve(Mode::Dark, Density::Compact)))
    }

    pub fn hairline(&self) -> Stroke {
        Stroke::new(1.0, self.line.divider)
    }
}

/// The emphasised weight (titles, headings). Registered by [`install_fonts`].
pub fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

/// The faces [`install_fonts`] puts in front of egui's own, as font file bytes.
#[derive(Default)]
pub struct Faces {
    pub regular: Option<Vec<u8>>,
    /// Without it the semibold family draws in the regular face.
    pub semibold: Option<Vec<u8>>,
    pub mono: Option<Vec<u8>>,
}

/// Registers the font families. The window passes Windows' own Segoe UI and Consolas (see
/// `goosesplit_winsys::fonts`); a missing face leaves egui's in its place.
pub fn install_fonts(ctx: &egui::Context, faces: Faces) {
    let mut fonts = egui::FontDefinitions::default();
    let fallback = |fonts: &egui::FontDefinitions, family: &FontFamily| fonts.families.get(family).cloned().unwrap_or_default();
    let (proportional, monospace) = (fallback(&fonts, &FontFamily::Proportional), fallback(&fonts, &FontFamily::Monospace));
    let mut family = |name: &str, bytes: Option<Arc<egui::FontData>>, family: FontFamily, rest: &[String]| {
        let mut stack = Vec::new();
        if let Some(bytes) = bytes {
            fonts.font_data.insert(name.to_owned(), bytes);
            stack.push(name.to_owned());
        }
        stack.extend(rest.iter().cloned());
        fonts.families.insert(family, stack);
    };
    let data = |bytes: Option<Vec<u8>>| bytes.map(|bytes| Arc::new(egui::FontData::from_owned(bytes)));
    let regular = data(faces.regular);
    let semibold_face = data(faces.semibold).or_else(|| regular.clone());
    family("ui-regular", regular, FontFamily::Proportional, &proportional);
    family("ui-semibold", semibold_face, semibold(), &proportional);
    family("ui-mono", data(faces.mono), FontFamily::Monospace, &monospace);
    ctx.set_fonts(fonts);
}

/// Resolves the tokens for an appearance, stores them on `ctx` and styles egui's own widgets from
/// them. Call when the mode or density changes, not every frame.
pub fn apply(ctx: &egui::Context, mode: Mode, density: Density) {
    let t = Tokens::resolve(mode, density);
    let mut v = if mode == Mode::Dark { Visuals::dark() } else { Visuals::light() };
    let radius = CornerRadius::same(t.radius.control);
    v.panel_fill = t.surface.panel;
    v.window_fill = t.surface.raised;
    v.extreme_bg_color = t.surface.sunken;
    v.text_edit_bg_color = Some(t.surface.sunken);
    v.faint_bg_color = t.surface.control;
    v.code.bg_color = t.surface.sunken;
    v.window_stroke = Stroke::new(1.0, t.line.border);
    v.window_corner_radius = CornerRadius::same(t.radius.window);
    v.menu_corner_radius = CornerRadius::same(t.radius.surface);
    v.window_shadow = egui::epaint::Shadow { offset: [0, 10], blur: 32, spread: 0, color: t.surface.shadow };
    v.popup_shadow = egui::epaint::Shadow { offset: [0, 6], blur: 20, spread: 0, color: t.surface.shadow };
    v.override_text_color = Some(t.text.normal);
    v.hyperlink_color = t.accent.text;
    v.selection.bg_fill = t.state.text_selection;
    v.selection.stroke = Stroke::new(1.0, t.text.normal);
    v.warn_fg_color = t.status.warn.fg;
    v.error_fg_color = t.status.bad.fg;
    v.grid.striped = false;
    // Every glyph on a whole pixel: sharper stems on standard displays than egui's quarter-pixel
    // positions, which blur them across two pixels. The hinted Segoe UI keeps the spacing even.
    v.text_options.subpixel_binning = false;
    let states = [
        (&mut v.widgets.noninteractive, t.surface.panel, t.line.divider, t.text.muted),
        (&mut v.widgets.inactive, t.surface.control, t.line.control_edge, t.text.normal),
        (&mut v.widgets.hovered, t.state.hover, t.line.control_edge, t.text.normal),
        (&mut v.widgets.active, t.state.pressed, t.line.control_edge, t.text.normal),
        (&mut v.widgets.open, t.state.pressed, t.line.control_edge, t.text.normal),
    ];
    for (widget, fill, edge, ink) in states {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, edge);
        widget.fg_stroke = Stroke::new(1.0, ink);
        widget.corner_radius = radius;
        widget.expansion = 0.0;
    }
    let theme = if mode == Mode::Dark { egui::Theme::Dark } else { egui::Theme::Light };
    ctx.set_visuals_of(theme, v);
    ctx.set_theme(if mode == Mode::Dark { egui::ThemePreference::Dark } else { egui::ThemePreference::Light });
    let (space, size, font) = (&t.space, &t.size, &t.font);
    let text_styles = [
        (TextStyle::Small, FontId::new(font.caption, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(font.body, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(font.label, FontFamily::Proportional)),
        (TextStyle::Heading, FontId::new(font.heading, semibold())),
        (TextStyle::Monospace, FontId::new(font.mono, FontFamily::Monospace)),
    ];
    let (item_spacing, button_padding, control, pad_dialog) =
        (egui::vec2(space.item, space.stack), egui::vec2(space.item, space.tight), size.control_md, space.pad_dialog as i8);
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = item_spacing;
        style.spacing.button_padding = button_padding;
        style.spacing.interact_size.y = control;
        style.spacing.menu_margin = egui::Margin::same(4);
        style.spacing.window_margin = egui::Margin::same(pad_dialog);
        style.text_styles = text_styles.clone().into();
    });
    ctx.data_mut(|data| data.insert_temp(egui::Id::NULL, Arc::new(t)));
}
