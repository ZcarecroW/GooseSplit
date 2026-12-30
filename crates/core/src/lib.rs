//! GooseSplit's document model and its file format (layer 0: no egui, no threads, no file system).
//!
//! The "document" is the user's configuration: profiles of rules that name the apps whose traffic
//! goes around the VPN, plus a few settings. It is saved as one JSON file, undone as a whole, and
//! read as untrusted input.

use serde::{Deserialize, Serialize};

/// The `format` field of a saved configuration.
pub const FORMAT: &str = "goosesplit";
/// The newest file version this build writes and reads.
pub const FORMAT_VERSION: u32 = 1;
/// Upper bound on a configuration file. Files are untrusted input: refuse before allocating.
/// Nothing larger is written either, so what was saved can always be read again.
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
/// The highest id taken over from a file: the largest whole number every JSON reader keeps exact.
/// A file with a higher one gets new ids throughout, so the counter can never run out and hand
/// the same id to two rules.
const MAX_ID: u64 = (1 << 53) - 1;
/// Upper bound on profiles.
pub const MAX_PROFILES: usize = 64;
/// Upper bound on rules in one profile.
pub const MAX_RULES: usize = 2000;
/// Longest name of a profile or a rule, in characters.
pub const MAX_NAME_CHARS: usize = 120;
/// Longest rule target, in characters (the longest path Windows accepts).
pub const MAX_TARGET_CHARS: usize = 32_767;
/// The name of the profile a new configuration starts with.
pub const DEFAULT_PROFILE_NAME: &str = "Default";

/// Stable identity of a rule for the lifetime of a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RuleId(pub u64);

/// Stable identity of a profile for the lifetime of a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ProfileId(pub u64);

/// What a rule's target names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleKind {
    /// One program: the target is the full path of an `.exe`.
    Exe,
    /// Every program in a folder and its subfolders: the target is the folder's path.
    Folder,
    /// A packaged (Microsoft Store) app: the target is its package family name, which survives
    /// updates that move the app's files.
    StoreApp,
}

impl RuleKind {
    /// The word scripts use for this kind.
    pub fn as_str(self) -> &'static str {
        match self {
            RuleKind::Exe => "exe",
            RuleKind::Folder => "folder",
            RuleKind::StoreApp => "storeApp",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "exe" => Some(RuleKind::Exe),
            "folder" => Some(RuleKind::Folder),
            "storeApp" => Some(RuleKind::StoreApp),
            _ => None,
        }
    }
}

/// One app (or group of apps) that goes around the VPN.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: RuleId,
    pub kind: RuleKind,
    /// A path or a package family name, by `kind`.
    pub target: String,
    /// What the list shows.
    pub name: String,
    /// A paused rule stays in the list but excludes nothing.
    pub enabled: bool,
}

impl Rule {
    /// Whether this rule names the same thing as (`kind`, `target`). Windows paths and package
    /// family names compare without case.
    pub fn same_target(&self, kind: RuleKind, target: &str) -> bool {
        self.kind == kind && target_key(&self.target) == target_key(target)
    }
}

/// What two targets of the same kind are compared by. To look many targets up in one list, keep
/// the keys of the list instead of calling [`Rule::same_target`] for every pair.
pub fn target_key(target: &str) -> String {
    target.trim().trim_end_matches(['\\', '/']).replace('/', "\\").to_lowercase()
}

/// A named set of rules. One profile is active at a time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: ProfileId,
    pub name: String,
    pub rules: Vec<Rule>,
}

/// Which network adapter is the VPN tunnel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TunnelChoice {
    /// Find it: GooseVPN's connection first, then any other VPN-like adapter that is up.
    #[default]
    Auto,
    /// The adapter with this name (as Windows shows it in "Network connections").
    Adapter(String),
}

/// How GooseSplit keeps itself up to date.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UpdateMode {
    /// Look for new versions and install them without asking.
    Install,
    /// Look for new versions and say so; installing one is a click.
    #[default]
    Notify,
    /// Do not look.
    Off,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub tunnel: TunnelChoice,
    /// Start with Windows.
    pub autostart: bool,
    /// Start in the notification area, without showing the window.
    pub start_minimized: bool,
    pub updates: UpdateMode,
}

/// The configuration: everything that is saved and undone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    /// The main switch. Off: nothing is excluded, whatever the rules say.
    pub enabled: bool,
    /// Never empty.
    pub profiles: Vec<Profile>,
    /// The id of a profile in `profiles`.
    pub active: ProfileId,
    #[serde(default)]
    pub settings: Settings,
    next_id: u64,
}

impl Default for Document {
    fn default() -> Self {
        let first = Profile { id: ProfileId(1), name: DEFAULT_PROFILE_NAME.to_owned(), rules: Vec::new() };
        Self { enabled: true, active: first.id, profiles: vec![first], settings: Settings::default(), next_id: 2 }
    }
}

/// Why a change to the configuration was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("there is no profile with id {0}")]
    NoSuchProfile(u64),
    #[error("there is no rule with id {0}")]
    NoSuchRule(u64),
    #[error("the last profile cannot be removed")]
    LastProfile,
    #[error("there are already {MAX_PROFILES} profiles")]
    TooManyProfiles,
    #[error("the profile already has {MAX_RULES} rules")]
    TooManyRules,
    #[error("\"{0}\" is already in this profile")]
    Duplicate(String),
    #[error("a name cannot be empty")]
    EmptyName,
    #[error("a rule needs a path or a package name")]
    EmptyTarget,
    #[error("the path or package name is too long")]
    TargetTooLong,
    #[error("the path must be complete, like C:\\Games\\game.exe")]
    IncompletePath,
}

impl Document {
    fn fresh_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    pub fn profile(&self, id: ProfileId) -> Option<&Profile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    fn profile_mut(&mut self, id: ProfileId) -> Result<&mut Profile, ModelError> {
        self.profiles.iter_mut().find(|profile| profile.id == id).ok_or(ModelError::NoSuchProfile(id.0))
    }

    /// The profile whose rules apply.
    pub fn active_profile(&self) -> &Profile {
        // `profiles` is never empty and `active` always names one of them; the fallback only
        // guards against a bug elsewhere.
        static EMPTY: Profile = Profile { id: ProfileId(0), name: String::new(), rules: Vec::new() };
        self.profile(self.active).or_else(|| self.profiles.first()).unwrap_or(&EMPTY)
    }

    /// Adds an empty profile at the end and returns its id. It does not become active.
    pub fn add_profile(&mut self, name: &str) -> Result<ProfileId, ModelError> {
        if self.profiles.len() >= MAX_PROFILES {
            return Err(ModelError::TooManyProfiles);
        }
        let name = clean_name(name)?;
        let id = ProfileId(self.fresh_id());
        self.profiles.push(Profile { id, name, rules: Vec::new() });
        Ok(id)
    }

    /// Adds a copy of a profile, rules included, after the original and returns its id.
    pub fn duplicate_profile(&mut self, id: ProfileId, name: &str) -> Result<ProfileId, ModelError> {
        if self.profiles.len() >= MAX_PROFILES {
            return Err(ModelError::TooManyProfiles);
        }
        let name = clean_name(name)?;
        let index = self.profiles.iter().position(|profile| profile.id == id).ok_or(ModelError::NoSuchProfile(id.0))?;
        let mut rules = self.profiles.get(index).map(|profile| profile.rules.clone()).unwrap_or_default();
        for rule in &mut rules {
            rule.id = RuleId(self.fresh_id());
        }
        let copy = ProfileId(self.fresh_id());
        self.profiles.insert(index + 1, Profile { id: copy, name, rules });
        Ok(copy)
    }

    /// Removes a profile. The last one stays; removing the active one activates its neighbour.
    pub fn remove_profile(&mut self, id: ProfileId) -> Result<(), ModelError> {
        let index = self.profiles.iter().position(|profile| profile.id == id).ok_or(ModelError::NoSuchProfile(id.0))?;
        if self.profiles.len() == 1 {
            return Err(ModelError::LastProfile);
        }
        self.profiles.remove(index);
        if self.active == id {
            let neighbour = index.min(self.profiles.len() - 1);
            self.active = self.profiles.get(neighbour).map_or(self.active, |profile| profile.id);
        }
        Ok(())
    }

    pub fn rename_profile(&mut self, id: ProfileId, name: &str) -> Result<(), ModelError> {
        let name = clean_name(name)?;
        self.profile_mut(id)?.name = name;
        Ok(())
    }

    pub fn activate(&mut self, id: ProfileId) -> Result<(), ModelError> {
        self.profile_mut(id)?;
        self.active = id;
        Ok(())
    }

    /// A rule by id, in whichever profile holds it.
    pub fn rule(&self, id: RuleId) -> Option<&Rule> {
        self.profiles.iter().flat_map(|profile| &profile.rules).find(|rule| rule.id == id)
    }

    fn rule_mut(&mut self, id: RuleId) -> Result<&mut Rule, ModelError> {
        self.profiles.iter_mut().flat_map(|profile| &mut profile.rules).find(|rule| rule.id == id).ok_or(ModelError::NoSuchRule(id.0))
    }

    /// Adds an enabled rule to a profile and returns its id. An empty `name` takes the last part
    /// of the target. The same target twice in one profile is refused, and so is a path that depends
    /// on the current directory (`game.exe`, `C:`): it would name something else in every process.
    pub fn add_rule(&mut self, profile: ProfileId, kind: RuleKind, target: &str, name: &str) -> Result<RuleId, ModelError> {
        let target = target.trim();
        if target.is_empty() {
            return Err(ModelError::EmptyTarget);
        }
        if target.chars().count() > MAX_TARGET_CHARS {
            return Err(ModelError::TargetTooLong);
        }
        if matches!(kind, RuleKind::Exe | RuleKind::Folder) && !std::path::Path::new(target).is_absolute() {
            return Err(ModelError::IncompletePath);
        }
        let name = if name.trim().is_empty() { default_name(kind, target) } else { clean_name(name)? };
        let existing = self.profile(profile).ok_or(ModelError::NoSuchProfile(profile.0))?;
        if existing.rules.len() >= MAX_RULES {
            return Err(ModelError::TooManyRules);
        }
        if let Some(rule) = existing.rules.iter().find(|rule| rule.same_target(kind, target)) {
            return Err(ModelError::Duplicate(rule.name.clone()));
        }
        let id = RuleId(self.fresh_id());
        self.profile_mut(profile)?.rules.push(Rule { id, kind, target: target.to_owned(), name, enabled: true });
        Ok(id)
    }

    pub fn remove_rule(&mut self, id: RuleId) -> Result<(), ModelError> {
        for profile in &mut self.profiles {
            let before = profile.rules.len();
            profile.rules.retain(|rule| rule.id != id);
            if profile.rules.len() != before {
                return Ok(());
            }
        }
        Err(ModelError::NoSuchRule(id.0))
    }

    pub fn set_rule_enabled(&mut self, id: RuleId, enabled: bool) -> Result<(), ModelError> {
        self.rule_mut(id)?.enabled = enabled;
        Ok(())
    }

    pub fn rename_rule(&mut self, id: RuleId, name: &str) -> Result<(), ModelError> {
        let name = clean_name(name)?;
        self.rule_mut(id)?.name = name;
        Ok(())
    }

    /// The rules that exclude something right now: none when the main switch is off, otherwise
    /// the active profile's rules that are not paused.
    pub fn effective_rules(&self) -> Vec<&Rule> {
        if !self.enabled {
            return Vec::new();
        }
        self.active_profile().rules.iter().filter(|rule| rule.enabled).collect()
    }
}

fn clean_name(name: &str) -> Result<String, ModelError> {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME_CHARS).collect();
    if name.is_empty() { Err(ModelError::EmptyName) } else { Ok(name) }
}

/// The name a rule gets when none is given: the file name without `.exe`, the folder's name, or
/// the package name without its publisher suffix.
pub fn default_name(kind: RuleKind, target: &str) -> String {
    let target = target.trim().trim_end_matches(['\\', '/']);
    let last = target.rsplit(['\\', '/']).next().unwrap_or(target);
    let name = match kind {
        RuleKind::Exe => last.strip_suffix(".exe").or_else(|| last.strip_suffix(".EXE")).unwrap_or(last),
        RuleKind::Folder => last,
        RuleKind::StoreApp => last.split('_').next().unwrap_or(last),
    };
    clean_name(name).unwrap_or_else(|_| target.chars().take(MAX_NAME_CHARS).collect())
}

/// Why a file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("the file is larger than {MAX_FILE_BYTES} bytes")]
    TooLarge,
    #[error("the file is not a {FORMAT} configuration")]
    WrongFormat,
    #[error("the file was written by a newer version (file version {0}, this build reads up to {FORMAT_VERSION})")]
    Newer(u32),
    #[error("the configuration has too many profiles or rules")]
    TooMany,
    #[error("the file is damaged: {0}")]
    Damaged(String),
}

/// The saved form: an envelope that names the format and version around the configuration.
#[derive(Serialize, Deserialize)]
struct Envelope {
    format: String,
    version: u32,
    /// The app version that wrote the file, for bug reports.
    #[serde(default)]
    saved_by: String,
    document: serde_json::Value,
}

/// The configuration as file bytes.
pub fn write(document: &Document, saved_by: &str) -> Result<Vec<u8>, FormatError> {
    let document = serde_json::to_value(document).map_err(|error| FormatError::Damaged(error.to_string()))?;
    let envelope = Envelope { format: FORMAT.to_owned(), version: FORMAT_VERSION, saved_by: saved_by.to_owned(), document };
    let bytes = serde_json::to_vec_pretty(&envelope).map_err(|error| FormatError::Damaged(error.to_string()))?;
    if bytes.len() > MAX_FILE_BYTES { Err(FormatError::TooLarge) } else { Ok(bytes) }
}

/// Reads file bytes. Every limit is checked before the data is trusted, and what can be repaired
/// (ids, names, a missing active profile) is repaired.
pub fn read(bytes: &[u8]) -> Result<Document, FormatError> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(FormatError::TooLarge);
    }
    // Windows editors and PowerShell like to put a byte order mark in front of UTF-8 text.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| FormatError::WrongFormat)?;
    if envelope.format != FORMAT {
        return Err(FormatError::WrongFormat);
    }
    if envelope.version > FORMAT_VERSION {
        return Err(FormatError::Newer(envelope.version));
    }
    let mut document: Document = serde_json::from_value(envelope.document).map_err(|error| FormatError::Damaged(error.to_string()))?;
    if document.profiles.len() > MAX_PROFILES || document.profiles.iter().any(|profile| profile.rules.len() > MAX_RULES) {
        return Err(FormatError::TooMany);
    }
    repair(&mut document);
    Ok(document)
}

fn repair(document: &mut Document) {
    if document.profiles.is_empty() {
        document.profiles.push(Profile { id: ProfileId(1), name: DEFAULT_PROFILE_NAME.to_owned(), rules: Vec::new() });
    }
    renumber_if_too_high(document);
    // Ids must be unique: a file edited by hand may repeat one. Hand out new ones past the highest.
    let highest = document.profiles.iter().flat_map(|profile| std::iter::once(profile.id.0).chain(profile.rules.iter().map(|rule| rule.id.0))).max();
    document.next_id = document.next_id.max(highest.unwrap_or(0).saturating_add(1));
    let mut seen = std::collections::HashSet::new();
    let mut next = document.next_id;
    let mut fresh = || {
        let id = next;
        next = next.saturating_add(1);
        id
    };
    let active_before = document.active;
    let mut active_found = false;
    for profile in &mut document.profiles {
        let was_active = profile.id == active_before && !active_found;
        if !seen.insert(profile.id.0) {
            profile.id = ProfileId(fresh());
            seen.insert(profile.id.0);
        }
        if was_active {
            document.active = profile.id;
            active_found = true;
        }
        profile.name = clean_name(&profile.name).unwrap_or_else(|_| DEFAULT_PROFILE_NAME.to_owned());
        profile.rules.retain(|rule| !rule.target.trim().is_empty() && rule.target.chars().count() <= MAX_TARGET_CHARS);
        for rule in &mut profile.rules {
            if !seen.insert(rule.id.0) {
                rule.id = RuleId(fresh());
                seen.insert(rule.id.0);
            }
            rule.target = rule.target.trim().to_owned();
            rule.name = clean_name(&rule.name).unwrap_or_else(|_| default_name(rule.kind, &rule.target));
        }
    }
    document.next_id = next;
    if !active_found {
        document.active = document.profiles.first().map_or(ProfileId(1), |profile| profile.id);
    }
    if let TunnelChoice::Adapter(name) = &document.settings.tunnel
        && (name.trim().is_empty() || name.chars().count() > MAX_NAME_CHARS * 4)
    {
        document.settings.tunnel = TunnelChoice::Auto;
    }
}

/// Gives every profile and rule a new id, counted from 1, when the file's ids leave no room to
/// count on from. The active profile stays the active one.
fn renumber_if_too_high(document: &mut Document) {
    let ids = |profile: &Profile| std::iter::once(profile.id.0).chain(profile.rules.iter().map(|rule| rule.id.0)).max().unwrap_or(0);
    if document.next_id <= MAX_ID && document.profiles.iter().all(|profile| ids(profile) <= MAX_ID) {
        return;
    }
    let active = document.profiles.iter().position(|profile| profile.id == document.active);
    let mut next = 1;
    let mut fresh = || {
        next += 1;
        next - 1
    };
    for profile in &mut document.profiles {
        profile.id = ProfileId(fresh());
        for rule in &mut profile.rules {
            rule.id = RuleId(fresh());
        }
    }
    document.next_id = fresh();
    if let Some(profile) = active.and_then(|index| document.profiles.get(index)) {
        document.active = profile.id;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Document {
        let mut document = Document::default();
        let games = document.add_profile("Games").unwrap();
        document.add_rule(document.active, RuleKind::Exe, r"C:\Program Files\Mozilla Firefox\firefox.exe", "").unwrap();
        document.add_rule(games, RuleKind::Folder, r"D:\Steam\", "Steam library").unwrap();
        document.add_rule(games, RuleKind::StoreApp, "4DF9E0F8.Netflix_mcm4njqhnhss8", "").unwrap();
        document
    }

    #[test]
    fn a_saved_configuration_reads_back_equal() {
        let document = sample();
        let bytes = write(&document, "test").unwrap();
        assert_eq!(read(&bytes).unwrap(), document);
    }

    #[test]
    fn default_names_come_from_the_target() {
        let document = sample();
        let names: Vec<&str> = document.profiles.iter().flat_map(|profile| &profile.rules).map(|rule| rule.name.as_str()).collect();
        assert_eq!(names, ["firefox", "Steam library", "4DF9E0F8.Netflix"]);
    }

    #[test]
    fn the_same_target_is_refused_whatever_its_case_or_trailing_separator() {
        let mut document = sample();
        let active = document.active;
        let again = document.add_rule(active, RuleKind::Exe, r"c:\program files\mozilla firefox\FIREFOX.EXE", "x");
        assert!(matches!(again, Err(ModelError::Duplicate(_))));
        // The same path as another kind, or in another profile, is a different rule.
        assert!(document.add_rule(active, RuleKind::Folder, r"C:\Program Files\Mozilla Firefox\firefox.exe", "").is_ok());
        let games = document.profiles[1].id;
        assert!(matches!(document.add_rule(games, RuleKind::Folder, "D:/Steam", ""), Err(ModelError::Duplicate(_))));
    }

    #[test]
    fn a_path_that_depends_on_the_current_directory_is_refused() {
        let mut document = Document::default();
        let active = document.active;
        for target in ["game.exe", r".\game.exe", ".", "C:", "C:game.exe", r"\Games\game.exe"] {
            for kind in [RuleKind::Exe, RuleKind::Folder] {
                assert_eq!(document.add_rule(active, kind, target, ""), Err(ModelError::IncompletePath), "{target}");
            }
        }
        for target in [r"C:\", "D:/Games", r"\\server\share\games"] {
            assert!(document.add_rule(active, RuleKind::Folder, target, "").is_ok(), "{target}");
        }
    }

    #[test]
    fn only_enabled_rules_of_the_active_profile_are_effective_and_the_switch_turns_all_off() {
        let mut document = sample();
        let games = document.profiles[1].id;
        assert_eq!(document.effective_rules().len(), 1);
        document.activate(games).unwrap();
        assert_eq!(document.effective_rules().len(), 2);
        let paused = document.profiles[1].rules[0].id;
        document.set_rule_enabled(paused, false).unwrap();
        assert_eq!(document.effective_rules().len(), 1);
        document.enabled = false;
        assert!(document.effective_rules().is_empty());
    }

    #[test]
    fn removing_the_active_profile_activates_a_neighbour_and_the_last_one_stays() {
        let mut document = sample();
        let (first, games) = (document.profiles[0].id, document.profiles[1].id);
        document.activate(games).unwrap();
        document.remove_profile(games).unwrap();
        assert_eq!(document.active, first);
        assert_eq!(document.remove_profile(first), Err(ModelError::LastProfile));
    }

    #[test]
    fn a_duplicated_profile_gets_rules_with_ids_of_their_own() {
        let mut document = sample();
        let games = document.profiles[1].id;
        let copy = document.duplicate_profile(games, "Games 2").unwrap();
        let original: Vec<u64> = document.profile(games).unwrap().rules.iter().map(|rule| rule.id.0).collect();
        let copied: Vec<u64> = document.profile(copy).unwrap().rules.iter().map(|rule| rule.id.0).collect();
        assert_eq!(original.len(), copied.len());
        assert!(copied.iter().all(|id| !original.contains(id)));
    }

    #[test]
    fn a_file_whose_ids_leave_no_room_gets_new_ones_and_keeps_its_active_profile() {
        let odd = format!(
            "{{\"format\":\"{FORMAT}\",\"version\":1,\"document\":{{\"enabled\":true,\"active\":{max},\"next_id\":{max},\"profiles\":[\
             {{\"id\":1,\"name\":\"A\",\"rules\":[]}},{{\"id\":{max},\"name\":\"B\",\"rules\":[]}}]}}}}",
            max = u64::MAX
        );
        let mut document = read(odd.as_bytes()).unwrap();
        assert_eq!(document.active_profile().name, "B");
        let first = document.add_rule(document.active, RuleKind::Exe, r"C:\a.exe", "").unwrap();
        let second = document.add_rule(document.active, RuleKind::Exe, r"C:\b.exe", "").unwrap();
        assert_ne!(first, second, "removing one rule would remove the other");
    }

    #[test]
    fn a_byte_order_mark_does_not_make_a_file_unreadable() {
        let mut bytes = b"\xef\xbb\xbf".to_vec();
        bytes.extend(write(&sample(), "test").unwrap());
        assert_eq!(read(&bytes).unwrap(), sample());
    }

    #[test]
    fn hostile_files_are_refused_or_repaired_without_panicking() {
        for bytes in [&b""[..], b"{", b"[]", b"{\"format\":\"other\",\"version\":1,\"document\":{}}", b"\xff\xfe\x00"] {
            assert!(read(bytes).is_err());
        }
        let newer = format!("{{\"format\":\"{FORMAT}\",\"version\":{},\"document\":{{}}}}", FORMAT_VERSION + 1);
        assert!(matches!(read(newer.as_bytes()), Err(FormatError::Newer(_))));
        // No profiles, a dangling active id, repeated ids, an empty target and a stale id counter:
        // all repaired, none trusted.
        let odd = format!(
            "{{\"format\":\"{FORMAT}\",\"version\":1,\"document\":{{\"enabled\":true,\"active\":99,\"next_id\":1,\"profiles\":[\
             {{\"id\":5,\"name\":\"\",\"rules\":[{{\"id\":5,\"kind\":\"exe\",\"target\":\"C:\\\\a.exe\",\"name\":\"\",\"enabled\":true}},\
             {{\"id\":6,\"kind\":\"exe\",\"target\":\"  \",\"name\":\"gone\",\"enabled\":true}}]}},\
             {{\"id\":5,\"name\":\"Twin\",\"rules\":[]}}]}}}}"
        );
        let mut document = read(odd.as_bytes()).unwrap();
        assert_eq!(document.profiles.len(), 2);
        assert_ne!(document.profiles[0].id, document.profiles[1].id);
        assert_eq!(document.active, document.profiles[0].id);
        assert_eq!(document.profiles[0].rules.len(), 1);
        assert_eq!(document.profiles[0].rules[0].name, "a");
        let used: Vec<u64> = vec![document.profiles[0].id.0, document.profiles[1].id.0, document.profiles[0].rules[0].id.0];
        let new_profile = document.add_profile("New").unwrap();
        assert!(!used.contains(&new_profile.0));
        let empty =
            format!("{{\"format\":\"{FORMAT}\",\"version\":1,\"document\":{{\"enabled\":false,\"active\":1,\"next_id\":0,\"profiles\":[]}}}}");
        assert_eq!(read(empty.as_bytes()).unwrap().profiles.len(), 1);
    }
}
