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

/// What a rule stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub rule: RuleId,
    /// Full paths of the programs to exclude.
    pub exes: Vec<PathBuf>,
    /// Why the rule excludes nothing or might not work, in a sentence for the user.
    pub problem: Option<String>,
}

/// Resolves each rule. Touches the file system and, for Store apps, the package manager: call
/// it from a worker thread.
pub fn resolve(rules: &[Rule]) -> Vec<Resolved> {
    rules.iter().map(resolve_one).collect()
}

fn resolve_one(rule: &Rule) -> Resolved {
    let (exes, problem) = match rule.kind {
        RuleKind::Exe => {
            let path = PathBuf::from(&rule.target);
            // A missing program stays on the list: the driver matches by path, so the rule works
            // again as soon as the program is back.
            let problem = (!path.is_file()).then(|| "The program was not found at this path.".to_owned());
            (vec![path], problem)
        }
        RuleKind::Folder => {
            let folder = Path::new(&rule.target);
            if !folder.is_dir() {
                (Vec::new(), Some("The folder was not found.".to_owned()))
            } else {
                let FoundExes { exes, complete } = apps::exes_in(folder);
                let problem = if !complete { Some(INCOMPLETE) } else { exes.is_empty().then_some("The folder contains no programs.") };
                (exes, problem.map(str::to_owned))
            }
        }
        RuleKind::StoreApp => match apps::store_app(&rule.target) {
            Some(app) => (app.exes, (!app.complete).then(|| "Only part of the app's programs is covered: it has too many.".to_owned())),
            None => (Vec::new(), Some("The app is not installed.".to_owned())),
        },
    };
    Resolved { rule: rule.id, exes, problem }
}
