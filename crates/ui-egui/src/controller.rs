//! The app without its window: the configuration, where it is saved, and the system behind it.
//!
//! The window draws from a [`Controller`] and changes things only through [`Controller::run`].
//! The notification-area icon uses the same controller, so "turn split tunneling off" works
//! while the window is hidden and no frame is drawn. Nothing in this file knows about egui.

use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use goosesplit_core::{RuleId, UpdateMode};
use goosesplit_engine::{Session, commands};
use goosesplit_splitdrv::Agent;
use goosesplit_winsys::files::write_atomic;
use goosesplit_winsys::update::Version;
use serde_json::{Value, json};

use crate::backend::{Backend, Live, UpdateState};

/// The first automatic update check comes this long after the start, when the network has settled.
const FIRST_UPDATE_CHECK: Duration = Duration::from_secs(60);
/// Then one every this long.
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(12 * 60 * 60);
/// But the next one comes this soon when a check failed (no connection yet, GitHub has trouble).
const UPDATE_CHECK_RETRY: Duration = Duration::from_secs(30 * 60);

/// A firewall report that names blocked programs is made again this often: the user may be adding
/// the missing rules right now.
const FIREWALL_AGAIN: Duration = Duration::from_secs(30);
/// How often, and with what pause, reading the configuration is tried again at the start.
const READ_TRIES: u32 = 10;
const READ_PAUSE: Duration = Duration::from_millis(50);
/// How often the configuration file is looked at for a change made elsewhere, and how soon a
/// failed save is tried again.
const FILE_EVERY: Duration = Duration::from_secs(2);
/// How often, and with what pause, saving is tried when the app closes. Short: Windows may be
/// waiting for the app to end.
const LAST_SAVE_TRIES: u32 = 5;
const LAST_SAVE_PAUSE: Duration = Duration::from_millis(50);
/// Most messages kept while nobody can see them.
const MAX_NOTICES: usize = 5;

/// Tells one state of the configuration file from another: when it was written, and its length.
type Stamp = (SystemTime, u64);

/// Whether the configuration file could be read when it was last looked at. While it cannot,
/// nothing is written: what is in it is the user's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Readable {
    Yes,
    /// Not since the start: this session does not know the user's rules.
    NotYet,
    /// It was damaged while the app ran: this session still has the rules as they were.
    NoLonger,
}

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
    readable: Readable,
    /// Since when the unreadable file has been gone. A program that replaces a file by deleting
    /// it first leaves a gap, so one look is not enough to call it removed.
    gone_since: Option<Instant>,
    /// The file does not hold this session's configuration although nothing was changed here: it
    /// was damaged by somebody else.
    rewrite: bool,
    /// When saving was last tried, and the failure the user was told about.
    save_tried: Option<Instant>,
    save_failure: Option<String>,
    /// The revision the backend last saw.
    synced: Option<u64>,
    /// The autostart setting last handed to Windows: (start with Windows, start minimized).
    autostart: Option<(bool, bool)>,
    /// The configuration file as this app last wrote or read it. Anything else found there was
    /// written by somebody else.
    written: Option<Stamp>,
    /// When the file was last checked for a change made elsewhere.
    checked: Option<Instant>,
    /// What the firewall was last asked about (the programs of the rules in effect, the direct
    /// adapter), and when.
    firewall_for: Option<(u64, Option<u32>)>,
    firewall_at: Instant,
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
            readable: Readable::Yes,
            gone_since: None,
            rewrite: false,
            save_tried: None,
            save_failure: None,
            synced: None,
            autostart: None,
            written: None,
            checked: None,
            firewall_for: None,
            firewall_at: Instant::now(),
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
        let mut readable = Readable::Yes;
        let mut written = stamp(&config).ok().flatten();
        let session = match read_patiently(&config) {
            Ok(bytes) => Session::load(&bytes).unwrap_or_else(|error| {
                // Keep the damaged file for the user and start fresh rather than refuse to start.
                let notice = match set_aside(&config) {
                    Ok(aside) => {
                        written = None;
                        format!("The configuration could not be read ({error}). It was moved to {}.", aside.display())
                    }
                    Err(why) => {
                        readable = Readable::NotYet;
                        format!("The configuration could not be read ({error}) and not be moved aside ({why}). Changes are not saved until it is repaired or removed.")
                    }
                };
                live.notices.push((notice, true));
                Session::default()
            }),
            // Nothing saved yet.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Session::default(),
            // It is there, but somebody holds it or forbids it. Writing would destroy it.
            Err(error) => {
                readable = Readable::NotYet;
                written = None;
                live.notices.push((format!("The configuration could not be opened ({error}). Your rules load as soon as it can be; until then nothing is saved."), true));
                Session::default()
            }
        };
        let autostart = Some((session.document().settings.autostart, session.document().settings.start_minimized));
        live.installed_folder = backend.installed_folder();
        live.autostart_unsafe = backend.autostart_unsafe();
        let mut controller = Self { session, backend, live, config: Some(config), readable, autostart, written, ..Self::headless() };
        controller.backend.query_autostart();
        controller.sync();
        controller
    }

    /// Runs an engine command. A failure becomes a notice; a panic inside a command is caught so
    /// one bad command cannot take the app (and the driver's state) down with it.
    ///
    /// Any command but the renaming itself ends an open typing run first: it is a step of its own,
    /// takes effect at once and is not taken back by an Escape in the text field.
    ///
    /// The command builds on what the file says now, so a change the CLI made a moment ago is
    /// kept. Not within a typing run: a reload would cut it into one undo step per key.
    pub fn run(&mut self, id: &str, params: Value) -> Option<Value> {
        if id != commands::RULE_RENAME {
            self.end_typing(true);
        }
        if !self.session.in_gesture() {
            self.reload();
        }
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

    /// Flips the main switch as the user sees it: when the CLI has just switched it off too, it
    /// stays off.
    pub fn toggle_enabled(&mut self) {
        self.run(commands::SPLIT_SET_ENABLED, json!({ "enabled": !self.enabled() }));
    }

    /// The driver agent, for a way out that cannot wait for this controller. `None` without a driver.
    pub fn agent(&self) -> Option<Arc<Agent>> {
        self.backend.agent()
    }

    /// Brings the driver, Windows and the file in line with the configuration, if it changed.
    /// A typing run is saved once, when it ends.
    pub fn sync(&mut self) {
        if self.session.in_gesture() || self.synced == Some(self.session.revision()) {
            return;
        }
        // The driver first: it must not wait for a disk.
        self.apply();
        if self.session.is_dirty() {
            self.save();
            if self.synced != Some(self.session.revision()) {
                // The file had been changed elsewhere, and that configuration counts now.
                self.apply();
            }
        }
    }

    /// Hands the configuration to the driver and to Windows.
    fn apply(&mut self) {
        self.synced = Some(self.session.revision());
        let document = self.session.document();
        self.backend.set_rules(document.enabled, &document.settings.tunnel, document.active_profile().rules.clone());
        let wanted = (document.settings.autostart, document.settings.start_minimized);
        if self.autostart.is_some_and(|applied| applied != wanted) {
            self.backend.set_autostart(wanted.0, wanted.1);
        }
        self.autostart = Some(wanted);
    }

    /// Writes the configuration file. The one place that does: it never writes over a file it
    /// could not read, nor over a change somebody else made since this app last saw the file.
    fn save(&mut self) {
        let Some(config) = self.config.clone() else { return };
        if self.readable != Readable::Yes {
            self.live.notices.push(("This change is not saved: the configuration file still cannot be read.".to_owned(), true));
            return;
        }
        self.save_tried = Some(Instant::now());
        let outcome = self.session.save().map_err(|error| error.to_string()).and_then(|bytes| match stamp(&config) {
            Ok(now) if now.is_some() && now != self.written => Ok(None),
            Ok(_) => write_atomic(&config, &bytes).map(|()| Some(bytes)).map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        });
        match outcome {
            Ok(Some(bytes)) => {
                self.session.mark_saved();
                self.rewrite = false;
                self.save_failure = None;
                self.written = stamp_of(&config, &bytes);
            }
            Ok(None) => self.reload(),
            // It is tried again and again: said once.
            Err(error) if self.save_failure.as_ref() == Some(&error) => {}
            Err(error) => {
                self.live.notices.push((format!("The configuration could not be saved: {error}. It is tried again until it works."), true));
                self.save_failure = Some(error);
            }
        }
    }

    /// Whether the file lacks something that may be written to it now.
    fn save_due(&self) -> bool {
        self.config.is_some() && self.readable == Readable::Yes && !self.session.in_gesture() && (self.session.is_dirty() || self.rewrite)
    }

    /// Takes over a configuration that another program (the CLI) wrote since this app last
    /// touched the file, and says so.
    fn reload(&mut self) {
        let Some(config) = self.config.clone() else { return };
        let now = match stamp(&config) {
            Ok(Some(now)) => now,
            Ok(None) => return self.file_is_gone(),
            Err(_) => return,
        };
        self.gone_since = None;
        if Some(now) == self.written {
            return;
        }
        // Held by its writer right now: the next look reads it.
        let Ok(bytes) = std::fs::read(&config) else { return };
        self.written = Some(now);
        let session = match Session::load(&bytes) {
            Ok(session) => session,
            Err(error) => {
                // It stays where it is: the user may have it open in an editor.
                if self.readable == Readable::Yes {
                    self.readable = Readable::NoLonger;
                    self.rewrite = true;
                }
                let text =
                    format!("The changed configuration file could not be read: {error}. Changes are not saved until it is repaired or removed.");
                self.live.notices.push((text, true));
                return;
            }
        };
        self.rewrite = false;
        self.save_failure = None;
        if std::mem::replace(&mut self.readable, Readable::Yes) == Readable::NotYet {
            // These settings are the ones Windows was given before, not a change.
            self.autostart = None;
        } else if session.document() == self.session.document() {
            self.session.mark_saved();
            return;
        }
        let lost = self.session.is_dirty();
        let selected = self.session.selected().and_then(|id| self.session.document().rule(id).cloned());
        self.typing = None;
        self.session = session;
        self.synced = None;
        // The selection stays where it still means the same rule.
        if let Some(old) = selected
            && self.session.document().rule(old.id).is_some_and(|rule| rule.same_target(old.kind, &old.target))
        {
            // Refused when the rule is not in the active profile: then nothing is selected.
            let _ = self.session.execute(commands::RULE_SELECT, &json!({ "id": old.id.0 }));
        }
        self.live.notices.push(if lost {
            ("The configuration was changed outside the app and has been reloaded. Your last change here was not kept.".to_owned(), true)
        } else {
            ("The configuration was changed outside the app and has been reloaded.".to_owned(), false)
        });
    }

    /// The configuration file is not there. When it could not be read before, the user has
    /// removed it as told, and this session's configuration may be saved again.
    fn file_is_gone(&mut self) {
        if self.readable == Readable::Yes {
            return;
        }
        if self.gone_since.get_or_insert_with(Instant::now).elapsed() >= FILE_EVERY {
            self.readable = Readable::Yes;
            self.gone_since = None;
            // The same file put back is news again.
            self.written = None;
        }
    }

    /// Looks after the file every [`FILE_EVERY`]: takes over what changed there and saves what
    /// could not be saved before.
    fn upkeep_file(&mut self) {
        // What is being typed right now is not lost to a reload; a field that only has focus may be.
        if !self.session.gesture_changed() && self.checked.is_none_or(|checked| checked.elapsed() >= FILE_EVERY) {
            self.checked = Some(Instant::now());
            self.reload();
        }
        self.sync();
        if self.save_due() && self.save_tried.is_none_or(|tried| tried.elapsed() >= FILE_EVERY) {
            self.save();
            self.sync();
        }
    }

    /// Keeps the messages nobody has seen yet to a few: each text once, errors rather than others.
    fn tidy_notices(&mut self) {
        let notices = &mut self.live.notices;
        for notice in std::mem::take(notices) {
            notices.retain(|earlier| earlier.0 != notice.0);
            notices.push(notice);
        }
        while notices.len() > MAX_NOTICES {
            let oldest = notices.iter().position(|(_, error)| !error).unwrap_or(0);
            notices.remove(oldest);
        }
    }

    /// Takes in what the backend learned since the last call. Once per frame.
    pub fn tick(&mut self) {
        // A hidden window has no focused field: a typing run left open would never be saved.
        if !self.window_visible {
            self.end_typing(true);
        }
        self.upkeep_file();
        self.backend.poll(&mut self.live);
        self.upkeep_updates();
        self.upkeep_firewall();
        self.tidy_notices();
    }

    /// Reads the firewall's rules for the programs in effect again.
    pub fn check_firewall(&mut self) {
        self.firewall_for = Some(self.firewall_subject());
        self.firewall_at = Instant::now();
        let rules: Vec<RuleId> = self.session.document().effective_rules().iter().map(|rule| rule.id).collect();
        self.backend.load_firewall(&mut self.live, &rules);
    }

    fn firewall_subject(&self) -> (u64, Option<u32>) {
        let mut hasher = std::hash::DefaultHasher::new();
        self.live.resolved_revision.hash(&mut hasher);
        for rule in self.session.document().effective_rules() {
            rule.id.hash(&mut hasher);
        }
        (hasher.finish(), self.live.status.internet.as_ref().map(|adapter| adapter.if_index))
    }

    /// Keeps the firewall report up to date while somebody can see what it says: the window warns
    /// about blocked programs whether or not the Firewall tab was ever opened.
    fn upkeep_firewall(&mut self) {
        // Nothing to ask about before the rules were turned into programs.
        if !self.window_visible || self.live.resolved_revision == 0 {
            return;
        }
        let subject = self.firewall_subject();
        let unsettled =
            self.live.firewall.ready().is_some_and(|view| !view.blocked().is_empty() || (view.direct_profile.is_none() && subject.1.is_some()));
        if self.firewall_for != Some(subject) || (unsettled && self.firewall_at.elapsed() >= FIREWALL_AGAIN) {
            self.check_firewall();
        }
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

    /// Whether a downloaded update installs on its own once the window is hidden.
    pub fn installs_by_itself(&self) -> bool {
        self.session.document().settings.updates == UpdateMode::Install && self.updates_itself() && !self.auto_update_paused
    }

    /// Checks on schedule, and moves an update on as far as the setting allows: "install"
    /// downloads at once and installs while the window is hidden; otherwise only what the user
    /// asked for happens.
    fn upkeep_updates(&mut self) {
        let mode = self.session.document().settings.updates;
        // A failure that names a release is a download or an installation: not a matter of asking again.
        if matches!(self.live.update, UpdateState::Failed { release: None, .. }) {
            self.next_update_check = self.next_update_check.min(Instant::now() + UPDATE_CHECK_RETRY);
        }
        if mode != UpdateMode::Off && Instant::now() >= self.next_update_check {
            self.next_update_check = Instant::now() + UPDATE_CHECK_EVERY;
            self.backend.check_update(&mut self.live, false);
        }
        let automatic = self.installs_by_itself();
        // The user asked for that one attempt. Finding the version again later is not asking.
        if matches!(self.live.update, UpdateState::Failed { .. }) {
            self.install_wanted = false;
        }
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

    /// Lets go of the driver, then saves what is not saved yet. Call before the process exits.
    /// The driver comes first: Windows may end the process at any moment, and a driver left
    /// engaged is worse than a lost change.
    pub fn shutdown(&mut self) {
        self.backend.shutdown();
        self.end_typing(true);
        self.sync();
        for _ in 1..LAST_SAVE_TRIES {
            if !self.save_due() {
                break;
            }
            std::thread::sleep(LAST_SAVE_PAUSE);
            self.save();
        }
    }
}

/// The state of the file at `path`; `None` when there is no such file.
fn stamp(path: &Path) -> std::io::Result<Option<Stamp>> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some((metadata.modified()?, metadata.len()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The state of the file at `path` that this app has just written as `bytes`. `None` when somebody
/// else has written it since: then the next look reads it.
fn stamp_of(path: &Path, bytes: &[u8]) -> Option<Stamp> {
    let stamp = stamp(path).ok().flatten();
    // Read after the look: if it still holds these bytes, the look saw them too.
    std::fs::read(path).is_ok_and(|found| found == bytes).then_some(stamp).flatten()
}

/// Reads a file that a virus scanner, a backup or the CLI may hold for a moment.
fn read_patiently(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut tries = 1;
    loop {
        match std::fs::read(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound && tries < READ_TRIES => {
                tries += 1;
                std::thread::sleep(READ_PAUSE);
            }
            outcome => return outcome,
        }
    }
}

/// Moves a damaged configuration to a name beside it that is not taken, and returns that name.
fn set_aside(config: &Path) -> std::io::Result<PathBuf> {
    let name = |n: u32| config.with_extension(if n == 1 { "broken.gsplit".to_owned() } else { format!("broken-{n}.gsplit") });
    let aside = (1..1000).map(name).find(|path| !path.exists()).unwrap_or_else(|| name(1));
    std::fs::rename(config, &aside)?;
    Ok(aside)
}

#[cfg(test)]
mod tests {
    use super::*;
    use goosesplit_winsys::update::{Asset, Release};
    use std::os::windows::fs::OpenOptionsExt as _;

    /// A configuration file of a test's own, removed with it.
    struct Config(PathBuf);

    impl Config {
        fn new(test: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("goosesplit-controller-test-{}-{test}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            Self(folder.join("config.gsplit"))
        }

        fn open(&self) -> Controller {
            Controller::open(self.0.clone(), Backend::headless())
        }

        /// The names of the rules in the file.
        fn saved(&self) -> Vec<String> {
            names(&Session::load(&std::fs::read(&self.0).unwrap()).unwrap())
        }

        /// Adds a rule the way the CLI does: reads the file, changes it, writes it.
        fn cli_adds(&self, name: &str) {
            let mut session = Session::load(&std::fs::read(&self.0).unwrap()).unwrap();
            session.execute(commands::RULE_ADD, &rule(name)).unwrap();
            write_atomic(&self.0, &session.save().unwrap()).unwrap();
        }
    }

    impl Drop for Config {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn rule(name: &str) -> Value {
        json!({ "kind": "exe", "target": format!(r"C:\apps\{name}.exe"), "name": name })
    }

    fn names(session: &Session) -> Vec<String> {
        session.document().active_profile().rules.iter().map(|rule| rule.name.clone()).collect()
    }

    /// The upkeep as if its waiting times had passed.
    fn tick_later(controller: &mut Controller) {
        controller.checked = None;
        controller.save_tried = None;
        controller.gone_since = controller.gone_since.map(|since| since - FILE_EVERY);
        controller.tick();
    }

    fn errors(controller: &Controller) -> usize {
        controller.live.notices.iter().filter(|(_, error)| *error).count()
    }

    #[test]
    fn a_change_by_the_cli_is_built_upon_and_never_written_over() {
        // Found by review: the app wrote its own copy back after every reload and before it had
        // noticed a change, and the CLI's rule was gone.
        let config = Config::new("conflict");
        let mut controller = config.open();
        assert!(!config.0.exists(), "opening writes nothing");
        controller.run(commands::RULE_ADD, rule("one"));
        config.cli_adds("two");
        // The upkeep has not looked yet.
        controller.run(commands::RULE_ADD, rule("three"));
        assert_eq!(config.saved(), ["one", "two", "three"]);
        assert_eq!(errors(&controller), 0);

        // The selection survives a reload, and the reload itself writes nothing.
        config.cli_adds("four");
        let before = stamp(&config.0).unwrap();
        tick_later(&mut controller);
        assert_eq!(names(&controller.session), ["one", "two", "three", "four"]);
        let selected = controller.session.selected().and_then(|id| controller.session.document().rule(id)).map(|rule| rule.name.clone());
        assert_eq!(selected.as_deref(), Some("three"));
        assert_eq!(stamp(&config.0).unwrap(), before);

        // A typing run cannot be built upon the change: the file wins, and the user is told.
        controller.begin_typing(egui::Id::unique("name"));
        controller.run(commands::RULE_RENAME, json!({ "name": "third" }));
        config.cli_adds("five");
        controller.end_typing(true);
        assert_eq!(config.saved(), ["one", "two", "three", "four", "five"]);
        assert_eq!(names(&controller.session), config.saved());
        assert_eq!(errors(&controller), 1);
    }

    #[test]
    fn a_file_damaged_while_the_app_runs_is_left_alone_until_it_is_repaired_or_removed() {
        let config = Config::new("damaged");
        let mut controller = config.open();
        controller.run(commands::RULE_ADD, rule("one"));
        let good = std::fs::read(&config.0).unwrap();
        let damaged = b"{ \"format\": \"goosesplit\"";
        std::fs::write(&config.0, damaged).unwrap();
        tick_later(&mut controller);
        assert_eq!(errors(&controller), 1);
        controller.run(commands::RULE_ADD, rule("two"));
        tick_later(&mut controller);
        assert_eq!(std::fs::read(&config.0).unwrap(), damaged);
        assert_eq!(errors(&controller), 2, "the user is told that the change is not saved");

        // Repaired: what the file says counts, and it is saved to again.
        std::fs::write(&config.0, &good).unwrap();
        tick_later(&mut controller);
        assert_eq!(names(&controller.session), ["one"]);
        controller.run(commands::RULE_ADD, rule("three"));
        assert_eq!(config.saved(), ["one", "three"]);

        // Removed: the rules the app still has are saved, but not into the gap that a program
        // leaves which deletes the file and writes it again.
        std::fs::write(&config.0, damaged).unwrap();
        tick_later(&mut controller);
        std::fs::remove_file(&config.0).unwrap();
        tick_later(&mut controller);
        assert!(!config.0.exists());
        tick_later(&mut controller);
        assert_eq!(config.saved(), ["one", "three"]);
    }

    #[test]
    fn an_unreadable_file_that_is_removed_does_not_stop_saving_for_good() {
        // Found by review: only a successful load ended "changes are not saved", although the
        // message said that removing the file would do.
        let config = Config::new("removed");
        std::fs::write(&config.0, b"damaged").unwrap();
        // Readable, but it cannot be moved aside.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&config.0).unwrap();
        let mut controller = config.open();
        assert_eq!(controller.readable, Readable::NotYet);
        drop(held);
        std::fs::remove_file(&config.0).unwrap();
        tick_later(&mut controller);
        tick_later(&mut controller);
        assert!(!config.0.exists(), "nothing was changed, so there is nothing to save");
        controller.run(commands::RULE_ADD, rule("one"));
        assert_eq!(config.saved(), ["one"]);
    }

    #[test]
    fn a_failed_save_is_reported_once_and_tried_again_also_on_the_way_out() {
        let config = Config::new("retry");
        let mut controller = config.open();
        controller.run(commands::RULE_ADD, rule("one"));
        // Others may read the file but not replace it, as with a backup.
        let hold = || std::fs::OpenOptions::new().read(true).share_mode(1).open(&config.0).unwrap();
        let held = hold();
        controller.run(commands::RULE_ADD, rule("two"));
        tick_later(&mut controller);
        tick_later(&mut controller);
        assert_eq!(errors(&controller), 1);
        assert_eq!(config.saved(), ["one"]);
        drop(held);
        tick_later(&mut controller);
        assert_eq!(config.saved(), ["one", "two"]);

        let held = hold();
        controller.run(commands::RULE_ADD, rule("three"));
        drop(held);
        controller.shutdown();
        assert_eq!(config.saved(), ["one", "two", "three"]);
    }

    #[test]
    fn unseen_messages_are_kept_to_a_few_without_dropping_an_error_for_a_remark() {
        let mut controller = Controller::headless();
        controller.live.notices.push(("damaged".to_owned(), true));
        for n in 0..20 {
            controller.live.notices.push(("damaged again".to_owned(), true));
            controller.live.notices.push((format!("remark {n}"), false));
        }
        controller.tick();
        let texts: Vec<&str> = controller.live.notices.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(texts, ["damaged", "remark 17", "remark 18", "damaged again", "remark 19"]);
    }

    #[test]
    fn a_failed_update_check_is_repeated_soon() {
        // Seen when GitHub answered with errors for a while: the next try came twelve hours later.
        let mut controller = Controller::headless();
        controller.next_update_check = Instant::now() + UPDATE_CHECK_EVERY;
        controller.live.update = UpdateState::Failed { error: "HTTP status 504".to_owned(), release: None };
        controller.tick();
        let retry = controller.next_update_check;
        assert!(retry <= Instant::now() + UPDATE_CHECK_RETRY);
        // Looking at the failure again does not put the next try off.
        controller.tick();
        assert_eq!(controller.next_update_check, retry);
    }

    #[test]
    fn a_failed_install_is_forgotten_and_not_caught_up_on_when_the_version_is_found_again() {
        // Found by review: the wish outlived the failure, so the next check, hours later,
        // installed the update and closed the app unasked.
        let asset = || Asset { name: String::new(), url: String::new(), size: 1 };
        let release =
            Release { version: Version::parse("99.0.0").unwrap(), page: String::new(), notes: String::new(), installer: asset(), sums: asset() };
        let mut controller = Controller::headless();
        controller.live.installed_folder = Some(PathBuf::from(r"C:\Program Files\GooseSplit"));
        controller.live.update = UpdateState::Available(release.clone());
        controller.install_update();
        assert!(controller.install_wanted);
        controller.live.update = UpdateState::Failed { error: "no connection".to_owned(), release: Some(release.clone()) };
        controller.tick();
        assert!(!controller.install_wanted);
        // Asking again is a new attempt.
        controller.install_update();
        assert!(controller.install_wanted);
    }
}
