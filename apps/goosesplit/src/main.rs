#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![forbid(unsafe_code)]

//! GooseSplit's desktop binary: arguments, logging, the window, the notification-area icon and
//! the platform services. Everything else lives in the crates so the CLI and the tests share it.

use std::cell::RefCell;
use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use goosesplit_splitdrv::Agent;
use goosesplit_ui_egui::{APP_ID, APP_NAME, App, Backend, Controller, FILE_EXTENSION, Services, icons, window};
use goosesplit_winsys::update;
use goosesplit_winsys::window::{SingleInstance, Window, error_box};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

const DEFAULT_SIZE: [f32; 2] = [1180.0, 720.0];
const MIN_SIZE: [f32; 2] = [720.0, 480.0];
const USAGE: &str = "Usage: goosesplit [--minimized] [--quit] [--version]";
/// The name of the signal that asks the running app to quit.
const QUIT_SIGNAL: &str = r"Global\dev.zcarecrow.goosesplit.quit";
/// The name that marks the one running instance. Like the quit signal it is machine-wide: the
/// driver takes orders from one program on the whole machine, and an installer running as the
/// system account must be able to reach the app in the user's session.
const INSTANCE: &str = r"Global\dev.zcarecrow.goosesplit";
/// How long `--quit` waits for the running app to be gone.
const QUIT_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
/// How long a second start looks for the first one's window. The first may still be opening it, or
/// be about to end.
const CLAIM_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
/// How often a condition in another process is looked at while waiting for it.
const POLL: std::time::Duration = std::time::Duration::from_millis(200);
/// How long a request from outside a frame waits for the controller.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// The same when the app has to end: Windows allows about five seconds at sign-out, and resetting
/// the driver needs its share of them.
const END_LOCK_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
/// The log file is put aside (as `goosesplit.old.log`) and a new one begun when it has grown past this.
const MAX_LOG_BYTES: u64 = 1024 * 1024;
/// How often the controller is looked after while the window is hidden and draws no frames.
const HIDDEN_TICK: std::time::Duration = std::time::Duration::from_secs(3);
/// How long a notification-area icon that is missing gets to appear by itself before it is made again.
const REMAKE_ICON: std::time::Duration = std::time::Duration::from_secs(30);
/// Side of the window and notification-area icon images, in pixels.
const ICON_PIXELS: u32 = 64;
const MENU_OPEN: &str = "open";
const MENU_TOGGLE: &str = "toggle";
const MENU_QUIT: &str = "quit";

fn main() -> ExitCode {
    let started = std::time::Instant::now();
    let mut minimized = false;
    let mut apply: Option<PathBuf> = None;
    let mut after_update: Option<u32> = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_string_lossy().as_ref() {
            "--minimized" => minimized = true,
            // Asks the running app to close in an orderly way (it resets the driver first) and
            // waits until it is gone. For installers and scripts.
            "--quit" => return quit_running(),
            // `--version` answers without opening a window, so installers and scripts can ask.
            "--version" | "-V" => {
                println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            // Only for the app itself: run as the update helper, and start after an update.
            "--apply-update" if apply.is_none() => apply = args.next().map(PathBuf::from),
            "--after-update" => after_update = args.next().and_then(|code| code.to_str()?.parse().ok()),
            other => {
                eprintln!("error: unknown option {other}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    if let Some(installer) = apply {
        return apply_update(&installer, minimized);
    }

    // One instance: the driver takes orders from one program at a time.
    let _instance = match claim_instance(minimized) {
        Ok(instance) => instance,
        Err(code) => return code,
    };

    init_logging();
    // Installers and the helper of an earlier update are not needed any more.
    let installed = update::installed_folder();
    if let Some(folder) = &installed {
        update::clean_up(folder);
    }
    let after_update = after_update.map(|code| {
        if update::installer_succeeded(code) {
            log::info!("goosesplit: updated to {}", env!("CARGO_PKG_VERSION"));
            (format!("GooseSplit was updated to {}.", env!("CARGO_PKG_VERSION")), false)
        } else {
            log::error!("goosesplit: the update failed with Windows Installer code {code}");
            let log = installed.as_deref().map(update::installer_log).map(|path| format!(" The details are in {}.", path.display()));
            (format!("The update could not be installed (Windows Installer code {code}).{}", log.unwrap_or_default()), true)
        }
    });
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("internal error: {info}");
        previous(info);
    }));

    let hwnd = Arc::new(AtomicIsize::new(0));
    let quit = Arc::new(AtomicBool::new(false));
    let repaint: Arc<Mutex<Option<egui::Context>>> = Arc::default();
    {
        let (quit, hwnd, repaint) = (quit.clone(), hwnd.clone(), repaint.clone());
        goosesplit_winsys::window::on_signal(QUIT_SIGNAL, move || {
            log::info!("goosesplit: asked to quit by another process");
            quit.store(true, Ordering::Relaxed);
            // The window notices the flag in its next frame; a hidden window draws none, so show it.
            if let Some(window) = window_of(&hwnd) {
                window.show();
            }
            if let Ok(ctx) = repaint.lock()
                && let Some(ctx) = ctx.as_ref()
            {
                ctx.request_repaint();
            }
        });
    }
    // Filled when the window is created; kept here so the icon leaves the notification area
    // when the app exits, and so the driver can be released after the window is gone.
    let tray: TraySlot = Rc::default();
    let engaged: Rc<RefCell<Option<Engaged>>> = Rc::default();
    // Whether the window was hidden to the notification area at least once.
    let was_hidden = Arc::new(AtomicBool::new(false));

    let icon = icons::app_icon_rgba(ICON_PIXELS).map(|rgba| egui::IconData { rgba, width: ICON_PIXELS, height: ICON_PIXELS });
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(APP_NAME)
        .with_app_id(APP_ID)
        .with_inner_size(DEFAULT_SIZE)
        .with_min_inner_size(MIN_SIZE)
        .with_visible(!minimized);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport: window::chromeless(viewport), persist_window: true, ..Default::default() };
    let (tray_slot, engaged_slot, creator_hwnd, creator_quit) = (tray.clone(), engaged.clone(), hwnd.clone(), quit.clone());
    // A panic in a frame comes out of here as well. It must not skip the way out below: other
    // threads keep the controller alive, so nothing else would release the driver.
    let result = catch_unwind(AssertUnwindSafe(|| {
        eframe::run_native(
            APP_ID,
            options,
            Box::new(move |cc| {
                let fonts = goosesplit_winsys::fonts::ui_fonts();
                let faces = goosesplit_ui_egui::theme::Faces { regular: fonts.regular, semibold: fonts.semibold, mono: fonts.mono };
                goosesplit_ui_egui::theme::install_fonts(&cc.egui_ctx, faces);
                if let Some(handle) = native_window(cc) {
                    creator_hwnd.store(handle, Ordering::Relaxed);
                }
                if let Ok(mut slot) = repaint.lock() {
                    *slot = Some(cc.egui_ctx.clone());
                }
                let (wake, wake_hwnd, wake_hidden) = (cc.egui_ctx.clone(), creator_hwnd.clone(), was_hidden.clone());
                let backend = Backend::start(move |after| {
                    // eframe would draw a hidden window as well, for nobody: the hidden tick looks
                    // after it. Before it was ever hidden, the window is merely not shown yet.
                    let hidden = wake_hidden.load(Ordering::Relaxed) && window_of(&wake_hwnd).is_some_and(|window| !window.is_visible());
                    if !hidden {
                        wake.request_repaint_after(after);
                    }
                });
                let config = goosesplit_engine::config_file(std::env::var_os("APPDATA").map(PathBuf::from));
                let mut opened = Controller::open(config, backend);
                if let Some((notice, failed)) = after_update {
                    opened.live.notices.push((notice, failed));
                    // Installing the same version again would fail the same way: from now on only on request.
                    opened.auto_update_paused = failed;
                }
                let agent = opened.agent();
                let shared = Arc::new(Mutex::new(opened));
                let running = Engaged { controller: shared.clone(), agent };
                *engaged_slot.borrow_mut() = Some(running.clone());
                if let Some(window) = window_of(&creator_hwnd) {
                    let ending_tray = tray_slot.clone();
                    window.on_end_request(move || {
                        // The icon would linger in the notification area after the process is gone.
                        if let Ok(mut tray) = ending_tray.try_borrow_mut() {
                            drop(tray.take());
                        }
                        end_now(&running)
                    });
                }
                tick_while_hidden(shared.clone(), creator_hwnd.clone(), cc.egui_ctx.clone());
                let made = Tray::new(&shared, &creator_hwnd, &creator_quit, &cc.egui_ctx);
                let mut services = services(&creator_hwnd, &creator_quit, made.is_some().then(|| (tray_slot.clone(), was_hidden.clone())));
                if let Some(tray) = &made {
                    let check = tray.toggle.clone();
                    services.show_enabled = Some(Box::new(move |enabled| {
                        if check.is_checked() != enabled {
                            check.set_checked(enabled);
                        }
                    }));
                }
                *tray_slot.borrow_mut() = made;
                let mut app = App::new(cc, shared, services);
                app.start_hidden = minimized;
                app.started = Some(started);
                Ok(Box::new(app))
            }),
        )
    }));
    log::info!("goosesplit: the window closed");
    drop(tray.borrow_mut().take());
    // The window is gone; let go of the driver before the process ends, and before any message
    // box, which waits for the user.
    if let Some(engaged) = engaged.borrow_mut().take() {
        engaged.release(Some(engaged.controller.lock().unwrap_or_else(|poisoned| poisoned.into_inner())));
    }
    log::info!("goosesplit: exiting");
    match result {
        Ok(Ok(())) => ExitCode::SUCCESS,
        // The panic hook has logged what happened.
        Err(_) => {
            error_box(
                APP_NAME,
                "GooseSplit had to close because of an internal error. Its log, goosesplit.log in %LOCALAPPDATA%\\GooseSplit, says more.",
            );
            ExitCode::FAILURE
        }
        Ok(Err(error)) => {
            log::error!("the window could not be opened: {error}");
            error_box(APP_NAME, &format!("GooseSplit could not open its window.\n\n{error}"));
            ExitCode::FAILURE
        }
    }
}

/// Makes this process the one running instance. When another one runs, brings its window back
/// instead and returns the exit code to end with.
fn claim_instance(minimized: bool) -> Result<SingleInstance, ExitCode> {
    let started = std::time::Instant::now();
    loop {
        if let Some(instance) = SingleInstance::claim(INSTANCE) {
            return Ok(instance);
        }
        if let Some(window) = Window::find(APP_NAME) {
            window.show();
            return Err(ExitCode::SUCCESS);
        }
        if started.elapsed() >= CLAIM_WAIT {
            break;
        }
        std::thread::sleep(POLL);
    }
    // The instance is machine-wide, but only windows of the user's own session can be seen.
    init_logging();
    log::warn!("goosesplit: not started: it is already running, without a window in this session");
    // Nobody is waiting for an answer when Windows starts the app at sign-in.
    if !minimized {
        error_box(APP_NAME, "GooseSplit is already running, possibly for another signed-in user.");
    }
    Err(ExitCode::FAILURE)
}

/// `--quit`: asks the running instance to close and waits until it has. Only the instance's name
/// tells that it is gone: it does not listen for the signal while it starts, nor while it closes.
fn quit_running() -> ExitCode {
    let started = std::time::Instant::now();
    while SingleInstance::exists(INSTANCE) {
        if started.elapsed() >= QUIT_WAIT {
            eprintln!("error: GooseSplit did not close in time");
            return ExitCode::FAILURE;
        }
        goosesplit_winsys::window::send_signal(QUIT_SIGNAL);
        std::thread::sleep(POLL);
    }
    ExitCode::SUCCESS
}

/// The update helper: a copy of this program in the installation's `updates` folder. Waits for
/// the app to close, runs the installer without any window, and starts the app again: the new
/// version, or the old one if the installer failed and put it back. Either way the app says how it
/// went; if there is no app to start, the helper says so.
fn apply_update(installer: &Path, minimized: bool) -> ExitCode {
    /// How long the app gets to close.
    const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
    init_logging();
    if !update::is_staged_installer(installer) {
        log::error!("goosesplit: not installing {}: it is not an update this helper was given", installer.display());
        return ExitCode::from(2);
    }
    let Some(folder) = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.parent()?.to_owned())) else {
        return ExitCode::FAILURE;
    };
    let started = std::time::Instant::now();
    while SingleInstance::exists(INSTANCE) {
        if started.elapsed() > CLOSE_WAIT {
            log::error!("goosesplit: the app did not close; the update was not installed");
            return ExitCode::FAILURE;
        }
        std::thread::sleep(POLL);
    }
    log::info!("goosesplit: installing {}", installer.display());
    let installer_log = update::installer_log(&folder);
    let code = update::run_installer(installer, &installer_log).unwrap_or_else(|error| {
        log::error!("goosesplit: {error}");
        u32::MAX
    });
    log::info!("goosesplit: Windows Installer finished with code {code}");
    let mut app = std::process::Command::new(folder.join("goosesplit.exe"));
    app.arg("--after-update").arg(code.to_string());
    if minimized {
        app.arg("--minimized");
    }
    match app.spawn() {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("goosesplit: the app could not be started again: {error}");
            let text = format!(
                "GooseSplit could not be started again after its update (Windows Installer code {code}): {error}\n\nThe installer's log is {}. The installer from {} puts GooseSplit back.",
                installer_log.display(),
                update::RELEASES_PAGE
            );
            error_box(APP_NAME, &text);
            ExitCode::FAILURE
        }
    }
}

/// What the way out needs: the controller, and the driver's agent on its own for when the
/// controller cannot be used.
#[derive(Clone)]
struct Engaged {
    controller: Arc<Mutex<Controller>>,
    agent: Option<Arc<Agent>>,
}

impl Engaged {
    /// Lets go of the driver: through the controller, which also saves what was being typed, or
    /// without it when it stays busy (`None`) or fails on what a panic left behind.
    fn release(&self, controller: Option<MutexGuard<'_, Controller>>) {
        let orderly = controller.is_some_and(|mut controller| catch_unwind(AssertUnwindSafe(|| controller.shutdown())).is_ok());
        if !orderly && let Some(agent) = &self.agent {
            log::warn!("goosesplit: releasing the driver without the controller");
            agent.shutdown();
        }
        log::info!("goosesplit: the driver is released");
    }
}

/// The controller, for a request that does not come from a frame. The upkeep of a hidden window
/// holds it for a moment every few seconds: that is waited for, up to `wait`. `None` when it stays
/// busy, which means that a file dialog is open on this same thread: waiting longer would never end.
fn lock_soon(controller: &Mutex<Controller>, wait: std::time::Duration) -> Option<MutexGuard<'_, Controller>> {
    let started = std::time::Instant::now();
    loop {
        match controller.try_lock() {
            Ok(guard) => return Some(guard),
            // A panic elsewhere while it was locked leaves plain data.
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if started.elapsed() < wait => std::thread::sleep(std::time::Duration::from_millis(5)),
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// Windows is ending the session, an installer wants the app closed, or the update helper waits
/// for it: release the driver and leave at once. There is no time for the window's own way out,
/// and a hidden window has none.
fn end_now(engaged: &Engaged) -> ! {
    log::info!("goosesplit: asked to end while hidden or by Windows; releasing the driver");
    engaged.release(lock_soon(&engaged.controller, END_LOCK_WAIT));
    log::info!("goosesplit: exiting");
    std::process::exit(0)
}

/// A hidden window asks for no frames, and the controller's upkeep (a configuration changed by the
/// CLI, answers from the worker) happens once per frame. While the window is hidden this thread
/// does it instead. It ends with the process.
///
/// The check mark in the notification-area menu belongs to the window's thread and is set in a
/// frame. So when the main switch has changed, this thread asks for one.
fn tick_while_hidden(controller: Arc<Mutex<Controller>>, hwnd: Arc<AtomicIsize>, ctx: egui::Context) {
    let spawned = std::thread::Builder::new().name("goosesplit-hidden-tick".to_owned()).spawn(move || {
        // The main switch as the last frame asked for here shows it; unknown after the window was
        // shown, because it may have changed since its last frame.
        let mut shown_enabled = None;
        loop {
            std::thread::sleep(HIDDEN_TICK);
            let Some(window) = window_of(&hwnd).filter(|window| !window.is_visible()) else {
                shown_enabled = None;
                continue;
            };
            let restart = lock_soon(&controller, LOCK_WAIT).is_some_and(|mut controller| {
                // Opened while this thread waited: its frames do the upkeep now, and an update
                // must not close it.
                if window.is_visible() {
                    return false;
                }
                controller.window_visible = false;
                controller.tick();
                if shown_enabled.replace(controller.enabled()) != Some(controller.enabled()) {
                    ctx.request_repaint();
                }
                controller.restart_requested()
            });
            // The update helper waits for the app to close. A hidden window draws no frame to
            // close in, so it is asked the way Windows asks it (see `end_now`).
            if restart {
                window.close();
            }
        }
    });
    if let Err(error) = spawned {
        log::warn!("no upkeep while the window is hidden: {error}");
    }
}

/// The window's native handle.
fn native_window(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

fn window_of(hwnd: &AtomicIsize) -> Option<Window> {
    Some(hwnd.load(Ordering::Relaxed)).filter(|handle| *handle != 0).map(Window)
}

/// `tray`: where the notification-area icon is (or will be), with the flag to set when the window
/// is hidden there; `None` when there cannot be one.
fn services(hwnd: &Arc<AtomicIsize>, quit: &Arc<AtomicBool>, tray: Option<(TraySlot, Arc<AtomicBool>)>) -> Services {
    let pick = |name: &'static str, extensions: &'static [&'static str]| rfd::FileDialog::new().add_filter(name, extensions);
    let (hide_hwnd, shown_hwnd, minimized_hwnd) = (hwnd.clone(), hwnd.clone(), hwnd.clone());
    Services {
        pick_program: Some(Box::new(move || pick("Programs", &["exe"]).set_title("Choose a program that goes around the VPN").pick_file())),
        pick_folder: Some(Box::new(|| rfd::FileDialog::new().set_title("Choose a folder whose programs go around the VPN").pick_folder())),
        pick_import: Some(Box::new(move || pick("GooseSplit configuration", &[FILE_EXTENSION]).pick_file())),
        pick_export: Some(Box::new(move |suggested| pick("GooseSplit configuration", &[FILE_EXTENSION]).set_file_name(suggested).save_file())),
        open_url: Some(Box::new(|url| {
            // The default browser, through Explorer, so the page opens with the user's own rights.
            if let Err(error) = std::process::Command::new("explorer.exe").arg(url).spawn() {
                log::warn!("could not open {url}: {error}");
            }
        })),
        // Without a notification-area icon a hidden window could never come back: then closing quits.
        hide: tray.map(|(tray, was_hidden)| -> Box<dyn Fn() -> bool> {
            Box::new(move || {
                let Some(window) = window_of(&hide_hwnd) else { return false };
                let there = tray.try_borrow_mut().is_ok_and(|mut tray| tray.as_mut().is_some_and(Tray::is_there));
                if there {
                    was_hidden.store(true, Ordering::Relaxed);
                    window.hide();
                } else if !window.is_minimized() {
                    // The taskbar button is the way back until there is an icon.
                    log::warn!("goosesplit: no icon in the notification area; minimized instead of hidden");
                    window.minimize();
                }
                there
            })
        }),
        quit_requested: Some(quit.clone()),
        show_enabled: None,
        window_shown: Some(Box::new(move || window_of(&shown_hwnd).is_none_or(Window::is_visible))),
        window_minimized: Some(Box::new(move || window_of(&minimized_hwnd).is_some_and(Window::is_minimized))),
    }
}

/// Where the notification-area icon is kept, for the window's thread only.
type TraySlot = Rc<RefCell<Option<Tray>>>;

/// The icon in the notification area. Its menu works while the window is hidden, when no frame
/// is drawn: the handlers act on the controller and on the native window directly.
struct Tray {
    /// `None` only after it could not be made again (see [`Tray::is_there`]).
    icon: Option<TrayIcon>,
    menu: Menu,
    /// The menu's "Split tunneling" item, whose check mark follows the main switch.
    toggle: CheckMenuItem,
    /// When the icon was last made again. Not at every look: an icon that was added too early
    /// appears by itself as soon as Explorer's taskbar is there.
    remade: Option<std::time::Instant>,
}

impl Tray {
    fn new(controller: &Arc<Mutex<Controller>>, hwnd: &Arc<AtomicIsize>, quit: &Arc<AtomicBool>, ctx: &egui::Context) -> Option<Self> {
        let enabled = controller.lock().map(|controller| controller.enabled()).unwrap_or(true);
        let open = MenuItem::with_id(MenuId::new(MENU_OPEN), "Open GooseSplit", true, None);
        let toggle = CheckMenuItem::with_id(MenuId::new(MENU_TOGGLE), "Split tunneling", true, enabled, None);
        let quit_item = MenuItem::with_id(MenuId::new(MENU_QUIT), "Quit", true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &toggle, &PredefinedMenuItem::separator(), &quit_item]).ok()?;
        let icon = Self::icon(&menu)?;

        let show = {
            let (hwnd, ctx) = (hwnd.clone(), ctx.clone());
            move || {
                if let Some(window) = window_of(&hwnd) {
                    window.show();
                }
                ctx.request_repaint();
            }
        };
        let (menu_show, menu_controller, menu_quit, menu_ctx) = (show.clone(), controller.clone(), quit.clone(), ctx.clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| match event.id.0.as_str() {
            MENU_OPEN => menu_show(),
            MENU_TOGGLE => {
                // Busy only while a file dialog is open; then the click is dropped, and the next
                // frame puts the menu's check mark right again.
                if let Some(mut controller) = lock_soon(&menu_controller, LOCK_WAIT) {
                    controller.toggle_enabled();
                }
                menu_ctx.request_repaint();
            }
            MENU_QUIT => {
                // The window notices the flag in its next frame; a hidden window draws none, so show it.
                menu_quit.store(true, Ordering::Relaxed);
                menu_show();
            }
            _ => {}
        })));
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show();
            }
        }));
        Some(Self { icon: Some(icon), menu, toggle, remade: None })
    }

    fn icon(menu: &Menu) -> Option<TrayIcon> {
        let image = tray_icon::Icon::from_rgba(icons::app_icon_rgba(ICON_PIXELS)?, ICON_PIXELS, ICON_PIXELS).ok()?;
        TrayIconBuilder::new()
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .with_tooltip(APP_NAME)
            .with_icon(image)
            .build()
            .inspect_err(|error| log::warn!("no notification-area icon: {error}"))
            .ok()
    }

    /// Whether the icon really is in the notification area; if not, tries now and then to add it.
    /// Adding can fail while Explorer is busy (at sign-in), and `tray-icon` does not tell. But
    /// changing an icon that is not there fails, so the tooltip is set again to find out.
    fn is_there(&mut self) -> bool {
        let there = |icon: &Option<TrayIcon>| icon.as_ref().is_some_and(|icon| icon.set_tooltip(Some(APP_NAME)).is_ok());
        if !there(&self.icon) && self.remade.is_none_or(|remade| remade.elapsed() >= REMAKE_ICON) {
            self.remade = Some(std::time::Instant::now());
            // The old one goes first, so that there are never two.
            self.icon = None;
            self.icon = Self::icon(&self.menu);
        }
        there(&self.icon)
    }
}

/// Logs to `%LOCALAPPDATA%\GooseSplit\goosesplit.log`: a release build has no console.
fn init_logging() {
    /// The log file, with how much is in it.
    struct Open {
        path: PathBuf,
        file: std::fs::File,
        bytes: u64,
    }
    impl Open {
        fn at(path: PathBuf) -> Option<Self> {
            let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()?;
            let bytes = file.metadata().map_or(0, |metadata| metadata.len());
            Some(Self { path, file, bytes })
        }
        /// Puts a full log aside and begins a new one; where that fails, empties it.
        fn rotate(&mut self) {
            if std::fs::rename(&self.path, self.path.with_extension("old.log")).is_ok()
                && let Some(fresh) = Self::at(self.path.clone())
            {
                *self = fresh;
            } else {
                let _ = self.file.set_len(0);
                self.bytes = 0;
            }
        }
        fn write(&mut self, line: &str) {
            if self.bytes > MAX_LOG_BYTES {
                self.rotate();
            }
            if self.file.write_all(line.as_bytes()).is_ok() {
                self.bytes += line.len() as u64;
            }
        }
    }
    struct FileLog(Mutex<Option<Open>>);
    impl log::Log for FileLog {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Info
        }
        fn log(&self, record: &log::Record<'_>) {
            if !self.enabled(record.metadata()) || !(record.target().starts_with("goosesplit") || record.level() <= log::Level::Warn) {
                return;
            }
            let line = format!(
                "{:?} {:<5} {}\n",
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs(),
                record.level(),
                record.args()
            );
            if cfg!(debug_assertions) {
                eprint!("{line}");
            }
            if let Ok(mut file) = self.0.lock()
                && let Some(file) = file.as_mut()
            {
                file.write(&line);
            }
        }
        fn flush(&self) {}
    }
    let file = std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join(APP_NAME)).and_then(|folder| {
        std::fs::create_dir_all(&folder).ok()?;
        Open::at(folder.join("goosesplit.log"))
    });
    if log::set_boxed_logger(Box::new(FileLog(Mutex::new(file)))).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
}
