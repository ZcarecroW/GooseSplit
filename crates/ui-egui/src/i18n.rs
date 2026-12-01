//! Interface translations. The English text is the key: `tr("Add item")`.
//!
//! A missing translation shows in English and never blocks anything. Feature code adds English
//! only; translations are added to the tables afterwards. Keep `{name}` placeholders identical in
//! both columns.
//!
//! The current language is one setting for the whole process. UI tests therefore all run in the
//! same language (English) and none switches it: tests run in parallel.

use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Language {
    /// BCP 47 code.
    pub code: &'static str,
    /// The language's own name, as the picker shows it.
    pub name: &'static str,
    table: &'static [(&'static str, &'static str)],
}

/// The interface ships in English. A translation is one more entry here with its table.
pub const LANGUAGES: &[Language] = &[Language { code: "en", name: "English", table: &[] }];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// Switches the interface language. An unknown code keeps English.
pub fn set_language(code: &str) {
    let index = LANGUAGES.iter().position(|language| language.code == code).unwrap_or(0);
    CURRENT.store(index, Ordering::Relaxed);
}

pub fn language() -> &'static Language {
    LANGUAGES.get(CURRENT.load(Ordering::Relaxed)).unwrap_or(&LANGUAGES[0])
}

/// The translation of `text`, or `text` itself.
pub fn tr(text: &'static str) -> &'static str {
    language().table.iter().find(|(english, _)| *english == text).map_or(text, |(_, translated)| translated)
}

/// A count with the words that fit it: `trn("{n} program", "{n} programs", count)`. Both texts
/// are keys of their own, so a language with other plural rules can still say it right.
pub fn trn(one: &'static str, other: &'static str, n: usize) -> String {
    trf(if n == 1 { one } else { other }, &[("n", &n)])
}

/// `tr` with `{name}` placeholders filled in: `trf("{n} items", &[("n", &count)])`.
pub fn trf(template: &'static str, values: &[(&str, &dyn Display)]) -> String {
    let mut text = tr(template).to_owned();
    for (name, value) in values {
        text = text.replace(&format!("{{{name}}}"), &value.to_string());
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_translation_keeps_its_placeholders() {
        let placeholders = |text: &str| -> Vec<String> {
            let mut found: Vec<String> = text.split('{').skip(1).filter_map(|rest| rest.split_once('}')).map(|(name, _)| name.to_owned()).collect();
            found.sort();
            found
        };
        for language in LANGUAGES {
            for (english, translated) in language.table {
                assert_eq!(placeholders(english), placeholders(translated), "{}: {english}", language.code);
            }
        }
    }
}
