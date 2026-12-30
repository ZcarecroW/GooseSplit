//! The app's window: a title bar with the menu, a toolbar, the list of rules, a dock with
//! details and diagnostics, and a status bar.
//!
//! The window owns nothing but its own interface state. The configuration, the driver and
//! everything else live in the [`Controller`]; panels read it and change it only through
//! [`Controller::run`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use egui::{Align, Align2, Frame, Layout, Margin, RichText, Sense, Stroke, Ui, vec2};
use goosesplit_engine::commands;
use goosesplit_splitdrv::DriverState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::{Loadable, UpdateState};
use crate::controller::Controller;
use crate::dialogs::Dialog;
use crate::i18n::{tr, trf, trn};
use crate::icons::{self, Icon};
use crate::theme::{self, Appearance, Density, Mode, Tokens};
use crate::widgets::{self, Tone, Variant};
use crate::{APP_NAME, dialogs, dock, menus, rules, window};

const STORAGE_KEY: &str = "ui";
/// Seconds a toast stays.
const TOAST_SECONDS: f64 = 5.0;
/// Distance of the toasts from the window's bottom edge.
const TOAST_OFFSET: f32 = 48.0;
/// The frame at which a window that starts hidden is hidden: the first one after it appeared.
const FRAMES_BEFORE_HIDING: u8 = 2;
/// A window that should start hidden but could not be hidden yet (no notification-area icon while
/// Explorer is still starting) tries again at least this often, for as long as [`HIDE_FOR`].
const HIDE_RETRY: Duration = Duration::from_secs(1);
const HIDE_FOR: Duration = Duration::from_secs(120);
/// The window redraws at least this often while it is shown.
const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(2);
/// Below this window width the toolbar's add buttons show icons only.
const TOOLBAR_COMPACT_BELOW: f32 = 1080.0;
/// Longest profile name on the toolbar's button, in points; a longer one is cut with an ellipsis.
const PROFILE_NAME_WIDTH: f32 = 150.0;
/// Below this window width the dock is hidden to leave room for the rules.
const DOCK_HIDDEN_BELOW: f32 = 760.0;
/// The shortest time between two frame starts, about 120 a second. egui's animations (hover
/// fades, scrolling) ask for the next frame at once and rely on vsync to wait. Where vsync does
/// not hold on Windows (a covered window, some drivers) an egui app was measured at ~1000 frames
/// a second, a whole core busy while the pointer rested on a button.
const MIN_FRAME: Duration = Duration::from_micros(8_333);
/// Set to log frame statistics every few seconds (frames, work per frame, the slowest).
const FRAME_STATS_VARIABLE: &str = "GOOSESPLIT_FRAME_STATS";
/// How often the frame statistics are logged.
const FRAME_STATS_EVERY: Duration = Duration::from_secs(5);
/// With frame statistics on, a frame whose work took longer than this is logged on its own.
const SLOW_FRAME: Duration = Duration::from_millis(50);

/// Frame pacing, and frame statistics when asked for.
#[derive(Default)]
struct Frames {
    last_start: Option<Instant>,
    /// How long [`Frames::pace`] waited last: counted in eframe's frame time, but not work.
    waited: Duration,
    stats: Option<FrameStats>,
}

struct FrameStats {
    since: Instant,
    count: u32,
    work: Duration,
    slowest: Duration,
}

impl Frames {
    fn new() -> Self {
        let stats = std::env::var_os(FRAME_STATS_VARIABLE).map(|_| FrameStats {
            since: Instant::now(),
            count: 0,
            work: Duration::ZERO,
            slowest: Duration::ZERO,
        });
        Self { stats, ..Self::default() }
    }

    /// Notes the previous frame's work (`cpu_usage` from eframe, in seconds).
    fn record(&mut self, cpu_usage: Option<f32>) {
        let Some(stats) = &mut self.stats else { return };
        let work = Duration::from_secs_f32(cpu_usage.unwrap_or(0.0).max(0.0)).saturating_sub(self.waited);
        stats.count += 1;
        stats.work += work;
        stats.slowest = stats.slowest.max(work);
        if work > SLOW_FRAME {
            log::info!("goosesplit: a slow frame: {} ms of work", work.as_millis());
        }
        if stats.since.elapsed() >= FRAME_STATS_EVERY {
            let seconds = stats.since.elapsed().as_secs_f32();
            let average = stats.work.as_secs_f32() * 1000.0 / stats.count.max(1) as f32;
            log::info!(
                "goosesplit: {} frames in {seconds:.1} s ({:.0} a second), work {average:.2} ms on average, slowest {:.2} ms",
                stats.count,
                stats.count as f32 / seconds,
                stats.slowest.as_secs_f32() * 1000.0
            );
            *stats = FrameStats { since: Instant::now(), count: 0, work: Duration::ZERO, slowest: Duration::ZERO };
        }
    }

    /// Waits so that frames start at most every [`MIN_FRAME`].
    fn pace(&mut self) {
        self.waited = match self.last_start.map(|last| last.elapsed()) {
            Some(elapsed) if elapsed < MIN_FRAME => MIN_FRAME - elapsed,
            _ => Duration::ZERO,
        };
        if !self.waited.is_zero() {
            std::thread::sleep(self.waited);
        }
        self.last_start = Some(Instant::now());
    }
}

/// The dock's tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DockTab {
    #[default]
    Details,
    Connections,
    Firewall,
    Log,
}

/// Interface state that survives restarts. Everything here is a preference, never configuration.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UiState {
    /// Replaces the `mode` (dark or light) of 0.1.2 and before, which is no longer read.
    pub appearance: Appearance,
    pub density: Density,
    pub show_dock: bool,
    pub dock_tab: DockTab,
}

impl Default for UiState {
    fn default() -> Self {
        Self { appearance: Appearance::System, density: Density::Compact, show_dock: true, dock_tab: DockTab::Details }
    }
}

pub type Pick = Box<dyn Fn() -> Option<PathBuf>>;
pub type PickSave = Box<dyn Fn(&str) -> Option<PathBuf>>;
pub type OpenUrl = Box<dyn Fn(&str)>;

/// What the platform provides. The desktop binary fills these in; tests leave them empty.
#[derive(Default)]
pub struct Services {
    /// Asks for a program (`.exe`) to exclude.
    pub pick_program: Option<Pick>,
    /// Asks for a folder to exclude.
    pub pick_folder: Option<Pick>,
    /// Asks for a configuration file to import.
    pub pick_import: Option<Pick>,
    /// Asks where to export the configuration; the argument is the suggested file name.
    pub pick_export: Option<PickSave>,
    /// Opens a web page in the user's browser.
    pub open_url: Option<OpenUrl>,
    /// Hides the window to the notification area and says whether that worked: while there is no
    /// icon there, the window is minimized instead. Without it, closing the window quits.
    pub hide: Option<Box<dyn Fn() -> bool>>,
    /// Set from outside the window (the notification-area menu) to ask the app to quit.
    pub quit_requested: Option<Arc<AtomicBool>>,
    /// Told in every frame whether the main switch is on, to keep the notification-area menu's
    /// check mark right (a click flips that mark on its own, whatever comes of it).
    pub show_enabled: Option<Box<dyn Fn(bool)>>,
    /// Whether the window is on screen or minimized, not hidden in the notification area. A
    /// hidden window may still run frames.
    pub window_shown: Option<Box<dyn Fn() -> bool>>,
    /// Whether the window is minimized right now; egui's own answer is as old as the last input.
    pub window_minimized: Option<Box<dyn Fn() -> bool>>,
}

struct Toast {
    message: String,
    error: bool,
    expires_at: f64,
}

pub struct App {
    pub controller: Arc<Mutex<Controller>>,
    pub ui: UiState,
    pub services: Services,
    /// The open dialog, if any.
    pub dialog: Option<Dialog>,
    toasts: Vec<Toast>,
    /// The appearance last given to egui, to restyle only on change.
    applied: Option<(Mode, Density)>,
    /// Hide the window to the notification area as soon as it has appeared (`--minimized`).
    pub start_hidden: bool,
    /// Since when a start in the notification area has been trying to hide the window.
    hiding_since: Option<Instant>,
    /// Frames drawn so far, up to the few that matter at the start.
    frames: u8,
    /// The window is really closing, not hiding.
    quitting: bool,
    /// When the connections tab last asked for fresh data (egui time).
    pub(crate) connections_asked: f64,
    /// When the process started: the first frame logs how long the window took.
    pub started: Option<Instant>,
    frame_pacing: Frames,
    /// The [`Live::resolved_revision`](crate::backend::Live) that missing program icons were last
    /// asked for at.
    icons_revision: u64,
    pub(crate) name_draft: Option<NameDraft>,
}

/// The rule name field's text while it has focus (see `dock::rule_details`).
pub(crate) struct NameDraft {
    pub(crate) text: String,
    /// The rule's name when the text was last in step with it. Another name now means that it
    /// was changed elsewhere (undo, the CLI), and the text gives way to it.
    pub(crate) saved: String,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, controller: Arc<Mutex<Controller>>, services: Services) -> Self {
        let ui = cc.storage.and_then(|storage| eframe::get_value(storage, STORAGE_KEY)).unwrap_or_default();
        let mut app = Self::with(controller, ui);
        app.services = services;
        app
    }

    /// The app without a window's services and without a driver: tests and offscreen rendering.
    pub fn headless(ui: UiState) -> Self {
        Self::with(Arc::new(Mutex::new(Controller::headless())), ui)
    }

    fn with(controller: Arc<Mutex<Controller>>, ui: UiState) -> Self {
        Self {
            controller,
            ui,
            services: Services::default(),
            dialog: None,
            toasts: Vec::new(),
            applied: None,
            start_hidden: false,
            hiding_since: None,
            frames: 0,
            quitting: false,
            connections_asked: f64::NEG_INFINITY,
            started: None,
            frame_pacing: Frames::new(),
            icons_revision: 0,
            name_draft: None,
        }
    }

    /// The controller, for this frame. A panic elsewhere while it was locked leaves plain data.
    pub fn lock(controller: &Arc<Mutex<Controller>>) -> MutexGuard<'_, Controller> {
        controller.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Runs an engine command from outside a frame (tests, scripts).
    pub fn run(&mut self, id: &str, params: Value) -> Option<Value> {
        Self::lock(&self.controller).run(id, params)
    }

    /// Really quits (the close button only hides the window when there is a notification-area icon).
    pub fn quit(&mut self, ctx: &egui::Context) {
        log::info!("goosesplit: quitting, closing the window");
        self.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    // --- Frame -------------------------------------------------------------------------------

    /// The part of a frame that is not drawing: appearance, incoming data, shortcuts, closing.
    pub fn step(&mut self, ctx: &egui::Context) {
        // Windows tells the window when its app mode changes; "like Windows" follows on that frame.
        let mode = self.ui.appearance.mode(ctx.system_theme());
        if self.applied != Some((mode, self.ui.density)) {
            theme::apply(ctx, mode, self.ui.density);
            self.applied = Some((mode, self.ui.density));
        }
        // The windowing layer shows the window after its first frame whatever it was asked, so a
        // start in the notification area hides it right after that.
        self.frames = self.frames.saturating_add(1);
        if self.frames == 1
            && let Some(started) = self.started
        {
            log::info!("goosesplit: first frame {} ms after the start", started.elapsed().as_millis());
        }
        if self.start_hidden && self.frames < FRAMES_BEFORE_HIDING {
            ctx.request_repaint();
        } else if self.start_hidden {
            // Minimized for want of an icon, and since then opened by the user: it stays open.
            let opened = self.hiding_since.is_some() && !self.is_minimized(ctx);
            let late = self.hiding_since.is_some_and(|since| since.elapsed() >= HIDE_FOR);
            let done = opened || late || self.services.hide.as_ref().is_none_or(|hide| hide());
            self.hiding_since.get_or_insert_with(Instant::now);
            self.start_hidden = !done;
            if !done {
                ctx.request_repaint_after(HIDE_RETRY);
            }
        }
        let controller = self.controller.clone();
        let mut c = Self::lock(&controller);
        c.window_visible = self.services.window_shown.as_ref().is_none_or(|shown| shown());
        // A slow heartbeat while the window is shown: a configuration changed by the CLI is
        // picked up without waiting for the next mouse move. eframe draws a hidden window like any
        // other when a frame is asked for, so nothing asks for one then. In the first frame the
        // window is not on screen yet.
        if c.window_visible || self.frames < FRAMES_BEFORE_HIDING {
            ctx.request_repaint_after(HEARTBEAT);
        }
        c.tick();
        // The rules stand for something else now: a drive or a program may have come back.
        if self.icons_revision != c.live.resolved_revision {
            self.icons_revision = c.live.resolved_revision;
            icons::forget_absent(ctx);
        }
        for (exe, pixels, icon) in c.live.icons.drain(..) {
            icons::store_app_icon(ctx, &exe, pixels, icon.as_ref());
        }
        // Messages wait in the controller until somebody can see them: a toast lasts seconds, and
        // the window may be hidden for days.
        let now = ctx.input(|input| input.time);
        if c.window_visible && !self.start_hidden && !self.is_minimized(ctx) {
            for (message, error) in c.live.notices.drain(..) {
                // The same message twice in a row shows once, with a fresh timer.
                self.toasts.retain(|toast| toast.message != message);
                self.toasts.push(Toast { message, error, expires_at: now + TOAST_SECONDS });
            }
        }
        if let Some(show) = &self.services.show_enabled {
            show(c.enabled());
        }
        // A typing run ends when its field loses focus, however that happened (a click elsewhere,
        // a tab switch that stops drawing it); Escape takes the whole run back.
        if let Some(id) = c.typing {
            if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
                c.end_typing(false);
            } else if !ctx.memory(|memory| memory.has_focus(id)) {
                c.end_typing(true);
            }
        }
        if self.dialog.is_none() {
            menus::shortcuts(self, &mut c, ctx);
        }
        let quit_asked = self.services.quit_requested.as_ref().is_some_and(|flag| flag.swap(false, Ordering::Relaxed));
        // The update helper waits for this app to close before it installs the new version.
        if quit_asked || (c.restart_requested() && !self.quitting) {
            self.quit(ctx);
        } else if self.quitting {
            // A close command sent in a pass without a shown window can be lost: ask until it takes.
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if ctx.input(|input| input.viewport().close_requested()) && !self.quitting {
            match &self.services.hide {
                // The close button hides: the rules keep working from the notification area.
                Some(hide) => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    hide();
                }
                None => self.quitting = true,
            }
        }
    }

    fn is_minimized(&self, ctx: &egui::Context) -> bool {
        match &self.services.window_minimized {
            Some(minimized) => minimized(),
            None => ctx.input(|input| input.viewport().minimized == Some(true)),
        }
    }

    pub fn draw(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let t = Tokens::get(&ctx);
        let controller = self.controller.clone();
        let mut c = Self::lock(&controller);
        let c = &mut *c;
        let chrome = Frame::NONE.fill(t.surface.chrome);
        let bar = |id: &'static str, height: f32| egui::Panel::top(id).exact_size(height).resizable(false).frame(chrome);
        bar("title-bar", t.size.bar_title).show(ui, |ui| self.title_bar(c, ui, &t));
        bar("toolbar", t.size.bar_options).show(ui, |ui| self.toolbar(c, ui, &t));
        if let Some((tone, text, actions)) = attention(c) {
            egui::Panel::top("banner").resizable(false).frame(Frame::NONE).show(ui, |ui| {
                let labels: Vec<&str> = actions.iter().map(|(label, _)| tr(label)).collect();
                match widgets::banner(ui, tone, &text, &labels).and_then(|index| actions.get(index)).map(|(_, action)| *action) {
                    Some(Attention::InstallDriver) => c.backend.install_driver(),
                    Some(Attention::Retry) => c.backend.refresh(),
                    Some(Attention::ShowFirewall) => {
                        self.ui.show_dock = true;
                        self.ui.dock_tab = DockTab::Firewall;
                    }
                    Some(Attention::InstallUpdate) => c.install_update(),
                    Some(Attention::ReleasePage) => {
                        if let (Some(open), Some(release)) = (&self.services.open_url, c.live.update.release()) {
                            open(&release.page);
                        }
                    }
                    Some(Attention::DismissUpdate) => c.dismissed_update = c.live.update.release().map(|release| release.version),
                    None => {}
                }
            });
        }
        egui::Panel::bottom("status-bar").exact_size(t.size.bar_status).resizable(false).frame(chrome).show(ui, |ui| status_bar(c, ui, &t));
        if self.ui.show_dock && ctx.content_rect().width() >= DOCK_HIDDEN_BELOW {
            let panel = Frame::NONE.fill(t.surface.panel);
            egui::Panel::right("dock").exact_size(t.size.dock_column).resizable(false).frame(panel).show(ui, |ui| dock::show(self, c, ui, &t));
        }
        egui::CentralPanel::default().frame(Frame::NONE.fill(t.surface.canvas)).show(ui, |ui| rules::show(self, c, ui, &t));
        dialogs::show(self, c, &ctx, &t);
        self.show_toasts(&ctx, &t);
        window::window_edges(&ctx);
    }

    fn title_bar(&mut self, c: &mut Controller, ui: &mut Ui, t: &Tokens) {
        window::title_bar_drag(ui);
        let rect = ui.max_rect();
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, t.hairline());
        ui.horizontal_centered(|ui| {
            ui.add_space(window::leading_inset() + t.space.pad_panel);
            let (mark, _) = ui.allocate_exact_size(vec2(t.size.icon_md, t.size.icon_md), Sense::hover());
            icons::paint(ui, Icon::Split, mark.center(), t.size.icon_md, t.accent.text);
            ui.label(RichText::new(APP_NAME).family(theme::semibold()).size(t.font.title));
            menus::menu_bar(self, c, ui);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if window::draws_caption_buttons() {
                    window::caption_buttons(ui, t.size.bar_title);
                }
                ui.add_space(t.space.inline);
                let ctx = ui.ctx().clone();
                if widgets::icon_button(ui, Icon::Gear, tr("Settings"), t.size.control_md, false).clicked() {
                    menus::invoke(self, c, &ctx, menus::APP_SETTINGS);
                }
                // The icon shows the appearance chosen now; a click moves to the next one.
                let (icon, label) = match self.ui.appearance {
                    Appearance::System => (Icon::Contrast, "Appearance: like Windows. Click for light"),
                    Appearance::Light => (Icon::Sun, "Appearance: light. Click for dark"),
                    Appearance::Dark => (Icon::Moon, "Appearance: dark. Click to follow Windows"),
                };
                if widgets::icon_button(ui, icon, tr(label), t.size.control_md, false).clicked() {
                    menus::invoke(self, c, &ctx, menus::VIEW_TOGGLE_MODE);
                }
            });
        });
    }

    fn toolbar(&mut self, c: &mut Controller, ui: &mut Ui, t: &Tokens) {
        let rect = ui.max_rect();
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, t.hairline());
        let compact = rect.width() < TOOLBAR_COMPACT_BELOW;
        let ctx = ui.ctx().clone();
        ui.horizontal_centered(|ui| {
            ui.add_space(t.space.pad_panel);
            let on = c.enabled();
            if widgets::switch(ui, on, tr("Split tunneling")).clicked() {
                c.toggle_enabled();
            }
            let ink = if on { t.text.normal } else { t.text.faint };
            ui.label(RichText::new(tr("Split tunneling")).family(theme::semibold()).color(ink));
            separator(ui, t);
            self.profile_menu(c, ui, t);
            separator(ui, t);
            let adds = [
                (Icon::WindowPlus, "Running app", "Add a running app…", menus::RULE_ADD_RUNNING),
                (Icon::File, "Program", "Add a program…", menus::RULE_ADD_PROGRAM),
                (Icon::Folder, "Folder", "Add a folder…", menus::RULE_ADD_FOLDER),
                (Icon::Shop, "Store app", "Add a Store app…", menus::RULE_ADD_STORE),
            ];
            for (icon, short, long, id) in adds {
                let clicked = if compact {
                    widgets::icon_button(ui, icon, tr(long), t.size.control_md, false).clicked()
                } else {
                    widgets::button_with_icon(ui, icon, tr(short), Variant::Secondary).on_hover_text(tr(long)).clicked()
                };
                if clicked {
                    menus::invoke(self, c, &ctx, id);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(t.space.pad_panel);
                if widgets::button_with_icon(ui, Icon::Gauge, tr("Test connection"), Variant::Secondary).clicked() {
                    menus::invoke(self, c, &ctx, menus::TEST_RUN);
                }
            });
        });
    }

    /// The active profile as a button that opens the list of profiles.
    fn profile_menu(&mut self, c: &mut Controller, ui: &mut Ui, t: &Tokens) {
        ui.label(RichText::new(tr("Profile")).size(t.font.label).color(t.text.muted));
        let active = c.session.document().active;
        let name = c.session.document().active_profile().name.clone();
        let response = widgets::button_with_icon_at_most(ui, Icon::Layers, &name, Variant::Secondary, PROFILE_NAME_WIDTH)
            .on_hover_text(format!("{name}\n{}", tr("Switch profile")));
        let profiles: Vec<(u64, String, usize)> =
            c.session.document().profiles.iter().map(|profile| (profile.id.0, profile.name.clone(), profile.rules.len())).collect();
        let ctx = ui.ctx().clone();
        let mut chosen = None;
        egui::Popup::menu(&response).show(|ui| {
            for (id, name, rules) in &profiles {
                let label = trf("{name}  ({n})", &[("name", name), ("n", rules)]);
                if ui.add(egui::Button::new(label).selected(*id == active.0)).clicked() {
                    chosen = Some(Ok(*id));
                }
            }
            ui.separator();
            for id in [commands::PROFILE_ADD, commands::PROFILE_DUPLICATE, menus::PROFILE_RENAME, commands::PROFILE_REMOVE] {
                if ui.add_enabled(menus::enabled(self, c, id), egui::Button::new(tr(menus::label(id)))).clicked() {
                    chosen = Some(Err(id));
                }
            }
        });
        match chosen {
            Some(Ok(id)) => {
                c.run(commands::PROFILE_ACTIVATE, json!({ "id": id }));
            }
            Some(Err(id)) => menus::invoke(self, c, &ctx, id),
            None => {}
        }
    }

    pub fn toast(&mut self, ctx: &egui::Context, message: impl Into<String>, error: bool) {
        let now = ctx.input(|input| input.time);
        let message = message.into();
        self.toasts.retain(|toast| toast.message != message);
        self.toasts.push(Toast { message, error, expires_at: now + TOAST_SECONDS });
    }

    fn show_toasts(&mut self, ctx: &egui::Context, t: &Tokens) {
        let now = ctx.input(|input| input.time);
        self.toasts.retain(|toast| toast.expires_at > now);
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        egui::Area::new(egui::Id::unique("toasts")).order(egui::Order::Foreground).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -TOAST_OFFSET)).show(
            ctx,
            |ui| {
                for toast in &self.toasts {
                    let tone = if toast.error { &t.status.bad } else { &t.status.good };
                    let frame = Frame::new()
                        .fill(tone.bg)
                        .stroke(Stroke::new(1.0, tone.border))
                        .corner_radius(egui::CornerRadius::same(t.radius.surface))
                        .inner_margin(Margin::symmetric(t.space.section as i8, t.space.item as i8));
                    frame.show(ui, |ui| {
                        ui.set_max_width(t.size.dialog_width);
                        ui.label(RichText::new(&toast.message).color(tone.fg));
                    });
                }
            },
        );
    }
}

/// A thin vertical rule between groups of a bar.
fn separator(ui: &mut Ui, t: &Tokens) {
    let (rect, _) = ui.allocate_exact_size(vec2(t.space.item, t.size.control_sm), Sense::hover());
    ui.painter().vline(rect.center().x, rect.y_range(), t.hairline());
}

/// What the banner offers to do.
#[derive(Clone, Copy)]
enum Attention {
    InstallDriver,
    Retry,
    ShowFirewall,
    InstallUpdate,
    ReleasePage,
    DismissUpdate,
}

/// A banner: how it is coloured, what it says, and the buttons it offers (label, action), the
/// main one first.
type Notice = (Tone, String, Vec<(&'static str, Attention)>);

/// The one thing the user most needs to know right now, if anything.
fn attention(c: &Controller) -> Option<Notice> {
    let status = &c.live.status;
    match &status.driver {
        DriverState::NeedsElevation => {
            return Some((
                Tone::Warn,
                tr("GooseSplit is not running as administrator, so it cannot control the driver. Restart it as administrator.").to_owned(),
                Vec::new(),
            ));
        }
        DriverState::NotInstalled => {
            let text = tr("The split tunnel driver is not installed yet. Without it no app can go around the VPN.");
            return Some((Tone::Info, text.to_owned(), vec![("Install driver", Attention::InstallDriver)]));
        }
        DriverState::Conflict(owner) => {
            let text = trf("{owner} has the split tunnel driver loaded. Close or uninstall it to use GooseSplit.", &[("owner", owner)]);
            return Some((Tone::Bad, text, vec![("Try again", Attention::Retry)]));
        }
        DriverState::Failed(why) => return Some((Tone::Bad, why.clone(), vec![("Try again", Attention::Retry)])),
        DriverState::Unknown | DriverState::Ready | DriverState::Engaged => {}
    }
    if let Some(notice) = update_notice(c) {
        return Some(notice);
    }
    if status.driver == DriverState::Unknown {
        return None;
    }
    if status.tunnel.is_none() {
        return Some((Tone::Info, tr("No VPN connection found. The rules take effect as soon as the VPN connects.").to_owned(), Vec::new()));
    }
    if status.internet.is_none() {
        return Some((
            Tone::Warn,
            tr("No direct connection found beside the VPN, so there is nowhere to send excluded apps.").to_owned(),
            Vec::new(),
        ));
    }
    if let Loadable::Ready(firewall) = &c.live.firewall {
        let blocked = firewall.blocked_by_rules();
        if blocked > 0 && c.enabled() {
            let text = trn(
                "Windows Firewall blocks {n} excluded program on the direct connection.",
                "Windows Firewall blocks {n} excluded programs on the direct connection.",
                blocked,
            );
            return Some((Tone::Warn, text, vec![("Show", Attention::ShowFirewall)]));
        }
    }
    None
}

/// The banner for a new version, unless the user put it away for this version.
fn update_notice(c: &Controller) -> Option<Notice> {
    let release = c.live.update.release()?;
    let version = release.version.to_string();
    let put_away = c.dismissed_update == Some(release.version);
    let notice = match &c.live.update {
        UpdateState::Available(_) if put_away => return None,
        UpdateState::Available(_) if c.updates_itself() => (
            Tone::Info,
            trf("GooseSplit {version} is available.", &[("version", &version)]),
            vec![("Install", Attention::InstallUpdate), ("What's new", Attention::ReleasePage), ("Not now", Attention::DismissUpdate)],
        ),
        UpdateState::Available(_) => (
            Tone::Info,
            trf("GooseSplit {version} is available. This portable copy cannot update itself.", &[("version", &version)]),
            vec![("Download", Attention::ReleasePage), ("Not now", Attention::DismissUpdate)],
        ),
        UpdateState::Downloading { done, total, .. } => {
            let percent = (done.saturating_mul(100) / (*total).max(1)).min(100);
            (Tone::Info, trf("Downloading GooseSplit {version}… {percent}%", &[("version", &version), ("percent", &percent)]), Vec::new())
        }
        UpdateState::Ready { .. } => (
            Tone::Info,
            if c.installs_by_itself() {
                trf("GooseSplit {version} is ready. It installs when you close the window.", &[("version", &version)])
            } else {
                trf("GooseSplit {version} is ready to install.", &[("version", &version)])
            },
            vec![("Install now", Attention::InstallUpdate)],
        ),
        UpdateState::Installing(_) => {
            (Tone::Info, trf("Installing GooseSplit {version}. The app starts again in a moment.", &[("version", &version)]), Vec::new())
        }
        UpdateState::Failed { .. } if put_away => return None,
        UpdateState::Failed { error, .. } => (
            Tone::Warn,
            trf("The update to GooseSplit {version} failed: {error}", &[("version", &version), ("error", error)]),
            vec![("Try again", Attention::InstallUpdate), ("Not now", Attention::DismissUpdate)],
        ),
        UpdateState::Unknown | UpdateState::Checking | UpdateState::UpToDate(_) => return None,
    };
    Some(notice)
}

fn status_bar(c: &Controller, ui: &mut Ui, t: &Tokens) {
    let rect = ui.max_rect();
    ui.painter().hline(rect.x_range(), rect.top() + 0.5, t.hairline());
    let status = &c.live.status;
    let adapter = |adapter: &Option<goosesplit_splitdrv::Adapter>| match adapter {
        Some(adapter) => match adapter.ipv4 {
            Some(ip) => format!("{}  {ip}", adapter.name),
            None => adapter.name.clone(),
        },
        None => tr("none").to_owned(),
    };
    ui.horizontal_centered(|ui| {
        ui.add_space(t.space.pad_panel);
        let caption = |text: String| RichText::new(text).size(t.font.caption).color(t.text.faint);
        ui.label(caption(trf("VPN: {adapter}", &[("adapter", &adapter(&status.tunnel))])));
        separator(ui, t);
        ui.label(caption(trf("Direct: {adapter}", &[("adapter", &adapter(&status.internet))])));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(t.space.pad_panel);
            let (tone, text) = driver_summary(c);
            widgets::status_dot(ui, tone, &text);
        });
    });
}

/// The driver's state in a few words, for the status bar and the settings.
pub fn driver_summary(c: &Controller) -> (Option<Tone>, String) {
    let status = &c.live.status;
    match &status.driver {
        DriverState::Unknown => (None, tr("Checking the driver…").to_owned()),
        DriverState::NeedsElevation => (Some(Tone::Warn), tr("Needs administrator rights").to_owned()),
        DriverState::NotInstalled => (Some(Tone::Warn), tr("Driver not installed").to_owned()),
        DriverState::Conflict(_) => (Some(Tone::Bad), tr("Driver in use by another program").to_owned()),
        DriverState::Failed(_) => (Some(Tone::Bad), tr("Driver error").to_owned()),
        DriverState::Ready | DriverState::Engaged if !c.enabled() => (None, tr("Split tunneling is off").to_owned()),
        // The driver may be engaged for the connection test's helper alone.
        DriverState::Engaged if c.session.document().effective_rules().is_empty() => (None, tr("Ready, no rules to apply").to_owned()),
        DriverState::Ready => (None, tr("Ready, nothing to exclude").to_owned()),
        DriverState::Engaged => {
            (Some(Tone::Good), trn("Active: {n} process goes around the VPN", "Active: {n} processes go around the VPN", status.excluded.len()))
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.frame_pacing.record(frame.info().cpu_usage);
        self.frame_pacing.pace();
        self.step(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, STORAGE_KEY, &self.ui);
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }
}
