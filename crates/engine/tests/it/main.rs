//! The engine's one integration binary. Add a module per area as the engine grows.

use goosesplit_engine::{CommandError, Session, catalog, commands};
use serde_json::{Value, json};

fn add(session: &mut Session, target: &str) -> u64 {
    session.execute(commands::RULE_ADD, &json!({ "kind": "exe", "target": target })).unwrap()["id"].as_u64().unwrap()
}

fn effective(session: &Session) -> Vec<String> {
    session.document().effective_rules().iter().map(|rule| rule.target.clone()).collect()
}

#[test]
fn a_command_without_an_id_acts_on_the_selection_and_the_selection_never_dangles() {
    let mut session = Session::default();
    let first = add(&mut session, r"C:\a\first.exe");
    let second = add(&mut session, r"C:\a\second.exe");
    // Adding selects what was added.
    assert_eq!(session.selected().map(|id| id.0), Some(second));

    session.execute(commands::RULE_REMOVE, &Value::Null).unwrap();
    assert_eq!(effective(&session), [r"C:\a\first.exe"]);
    assert_eq!(session.selected(), None);
    // With nothing selected the command says why it cannot run, and changes nothing.
    assert!(matches!(session.execute(commands::RULE_REMOVE, &Value::Null), Err(CommandError::Disabled { .. })));

    // Selecting leaves no undo step: undo takes back the removal, not the selection.
    session.execute(commands::RULE_SELECT, &json!({ "id": first })).unwrap();
    session.execute(commands::UNDO, &Value::Null).unwrap();
    assert_eq!(effective(&session).len(), 2);
    assert_eq!(session.selected().map(|id| id.0), Some(first));
}

#[test]
fn a_script_that_names_a_rule_needs_no_selection() {
    let mut session = Session::default();
    let first = add(&mut session, r"C:\first.exe");
    let second = add(&mut session, r"C:\second.exe");
    session.execute(commands::RULE_SELECT, &Value::Null).unwrap();
    assert_eq!(session.selected(), None);
    // Without an id the commands are disabled; with one they run.
    assert!(matches!(session.execute(commands::RULE_SET_ENABLED, &Value::Null), Err(CommandError::Disabled { .. })));
    session.execute(commands::RULE_SET_ENABLED, &json!({ "id": first, "enabled": false })).unwrap();
    session.execute(commands::RULE_REMOVE, &json!({ "id": second })).unwrap();
    assert!(effective(&session).is_empty());
    assert_eq!(session.document().active_profile().rules.len(), 1);
    // A wrong id is an error of its own, not "disabled".
    assert!(matches!(session.execute(commands::RULE_REMOVE, &json!({ "id": 999 })), Err(CommandError::Model(_))));
}

#[test]
fn pausing_a_rule_and_the_main_switch_change_what_is_effective_and_undo_restores_it() {
    let mut session = Session::default();
    add(&mut session, r"C:\a\one.exe");
    let two = add(&mut session, r"C:\a\two.exe");
    // No parameters: the selected rule is toggled.
    session.execute(commands::RULE_SET_ENABLED, &Value::Null).unwrap();
    assert_eq!(effective(&session), [r"C:\a\one.exe"]);
    session.execute(commands::RULE_SET_ENABLED, &json!({ "id": two, "enabled": true })).unwrap();
    assert_eq!(effective(&session).len(), 2);

    session.execute(commands::SPLIT_SET_ENABLED, &Value::Null).unwrap();
    assert!(effective(&session).is_empty());
    session.execute(commands::UNDO, &Value::Null).unwrap();
    assert_eq!(effective(&session).len(), 2);
}

#[test]
fn switching_profile_switches_the_rules_and_drops_a_selection_from_the_other_profile() {
    let mut session = Session::default();
    let home = session.document().active.0;
    add(&mut session, r"C:\a\browser.exe");
    // A new profile becomes the active one and starts empty.
    let games = session.execute(commands::PROFILE_ADD, &json!({ "name": "Games" })).unwrap()["id"].as_u64().unwrap();
    assert_eq!(session.document().active.0, games);
    assert!(effective(&session).is_empty());
    assert_eq!(session.selected(), None);
    add(&mut session, r"D:\games\game.exe");

    session.execute(commands::PROFILE_ACTIVATE, &json!({ "id": home })).unwrap();
    assert_eq!(effective(&session), [r"C:\a\browser.exe"]);
    assert_eq!(session.selected(), None);

    // Removing the active profile leaves the other one active; the last one cannot go.
    session.execute(commands::PROFILE_REMOVE, &Value::Null).unwrap();
    assert_eq!(session.document().active.0, games);
    assert!(matches!(session.execute(commands::PROFILE_REMOVE, &Value::Null), Err(CommandError::Disabled { .. })));
    session.execute(commands::UNDO, &Value::Null).unwrap();
    assert_eq!(session.document().profiles.len(), 2);
}

#[test]
fn new_and_duplicated_profiles_get_names_that_are_not_taken() {
    let mut session = Session::default();
    for _ in 0..3 {
        session.execute(commands::PROFILE_ADD, &Value::Null).unwrap();
    }
    session.execute(commands::PROFILE_DUPLICATE, &Value::Null).unwrap();
    let mut names: Vec<String> = session.document().profiles.iter().map(|profile| profile.name.to_lowercase()).collect();
    let count = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), count);
}

#[test]
fn a_new_change_after_undo_drops_the_redo_branch() {
    let mut session = Session::default();
    add(&mut session, r"C:\a\one.exe");
    session.execute(commands::UNDO, &Value::Null).unwrap();
    assert!(session.enabled(commands::REDO));
    add(&mut session, r"C:\a\two.exe");
    assert!(!session.enabled(commands::REDO));
}

#[test]
fn a_failed_command_leaves_the_configuration_and_the_history_alone() {
    let mut session = Session::default();
    add(&mut session, r"C:\a\only.exe");
    let before = session.document().clone();
    let revision = session.revision();
    assert!(session.execute(commands::RULE_RENAME, &json!({ "id": 999, "name": "x" })).is_err());
    // The same program twice is refused.
    assert!(session.execute(commands::RULE_ADD, &json!({ "kind": "exe", "target": r"c:\A\ONLY.exe" })).is_err());
    assert!(session.execute(commands::RULE_ADD, &json!({ "kind": "socket", "target": "x" })).is_err());
    assert_eq!(session.document(), &before);
    assert_eq!(session.revision(), revision);
}

#[test]
fn an_exported_configuration_imports_as_one_undo_step() {
    let mut source = Session::default();
    add(&mut source, r"C:\a\exported.exe");
    source.execute(commands::PROFILE_ADD, &json!({ "name": "Second", "activate": false })).unwrap();
    let text = source.execute(commands::CONFIG_EXPORT, &Value::Null).unwrap()["text"].as_str().unwrap().to_owned();

    let mut session = Session::default();
    add(&mut session, r"C:\a\mine.exe");
    let mine = session.document().clone();
    session.execute(commands::CONFIG_IMPORT, &json!({ "text": text })).unwrap();
    assert_eq!(session.document(), source.document());
    session.execute(commands::UNDO, &Value::Null).unwrap();
    assert_eq!(session.document(), &mine);
    // Text that is not a configuration changes nothing.
    assert!(matches!(session.execute(commands::CONFIG_IMPORT, &json!({ "text": "{}" })), Err(CommandError::Import(_))));
    assert_eq!(session.document(), &mine);
}

#[test]
fn every_catalog_command_survives_hostile_parameters() {
    // The sweep: no command may panic on parameters a script got wrong. A crash fix adds its
    // input here.
    let hostile = [
        Value::Null,
        json!({}),
        json!([]),
        json!("../../x"),
        json!({ "id": u64::MAX, "enabled": "yes", "name": "\u{0}", "kind": null, "target": 7, "adapter": [] }),
        json!({ "id": -1, "enabled": 1, "name": 7, "kind": "exe", "target": "", "profile": "x", "text": "\u{0}", "activate": "no" }),
        json!({ "kind": "folder", "target": "x".repeat(40_000), "name": "y".repeat(10_000), "adapter": "z".repeat(10_000) }),
    ];
    let mut session = Session::default();
    add(&mut session, r"C:\a\target.exe");
    for spec in catalog() {
        for params in &hostile {
            let _ = session.execute(spec.id, params);
            // A name the command does not know is refused before its value is looked at: pass the
            // values under the names it does know, too.
            if let Value::Object(all) = params {
                let known = all.iter().filter(|(name, _)| spec.keys.contains(&name.as_str()));
                let _ = session.execute(spec.id, &known.map(|(name, value)| (name.clone(), value.clone())).collect());
            }
        }
    }
    assert_eq!(session.execute("no.such.command", &Value::Null), Err(CommandError::Unknown("no.such.command".to_owned())));
    // Whatever the sweep did, the configuration is still one that saves and loads.
    let bytes = session.save().unwrap();
    assert_eq!(Session::load(&bytes).unwrap().document(), session.document());
}

#[test]
fn wrong_parameters_are_refused_instead_of_running_the_command_with_its_defaults() {
    let mut session = Session::default();
    let rule = add(&mut session, r"C:\a\only.exe");
    session.execute(commands::PROFILE_ADD, &json!({ "activate": false })).unwrap();
    let before = session.document().clone();
    for params in [json!(false), json!([3]), json!("id")] {
        assert!(matches!(session.execute(commands::SPLIT_SET_ENABLED, &params), Err(CommandError::NotAnObject { .. })), "{params}");
    }
    // `rule.add` calls it `profile`, `profile.remove` calls it `id`.
    for (id, params) in [(commands::PROFILE_REMOVE, json!({ "profile": 3 })), (commands::SPLIT_SET_ENABLED, json!({ "enable": false }))] {
        assert!(matches!(session.execute(id, &params), Err(CommandError::UnknownParam { .. })), "{id}");
    }
    for (id, params) in [
        (commands::PROFILE_REMOVE, json!({ "id": null })),
        (commands::RULE_SELECT, json!({ "id": rule.to_string() })),
        (commands::PROFILE_ADD, json!({ "name": 7 })),
        (commands::PROFILE_DUPLICATE, json!({ "name": 7 })),
        (commands::RULE_ADD, json!({ "kind": "exe", "target": r"C:\b.exe", "name": 7 })),
    ] {
        assert!(matches!(session.execute(id, &params), Err(CommandError::BadParam { .. })), "{id}");
    }
    assert_eq!(session.document(), &before);
    assert_eq!(session.selected().map(|id| id.0), Some(rule));
    // A wrong name is reported as such, also where the command could not run anyway.
    session.execute(commands::RULE_SELECT, &json!({ "id": null })).unwrap();
    assert_eq!(session.selected(), None);
    assert!(matches!(session.execute(commands::RULE_REMOVE, &json!({ "rule": rule })), Err(CommandError::UnknownParam { .. })));
}

#[test]
fn the_described_parameters_are_the_accepted_ones() {
    for spec in catalog() {
        let list = spec.params.trim_start_matches('{').split('}').next().unwrap();
        let described: Vec<&str> =
            list.split(',').map(|part| part.split(['?', ':']).next().unwrap().trim()).filter(|name| !name.is_empty()).collect();
        assert_eq!(described, spec.keys, "{}", spec.id);
    }
}

#[test]
fn saving_keeps_the_configuration_and_only_mark_saved_clears_dirty() {
    let mut session = Session::default();
    add(&mut session, r"C:\a\kept.exe");
    assert!(session.is_dirty());
    let bytes = session.save().unwrap();
    assert!(session.is_dirty());
    session.mark_saved();
    assert!(!session.is_dirty());
    assert_eq!(Session::load(&bytes).unwrap().document(), session.document());
}

#[test]
fn a_rule_of_another_profile_can_be_renamed_by_id_while_the_active_profile_is_empty() {
    // Found by review: "there are no rules" looked at the active profile only.
    let mut session = Session::default();
    let id = add(&mut session, r"C:\first.exe");
    session.execute(commands::PROFILE_ADD, &Value::Null).unwrap();
    assert!(session.document().active_profile().rules.is_empty());
    session.execute(commands::RULE_RENAME, &json!({ "id": id, "name": "First" })).unwrap();
    assert_eq!(session.document().rule(goosesplit_core::RuleId(id)).unwrap().name, "First");
}
