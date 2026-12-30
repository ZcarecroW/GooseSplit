//! From rules to programs: which `.exe` files a rule stands for right now.
//!
//! The driver only knows programs by path. A rule for a single program is that path; a folder
//! rule is every program in the folder; a Store-app rule is every program of the package where
//! it is installed today (the folder moves with each update, which is why the rule stores the
//! package family name instead).

use std::path::{Path, PathBuf};

use goosesplit_core::{Rule, RuleId, RuleKind};

use crate::apps::{self, FoundExes};

/// Said of a rule whose folder holds more than is searched.
const INCOMPLETE: &str = "Only part of it is covered: too many files or subfolders. Add its subfolders as rules of their own.";
/// Said of a rule whose folder has parts that Windows does not let the app read.
const UNREADABLE: &str = "Only part of it is covered: some of its subfolders could not be read.";
/// Said of a path that is not a full one. Windows would look for it in the folder the app happens
/// to run in, which is often `System32`, and exclude programs nobody asked for.
const NOT_COMPLETE: &str = "The path is not complete.";

/// What a rule stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub rule: RuleId,
    /// Full paths of the programs to exclude.
    pub exes: Vec<PathBuf>,
    /// Why the rule excludes nothing or might not work, in a sentence for the user.
    pub problem: Option<String>,
    /// Whether what the rule names was not there or could not be read: a drive or a network that is
    /// not connected yet, an app that is not installed. Worth another look soon.
    pub missing: bool,
}

/// Finds the programs behind a rule. Touches the file system and, for Store apps, the package
/// manager; a folder with very many files takes seconds: call it from a worker thread.
pub fn resolve(rule: &Rule) -> Resolved {
    let (exes, problem, missing) = match rule.kind {
        // A rule from an imported or hand-edited configuration can hold anything.
        RuleKind::Exe | RuleKind::Folder if !Path::new(&rule.target).is_absolute() => (Vec::new(), Some(NOT_COMPLETE.to_owned()), false),
        RuleKind::Exe => {
            let path = PathBuf::from(&rule.target);
            // A missing program stays on the list: the driver matches by path, so the rule works
            // again as soon as the program is back.
            let missing = !path.is_file();
            (vec![path], missing.then(|| "The program was not found at this path.".to_owned()), missing)
        }
        RuleKind::Folder => {
            let folder = Path::new(&rule.target);
            if !folder.is_dir() {
                (Vec::new(), Some("The folder was not found.".to_owned()), true)
            } else if std::fs::read_dir(folder).is_err() {
                (Vec::new(), Some("The folder could not be read.".to_owned()), true)
            } else {
                let FoundExes { exes, complete, unreadable } = apps::exes_in(folder);
                let problem = match (complete, unreadable) {
                    (false, _) => Some(INCOMPLETE),
                    (true, true) => Some(UNREADABLE),
                    (true, false) => exes.is_empty().then_some("The folder contains no programs."),
                };
                (exes, problem.map(str::to_owned), false)
            }
        }
        RuleKind::StoreApp => match apps::store_app(&rule.target) {
            Some(app) => (
                app.exes,
                (!app.complete).then(|| "Only part of the app's programs is covered: it has too many, or some could not be read.".to_owned()),
                false,
            ),
            None => (Vec::new(), Some("The app is not installed.".to_owned()), true),
        },
    };
    Resolved { rule: rule.id, exes, problem, missing }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_depends_on_the_working_folder_stands_for_nothing() {
        // `.` and `C:` are folders that exist: the ones this test runs in.
        for (kind, target) in [
            (RuleKind::Folder, "."),
            (RuleKind::Folder, "C:"),
            (RuleKind::Folder, r"\Windows"),
            (RuleKind::Exe, "game.exe"),
            (RuleKind::Exe, "C:game.exe"),
        ] {
            let rule = Rule { id: RuleId(1), kind, target: target.to_owned(), name: String::new(), enabled: true };
            let resolved = resolve(&rule);
            assert_eq!((resolved.exes.len(), resolved.problem.as_deref()), (0, Some(NOT_COMPLETE)), "{target}");
        }
    }
}
