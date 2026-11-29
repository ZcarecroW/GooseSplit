//! The app without its window: the configuration, where it is saved, and the system behind it.
//!
//! The window draws from a [`Controller`] and changes things only through [`Controller::run`].
//! The notification-area icon uses the same controller, so "turn split tunneling off" works
//! while the window is hidden and no frame is drawn. Nothing in this file knows about egui.

use std::path::{Path, PathBuf};

use goosesplit_engine::{Session, commands};
use serde_json::Value;

use crate::backend::{Backend, Live};

/// The one object that holds the app's state.
pub struct Controller {
    pub session: Session,
    pub backend: Backend,
    pub live: Live,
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
}

impl Controller {
    /// A controller that touches no file and no driver.
    pub fn headless() -> Self {
        Self {
            session: Session::default(),
            backend: Backend::headless(),
            live: Live::default(),
            config: None,
            synced: None,
            autostart: None,
            written: None,
            checked: None,
        }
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
        let mut controller = Self { session, backend, live, config: Some(config), synced: None, autostart, written, checked: None };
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
        self.reload_if_changed();
        self.sync();
        self.backend.poll(&mut self.live);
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
