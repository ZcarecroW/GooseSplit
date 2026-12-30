//! The session and the command registry (layer 1: no egui, no window, no file system).
//!
//! The document is the user's configuration (profiles, rules, settings). The engine knows nothing
//! about Windows, the driver or the network: it only says which rules apply. The shell hands the
//! result to the driver agent.
//!
//! Every change to the document is a command with a stable id. The desktop UI, the CLI and any
//! automation front end all go through [`Session::execute`], so whatever a panel can do, a script
//! can do too, and nothing changes the document without the undo history knowing.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod commands;
mod history;

pub use goosesplit_core::FormatError;
use goosesplit_core::{Document, ModelError, RuleId};
use serde_json::Value;

pub use commands::{CommandSpec, catalog, find};
use history::History;

/// The file the configuration lives in: `GooseSplit\config.gsplit` under the user's roaming
/// application data folder (pass the value of `%APPDATA%`), or beside the working directory when
/// there is none. The desktop app and the CLI share it.
pub fn config_file(appdata: Option<std::path::PathBuf>) -> std::path::PathBuf {
    appdata.unwrap_or_default().join("GooseSplit").join("config.gsplit")
}

/// Why a command did not run.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum CommandError {
    #[error("unknown command `{0}`")]
    Unknown(String),
    #[error("`{command}` is not available: {why}")]
    Disabled { command: &'static str, why: &'static str },
    #[error("`{command}` needs the parameter `{name}` ({expected})")]
    BadParam { command: &'static str, name: &'static str, expected: &'static str },
    #[error("`{command}` takes its parameters as a JSON object")]
    NotAnObject { command: &'static str },
    #[error("`{command}` has no parameter `{name}`; its parameters: {accepted}")]
    UnknownParam { command: &'static str, name: String, accepted: &'static str },
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error("the configuration could not be read: {0}")]
    Import(String),
}

/// One open document with its history.
pub struct Session {
    document: Document,
    history: History,
    /// The rule commands act on when they are given no id. Not document data: selecting is not
    /// an edit, is not undone and is not saved.
    selected: Option<RuleId>,
    /// Counts every change; the UI compares it to know when something moved.
    revision: u64,
    saved_revision: u64,
}

impl Default for Session {
    fn default() -> Self {
        Self::new(Document::default())
    }
}

impl Session {
    pub fn new(document: Document) -> Self {
        Self { document, history: History::default(), selected: None, revision: 0, saved_revision: 0 }
    }

    /// Opens file bytes as a new session.
    pub fn load(bytes: &[u8]) -> Result<Self, FormatError> {
        goosesplit_core::read(bytes).map(Self::new)
    }

    /// The document as file bytes. Call [`Session::mark_saved`] once they are safely on disk.
    pub fn save(&self) -> Result<Vec<u8>, FormatError> {
        goosesplit_core::write(&self.document, env!("CARGO_PKG_VERSION"))
    }

    pub fn mark_saved(&mut self) {
        self.saved_revision = self.revision;
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Whether there are changes that are not on disk.
    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved_revision
    }

    /// Whether `id` would run now. Menus and buttons grey out by this.
    pub fn enabled(&self, id: &str) -> bool {
        find(id).is_some_and(|spec| (spec.enabled)(self).is_ok())
    }

    /// The selected rule, if it still exists in the active profile.
    pub fn selected(&self) -> Option<RuleId> {
        self.selected
    }

    pub(crate) fn select(&mut self, rule: Option<RuleId>) {
        self.selected = rule.filter(|id| self.document.active_profile().rules.iter().any(|rule| rule.id == *id));
    }

    /// Runs a command. `params` is a JSON object, or `Null` for defaults: a command never opens a
    /// dialog and never asks. Anything else, and a parameter the command does not know, is refused:
    /// a misspelt name must not run the command with its defaults. The answer is a JSON value that says what happened, for scripts.
    pub fn execute(&mut self, id: &str, params: &Value) -> Result<Value, CommandError> {
        let spec = find(id).ok_or_else(|| CommandError::Unknown(id.to_owned()))?;
        check_names(spec, params)?;
        // A command that only lacks a selection is not disabled for a caller that names its rule.
        let named = spec.on_selection && params.get("id").is_some();
        if !named && let Err(why) = (spec.enabled)(self) {
            return Err(CommandError::Disabled { command: spec.id, why });
        }
        (spec.run)(self, params)
    }

    /// Changes the document as one undo step. An error restores the document; a change that
    /// changed nothing leaves no step. Inside a gesture the gesture is the step.
    pub fn edit<T>(&mut self, change: impl FnOnce(&mut Document) -> Result<T, CommandError>) -> Result<T, CommandError> {
        let before = self.document.clone();
        match change(&mut self.document) {
            Ok(answer) => {
                if self.document != before {
                    self.history.record(before);
                    self.revision += 1;
                    self.select(self.selected);
                }
                Ok(answer)
            }
            Err(error) => {
                self.document = before;
                Err(error)
            }
        }
    }

    /// Starts a gesture (a drag, a run of typing): every edit until [`Session::commit_gesture`]
    /// is one undo step, and [`Session::cancel_gesture`] takes all of them back.
    pub fn begin_gesture(&mut self) {
        self.commit_gesture();
        self.history.begin_gesture(&self.document);
    }

    /// Ends the gesture and keeps its changes as one undo step.
    pub fn commit_gesture(&mut self) {
        self.history.commit_gesture(&self.document);
    }

    /// Ends the gesture and restores the document as it was when it began (Escape during a drag).
    pub fn cancel_gesture(&mut self) {
        if let Some(start) = self.history.cancel_gesture()
            && start != self.document
        {
            self.replace(start);
        }
    }

    pub fn in_gesture(&self) -> bool {
        self.history.in_gesture()
    }

    /// Whether there is something to undo, the changes of an open gesture included.
    pub fn can_undo(&self) -> bool {
        self.history.can_undo() || self.gesture_changed()
    }

    /// Whether a gesture is open that has changed the document so far.
    pub fn gesture_changed(&self) -> bool {
        self.history.gesture_changed(&self.document)
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub(crate) fn undo(&mut self) -> bool {
        self.commit_gesture();
        match self.history.undo(&self.document) {
            Some(previous) => {
                self.replace(previous);
                true
            }
            None => false,
        }
    }

    pub(crate) fn redo(&mut self) -> bool {
        self.commit_gesture();
        match self.history.redo(&self.document) {
            Some(next) => {
                self.replace(next);
                true
            }
            None => false,
        }
    }

    fn replace(&mut self, document: Document) {
        self.document = document;
        self.revision += 1;
        // The selection never points at a rule that is gone or in another profile.
        self.select(self.selected);
    }

    /// A summary of the session for scripts and tests.
    pub fn inspect(&self) -> Value {
        serde_json::json!({
            "enabled": self.document.enabled,
            "active": self.document.active,
            "profiles": self.document.profiles,
            "settings": self.document.settings,
            "effectiveRules": self.document.effective_rules(),
            "selected": self.selected,
            "dirty": self.is_dirty(),
            "canUndo": self.can_undo(),
            "canRedo": self.can_redo(),
        })
    }
}

/// Refuses parameters that are neither `Null` nor an object, and names `spec` does not know.
fn check_names(spec: &CommandSpec, params: &Value) -> Result<(), CommandError> {
    let given = match params {
        Value::Null => return Ok(()),
        Value::Object(given) => given,
        _ => return Err(CommandError::NotAnObject { command: spec.id }),
    };
    match given.keys().find(|name| !spec.keys.contains(&name.as_str())) {
        Some(name) => Err(CommandError::UnknownParam { command: spec.id, name: name.clone(), accepted: spec.params }),
        None => Ok(()),
    }
}
