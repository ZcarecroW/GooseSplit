//! The app without its window: the configuration, where it is saved, and the system behind it.
//!
//! The window draws from a [`Controller`] and changes things only through [`Controller::run`].
//! The notification-area icon uses the same controller, so "turn split tunneling off" works
//! while the window is hidden and no frame is drawn. Nothing in this file knows about egui.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use goosesplit_core::UpdateMode;
use goosesplit_engine::{Session, commands};
use goosesplit_winsys::update::Version;
use serde_json::Value;

use crate::backend::{Backend, Live, UpdateState};

/// The first automatic update check comes this long after the start, when the network has settled.
const FIRST_UPDATE_CHECK: Duration = Duration::from_secs(60);
/// Then one every this long.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(12 * 60 * 60);

/// The one object that holds the app's state.
pub struct Controller {
    pub session: Session,
    pub backend: Backend,
    pub live: Live,
    /// Whether the window is shown. The window says so in every frame; the upkeep thread of the
    /// desktop binary while it is hidden.
    pub window_visible: bool,
    /// Where the configuration is saved. `None`: nowhere (tests, offscreen rendering).
    config: Option<PathBuf>,
    /// The revision the backend and the file last saw.
    synced: Option<u64>,
    /// The autostart setting last handed to Windows: (start with Windows, start minimized).
    autostart: Option<(bool, bool)>,
    /// The configuration file's modification time after this app last wrote or read it.
    written: Option<std::time::SystemTime>,
    /// When the file was last checked for a change made elsewhere.
    checked: Option<std::time::Instant>,
    /// When the next automatic update check is due.
    next_update_check: Instant,
    /// The user asked to install the available update.
    install_wanted: bool,
    /// The version whose banner the user put away ("Not now"), until the next start.
    pub dismissed_update: Option<Version>,
    /// An update failed to install just before this start: "install automatically" waits for
    /// the user until the next start, so a broken installer is not tried again and again.
    pub auto_update_paused: bool,
    /// The text field whose typing run is the open undo gesture. The run ends as soon as that
    /// field no longer has focus, however it lost it: a click elsewhere, a tab switch that stops
    /// drawing the field, hiding the window. Until then nothing is saved.
    pub typing: Option<egui::Id>,
}

impl Controller {
    /// A controller that touches no file and no driver.
    pub fn headless() -> Self {
        Self {
            session: Session::default(),
            backend: Backend::headless(),
            live: Live::default(),
            window_visible: true,
            config: None,
            synced: None,
            autostart: None,
            written: None,
            checked: None,
            next_update_check: Instant::now() + FIRST_UPDATE_CHECK,
            install_wanted: false,
            dismissed_update: None,
            auto_update_paused: false,
            typing: None,
        }
    }

    /// Starts a typing run in the field `id`: its changes become one undo step.
    pub fn begin_typing(&mut self, id: egui::Id) {
        self.end_typing(true);
        self.session.begin_gesture();
        self.typing = Some(id);
    }

    /// Ends the typing run, if one is open: keeps it as one undo step and saves it, or (`keep`
    /// false, Escape) takes it back.
    pub fn end_typing(&mut self, keep: bool) {
        if self.typing.take().is_none() {
            return;
        }
        if keep {
            self.session.commit_gesture();
        } else {
            self.session.cancel_gesture();
        }
        self.sync();
    }

    /// Loads the configuration from `config` (a missing file is an empty configuration) and
    /// hands it to `backend`.
    pub fn open(config: PathBuf, backend: Backend) -> Self {
        let mut live = Live::default();
        let session = match std::fs::read(&config) {
            Ok(bytes) => Session::load(&bytes).unwrap_or_else(|error| {
                // Keep the unreadable file for the user and start fresh rather than refuse to start.
                let aside = config.with_extension("broken.gsplit");
                let _ = std::fs::rename(&config, &aside);
                live.notices.push((format!("The configuration could not be read ({error}). It was moved to {}.", aside.display()), true));
                Session::default()
            }),
            Err(_) => Session::default(),
        };
        let autostart = Some((session.document().settings.autostart, session.document().settings.start_minimized));
        let written = modified(&config);
        live.installed_folder = backend.installed_folder();
        let mut controller = Self { session, backend, live, config: Some(config), autostart, written, ..Self::headless() };
        controller.backend.query_autostart();
        controller.sync();
        controller
    }

    /// Runs an engine command. A failure becomes a notice; a panic inside a command is caught so
    /// one bad command cannot take the app (and the driver's state) down with it.
    pub fn run(&mut self, id: &str, params: Value) -> Option<Value> {
        let session = &mut self.session;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session.execute(id, &params)));
        let answer = match outcome {
            Ok(Ok(answer)) => Some(answer),
            Ok(Err(error)) => {
                self.live.notices.push((error.to_string(), true));
                None
            }
            Err(_) => {
                log::error!("command {id} panicked");
                self.live.notices.push((format!("Something went wrong in {id}."), true));
                None
            }
        };
        self.sync();
        answer
    }

    /// Whether split tunneling is switched on.
    pub fn enabled(&self) -> bool {
        self.session.document().enabled
    }

    /// Flips the main switch. For the notification-area menu.
    pub fn toggle_enabled(&mut self) {
        self.run(commands::SPLIT_SET_ENABLED, Value::Null);
    }

    /// Brings the file, the driver and Windows in line with the configuration, if it changed.
    /// A typing run is saved once, when it ends.
    pub fn sync(&mut self) {
        if self.session.in_gesture() || self.synced == Some(self.session.revision()) {
            return;
        }
        self.synced = Some(self.session.revision());
        let document = self.session.document();
        self.backend.set_rules(document.enabled, &document.settings.tunnel, document.active_profile().rules.clone());
        let wanted = (document.settings.autostart, document.settings.start_minimized);
        if self.autostart.is_some_and(|applied| applied != wanted) {
            self.backend.set_autostart(wanted.0, wanted.1);
        }
        self.autostart = Some(wanted);
        if let Some(config) = self.config.clone() {
            match self
                .session
                .save()
                .map_err(|error| error.to_string())
                .and_then(|bytes| write_atomic(&config, &bytes).map_err(|error| error.to_string()))
            {
                Ok(()) => {
                    self.session.mark_saved();
                    self.written = modified(&config);
                }
                Err(error) => self.live.notices.push((format!("The configuration could not be saved: {error}"), true)),
            }
        }
    }

    /// Takes over a configuration that another program (the CLI) wrote since this app last
    /// touched the file. Looks at the file at most every two seconds.
    fn reload_if_changed(&mut self) {
        /// How often the file is looked at.
        const EVERY: std::time::Duration = std::time::Duration::from_secs(2);
        let Some(config) = self.config.clone() else { return };
        if self.session.in_gesture() || self.checked.is_some_and(|checked| checked.elapsed() < EVERY) {
            return;
        }
        self.checked = Some(std::time::Instant::now());
        let now = modified(&config);
        if now.is_none() || now == self.written {
            return;
        }
        self.written = now;
        let Ok(bytes) = std::fs::read(&config) else { return };
        match Session::load(&bytes) {
            Ok(session) if session.document() != self.session.document() => {
                self.session = session;
                self.synced = None;
                self.live.notices.push(("The configuration was changed outside the app and has been reloaded.".to_owned(), false));
            }
            Ok(_) => {}
            Err(error) => self.live.notices.push((format!("The changed configuration file could not be read: {error}"), true)),
        }
    }

    /// Takes in what the backend learned since the last call. Once per frame.
    pub fn tick(&mut self) {
        // A hidden window has no focused field: a typing run left open would never be saved.
        if !self.window_visible {
            self.end_typing(true);
        }
        self.reload_if_changed();
        self.sync();
        self.backend.poll(&mut self.live);
        self.upkeep_updates();
    }

    /// Looks for a new version now and says what it found, whatever the update setting is.
    pub fn check_for_updates(&mut self) {
        self.backend.check_update(&mut self.live, true);
    }

    /// Whether this copy can install updates itself (it was installed with the MSI).
    pub fn updates_itself(&self) -> bool {
        self.live.installed_folder.is_some()
    }

    /// Downloads (if needed) and installs the update on offer. The app closes and the new version
    /// starts.
    pub fn install_update(&mut self) {
        if let UpdateState::Failed { release: Some(release), .. } = &self.live.update {
            self.live.update = UpdateState::Available(release.clone());
        }
        self.install_wanted = true;
        self.upkeep_updates();
    }

    /// The update helper has taken over and the app must close.
    pub fn restart_requested(&self) -> bool {
        self.live.restart_for_update
    }

    /// Checks on schedule, and moves an update on as far as the setting allows: "install"
    /// downloads at once and installs while the window is hidden; otherwise only what the user
    /// asked for happens.
    fn upkeep_updates(&mut self) {
        let mode = self.session.document().settings.updates;
        if mode != UpdateMode::Off && Instant::now() >= self.next_update_check {
            self.next_update_check = Instant::now() + UPDATE_CHECK_EVERY;
            self.backend.check_update(&mut self.live, false);
        }
        let automatic = mode == UpdateMode::Install && self.updates_itself() && !self.auto_update_paused;
        match &self.live.update {
            UpdateState::Available(release) if self.updates_itself() && (automatic || self.install_wanted) => {
                let release = release.clone();
                self.backend.download_update(&mut self.live, release);
            }
            UpdateState::Ready { release, installer } if self.install_wanted || (automatic && !self.window_visible) => {
                let (release, installer) = (release.clone(), installer.clone());
                self.install_wanted = false;
                // Back the way it was: hidden in the notification area, or with its window.
                let minimized = !self.window_visible;
                self.backend.install_update(&mut self.live, release, installer, minimized);
            }
            _ => {}
        }
    }

    /// Lets go of the driver. Call before the process exits.
    pub fn shutdown(&mut self) {
        self.sync();
        self.backend.shutdown();
    }
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|metadata| metadata.modified()).ok()
}

/// Writes through a temporary file beside the destination, so a crash never leaves half a file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("config");
    let staged = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&staged)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&staged, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    result
}
