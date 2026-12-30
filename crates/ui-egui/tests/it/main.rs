//! The shell's one integration binary: the app driven headlessly through its accessibility tree,
//! the way a user (or a screen reader) reaches it. No driver is touched, and no file but the
//! temporary configurations of the tests about saving.

use std::sync::{Arc, Mutex};

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{By, Queryable as _};
use goosesplit_engine::commands;
use goosesplit_splitdrv::{DriverState, Status};
use goosesplit_ui_egui::backend::Backend;
use goosesplit_ui_egui::controller::Controller;
use goosesplit_ui_egui::dialogs::Dialog;
use goosesplit_ui_egui::{App, UiState};
use serde_json::json;

fn harness() -> Harness<'static, App> {
    let app = App::headless(UiState::default());
    // The same setup the desktop binary does before the first frame: the font families the theme names.
    let mut harness = Harness::builder()
        .with_context_setup(|ctx| goosesplit_ui_egui::theme::install_fonts(ctx, Default::default()))
        .with_size(egui::vec2(1180.0, 720.0))
        .build_ui_state(
            |ui, app: &mut App| {
                app.step(&ui.ctx().clone());
                app.draw(ui);
            },
            app,
        );
    harness.run();
    harness
}

fn rules(harness: &Harness<'_, App>) -> Vec<(String, bool)> {
    let controller = App::lock(&harness.state().controller);
    controller.session.document().active_profile().rules.iter().map(|rule| (rule.name.clone(), rule.enabled)).collect()
}

#[test]
fn a_rule_row_pauses_and_removes_its_rule_through_the_engine_and_undo_brings_it_back() {
    let mut harness = harness();
    harness.state_mut().run(commands::RULE_ADD, json!({ "kind": "exe", "target": r"C:\apps\browser.exe", "name": "Browser" }));
    harness.state_mut().run(commands::RULE_ADD, json!({ "kind": "folder", "target": r"D:\games", "name": "Games" }));
    harness.run();

    // The row's switch pauses only its own rule.
    harness.get_by_label("Pause Games").click();
    harness.run();
    assert_eq!(rules(&harness), [("Browser".to_owned(), true), ("Games".to_owned(), false)]);
    // The switch now offers the opposite.
    harness.get_by_label("Resume Games");

    // A row shows its remove button once it is selected (or pointed at).
    harness.get_by_label("Browser").click();
    harness.run();
    harness.get_by_label("Remove Browser").click();
    harness.run();
    assert_eq!(rules(&harness), [("Games".to_owned(), false)]);
    harness.state_mut().run(commands::UNDO, serde_json::Value::Null);
    harness.run();
    assert_eq!(rules(&harness).len(), 2);
}

#[test]
fn the_main_switch_turns_every_rule_off_without_changing_the_rules() {
    let mut harness = harness();
    harness.state_mut().run(commands::RULE_ADD, json!({ "kind": "exe", "target": r"C:\apps\browser.exe" }));
    harness.run();
    let effective = |harness: &Harness<'_, App>| App::lock(&harness.state().controller).session.document().effective_rules().len();
    assert_eq!(effective(&harness), 1);
    harness.get(egui_kittest::kittest::By::new().role(egui::accesskit::Role::Switch).label("Split tunneling")).click();
    harness.run();
    assert_eq!(effective(&harness), 0);
    assert_eq!(rules(&harness).len(), 1);
}

#[test]
fn an_empty_profile_offers_to_add_a_running_app_and_the_dialog_adds_the_picked_one() {
    let mut harness = harness();
    harness.get_by_label("Add a running app…").click();
    harness.run();
    assert!(matches!(harness.state().dialog, Some(Dialog::AddRunning { .. })));
    // The list arrives from the backend later; here it is put in place by hand.
    {
        let mut controller = App::lock(&harness.state().controller);
        controller.live.running_apps = goosesplit_ui_egui::backend::Loadable::Ready(Arc::new([goosesplit_winsys::apps::RunningApp {
            pid: 7,
            exe: r"C:\apps\player.exe".into(),
            name: "Player".to_owned(),
            window_title: Some("Player".to_owned()),
            has_window: true,
            instances: 1,
        }]));
    }
    harness.run();
    harness.get_by_label("Player").click();
    harness.run();
    harness.get_by_label("Add").click();
    harness.run();
    assert!(harness.state().dialog.is_none());
    assert_eq!(rules(&harness), [("Player".to_owned(), true)]);
}

#[test]
fn a_missing_driver_is_announced_with_the_way_to_fix_it() {
    let mut harness = harness();
    App::lock(&harness.state().controller).live.status = Status { elevated: true, driver: DriverState::NotInstalled, ..Status::default() };
    harness.run();
    harness.get_by_label("Install driver");
    // With the driver ready and no VPN there is nothing to fix, only something to know.
    App::lock(&harness.state().controller).live.status = Status { elevated: true, driver: DriverState::Ready, ..Status::default() };
    harness.run();
    assert!(harness.query_by_label("Install driver").is_none());
    harness.get_by_label_contains("No VPN connection found");
}

fn release(version: &str) -> goosesplit_winsys::update::Release {
    let version = goosesplit_winsys::update::Version::parse(version).unwrap();
    let asset = |name: String| goosesplit_winsys::update::Asset { url: format!("https://github.com/x/{name}"), name, size: 1 };
    goosesplit_winsys::update::Release {
        version,
        page: goosesplit_winsys::update::RELEASES_PAGE.to_owned(),
        notes: String::new(),
        installer: asset(goosesplit_winsys::update::installer_name(version)),
        sums: asset("SHA256SUMS.txt".to_owned()),
    }
}

#[test]
fn a_new_version_is_offered_once_and_a_portable_copy_only_offers_the_download() {
    use goosesplit_ui_egui::backend::UpdateState;
    let mut harness = harness();
    App::lock(&harness.state().controller).live.status = Status { elevated: true, driver: DriverState::Ready, ..Status::default() };
    App::lock(&harness.state().controller).live.update = UpdateState::Available(release("99.0.0"));
    harness.run();
    // This copy was not installed with the MSI (the test runs from the build folder).
    assert!(harness.query_by_label("Install").is_none());
    harness.get_by_label_contains("cannot update itself");
    harness.get_by_label("Download");

    // Installed: it offers to install. "Not now" puts the banner away for that version only.
    App::lock(&harness.state().controller).live.installed_folder = Some(r"C:\Program Files\GooseSplit".into());
    harness.run();
    harness.get_by_label("Install");
    harness.get_by_label("Not now").click();
    harness.run();
    assert!(harness.query_by_label("Install").is_none());
    harness.get_by_label_contains("No VPN connection found");
    App::lock(&harness.state().controller).live.update = UpdateState::Available(release("99.0.1"));
    harness.run();
    harness.get_by_label("Install");
}

#[test]
fn caption_buttons_are_named_for_assistive_technology() {
    if !goosesplit_ui_egui::window::draws_caption_buttons() {
        return;
    }
    let harness = harness();
    for label in ["Minimize", "Maximize", "Close"] {
        harness.get_by_label(label);
    }
}

#[test]
fn like_windows_follows_windows_while_the_app_runs_and_the_title_bar_steps_through_the_appearances() {
    use goosesplit_ui_egui::theme::{Mode, Tokens};
    let mut harness = harness();
    let mode = |harness: &Harness<'_, App>| Tokens::get(&harness.ctx).mode;
    // Windows switches its app mode while the window is open.
    harness.input_mut().system_theme = Some(egui::Theme::Light);
    harness.run();
    assert_eq!(mode(&harness), Mode::Light);
    harness.input_mut().system_theme = Some(egui::Theme::Dark);
    harness.run();
    assert_eq!(mode(&harness), Mode::Dark);

    // The title bar's button: like Windows, light, dark, like Windows again.
    harness.get_by_label("Appearance: like Windows. Click for light").click();
    harness.run();
    assert_eq!(mode(&harness), Mode::Light, "a chosen look wins over Windows' mode");
    harness.get_by_label("Appearance: light. Click for dark").click();
    harness.run();
    harness.get_by_label("Appearance: dark. Click to follow Windows").click();
    harness.run();
    harness.input_mut().system_theme = Some(egui::Theme::Light);
    harness.run();
    assert_eq!(mode(&harness), Mode::Light);
}

#[test]
fn a_rename_is_kept_when_the_field_is_left_by_switching_tabs_and_a_later_escape_leaves_it_alone() {
    // Found by review: the typing run ended only on `lost_focus`, which a field that is no
    // longer drawn never reports. The run stayed open: nothing was saved, and the next Escape
    // anywhere took the new name back.
    let mut harness = harness();
    let id =
        harness.state_mut().run(commands::RULE_ADD, json!({ "kind": "exe", "target": r"C:\apps\browser.exe", "name": "Browser" })).unwrap()["id"]
            .clone();
    harness.state_mut().run(commands::RULE_SELECT, json!({ "id": id }));
    harness.run();
    let field = By::new().role(egui::accesskit::Role::TextInput).label("Name");
    harness.get(field.clone()).focus();
    harness.run();
    harness.get(field).type_text(" beta");
    harness.run();
    harness.get_by_label("Firewall").click();
    harness.run();
    harness.run();
    let renamed = vec![("Browser beta".to_owned(), true)];
    assert_eq!(rules(&harness), renamed);
    assert!(App::lock(&harness.state().controller).typing.is_none(), "the typing run is still open");
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert_eq!(rules(&harness), renamed, "Escape took the rename back");
    // One undo step takes the whole run back.
    harness.state_mut().run(commands::UNDO, serde_json::Value::Null);
    assert_eq!(rules(&harness), [("Browser".to_owned(), true)]);
}

/// A configuration file of a test's own, removed with it.
struct Config(std::path::PathBuf);

impl Config {
    fn new(test: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("goosesplit-ui-test-{}-{test}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        Self(folder.join("config.gsplit"))
    }

    /// Gives `harness` a controller over this file, as if the app had just been started.
    fn open(&self, harness: &mut Harness<'_, App>) {
        harness.state_mut().controller = Arc::new(Mutex::new(Controller::open(self.0.clone(), Backend::headless())));
    }

    fn saved(&self) -> goosesplit_core::Document {
        goosesplit_engine::Session::load(&std::fs::read(&self.0).unwrap()).unwrap().document().clone()
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

/// A selected rule "Browser" with the keyboard in its name field.
fn typing_a_name(harness: &mut Harness<'_, App>) {
    let id = harness.state_mut().run(commands::RULE_ADD, json!({ "kind": "exe", "target": r"C:\apps\browser.exe", "name": "Browser" })).unwrap();
    harness.state_mut().run(commands::RULE_SELECT, json!({ "id": id["id"] }));
    harness.run();
    harness.get(name_field()).focus();
    harness.run();
}

fn name_field() -> By<'static> {
    By::new().role(Role::TextInput).label("Name")
}

#[test]
fn switching_off_while_a_name_is_typed_takes_effect_at_once_and_escape_does_not_switch_on_again() {
    // Found by review: the switch joined the open typing run. The driver was not told, nothing
    // was saved, and Escape turned split tunneling back on.
    let config = Config::new("switch");
    let mut harness = harness();
    config.open(&mut harness);
    typing_a_name(&mut harness);
    harness.get(name_field()).type_text(" beta");
    harness.run();
    // The way the notification-area menu does it: the field keeps its focus.
    App::lock(&harness.state().controller).toggle_enabled();
    let saved = config.saved();
    assert!(!saved.enabled);
    assert_eq!(saved.active_profile().rules[0].name, "Browser beta");
    harness.run();
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert!(!App::lock(&harness.state().controller).enabled());
    assert!(!config.saved().enabled);
}

#[test]
fn quitting_while_a_name_is_typed_saves_it() {
    let config = Config::new("quit");
    let mut harness = harness();
    config.open(&mut harness);
    typing_a_name(&mut harness);
    harness.get(name_field()).type_text(" beta");
    harness.run();
    App::lock(&harness.state().controller).shutdown();
    assert_eq!(config.saved().active_profile().rules[0].name, "Browser beta");
}

#[test]
fn undo_while_a_name_is_typed_takes_back_the_typing_and_the_field_shows_it() {
    let mut harness = harness();
    typing_a_name(&mut harness);
    harness.get(name_field()).type_text(" beta");
    harness.run();
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    harness.run();
    assert_eq!(rules(&harness), [("Browser".to_owned(), true)]);
    assert_eq!(harness.get(name_field()).value().as_deref(), Some("Browser"));
    // Typing goes on from there, as a step of its own.
    harness.get(name_field()).type_text("!");
    harness.run();
    assert_eq!(rules(&harness), [("Browser!".to_owned(), true)]);
}

#[test]
fn a_configuration_that_cannot_be_opened_is_not_overwritten_and_loads_once_it_can() {
    use std::os::windows::fs::OpenOptionsExt as _;
    // Found by review: a file held by another program counted as an empty configuration, and the
    // next change wrote that over the user's rules.
    let config = Config::new("locked");
    let mut harness = harness();
    config.open(&mut harness);
    harness.state_mut().run(commands::RULE_ADD, json!({ "kind": "folder", "target": r"D:\games", "name": "Games" }));

    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&config.0).unwrap();
    let mut controller = Controller::open(config.0.clone(), Backend::headless());
    assert!(controller.session.document().active_profile().rules.is_empty());
    assert!(controller.live.notices.iter().any(|(_, error)| *error), "the user is not told");
    drop(held);
    // The file is free again: the next change is made to what it says, not to the empty session.
    controller.run(commands::RULE_ADD, json!({ "kind": "exe", "target": r"C:\apps\browser.exe" }));
    assert_eq!(config.saved().active_profile().rules[0].name, "Games");
    assert_eq!(controller.session.document().active_profile().rules[0].name, "Games");
    assert_eq!(config.saved().active_profile().rules.len(), 2);
}

#[test]
fn enter_presses_the_focused_button_of_a_dialog_and_not_its_default() {
    let mut harness = harness();
    harness.state_mut().dialog = Some(Dialog::Settings);
    harness.run();
    harness.get_by_label("Check now").focus();
    harness.run();
    harness.key_press(egui::Key::Enter);
    harness.run();
    harness.get_by_label("Check now");
    // With nothing focused it closes the dialog.
    harness.ctx.memory_mut(|memory| memory.stop_text_input());
    if let Some(focused) = harness.ctx.memory(|memory| memory.focused()) {
        harness.ctx.memory_mut(|memory| memory.surrender_focus(focused));
    }
    harness.key_press(egui::Key::Enter);
    harness.run();
    assert!(harness.query_by_label("Check now").is_none());
}

#[test]
fn a_long_profile_name_leaves_room_for_the_toolbar() {
    let mut harness = harness();
    let name = "A very long profile name ".repeat(4);
    harness.state_mut().run(commands::PROFILE_RENAME, json!({ "name": name }));
    harness.run();
    let profile = harness.get_by_role_and_label(Role::Button, name.trim()).rect();
    assert!(profile.width() < 220.0, "{profile:?}");
}

#[test]
fn a_message_raised_while_the_window_is_hidden_is_shown_when_it_is_opened() {
    // Found by review: hidden windows draw frames too, and the toast's five seconds passed unseen.
    use std::sync::atomic::{AtomicBool, Ordering};
    let shown = Arc::new(AtomicBool::new(false));
    let mut harness = harness();
    let answer = shown.clone();
    harness.state_mut().services.window_shown = Some(Box::new(move || answer.load(Ordering::Relaxed)));
    App::lock(&harness.state().controller).live.notices.push(("The update could not be installed.".to_owned(), true));
    harness.run();
    assert!(harness.query_by_label("The update could not be installed.").is_none());
    shown.store(true, Ordering::Relaxed);
    harness.step();
    harness.step();
    harness.get_by_label("The update could not be installed.");
}

#[test]
fn a_start_in_the_notification_area_waits_for_the_icon_unless_the_window_is_opened() {
    // Found by review: at sign-in Explorer's taskbar may not be there yet. Hiding once and giving
    // up left the window minimized for the whole session, and updates never installed.
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    for (opened_by_user, expected_tries) in [(false, 3), (true, 1)] {
        let (tries, minimized) = (Arc::new(AtomicU8::new(0)), Arc::new(AtomicBool::new(false)));
        let mut harness = harness();
        // The harness has drawn the first frames already; the app now behaves as if it had just started.
        let (hide_tries, hide_minimized, is_minimized) = (tries.clone(), minimized.clone(), minimized.clone());
        let app = harness.state_mut();
        app.start_hidden = true;
        app.services.window_minimized = Some(Box::new(move || is_minimized.load(Ordering::Relaxed)));
        app.services.hide = Some(Box::new(move || {
            hide_minimized.store(true, Ordering::Relaxed);
            // The icon is there from the third try on.
            hide_tries.fetch_add(1, Ordering::Relaxed) >= 2
        }));
        harness.step();
        if opened_by_user {
            minimized.store(false, Ordering::Relaxed);
        }
        for _ in 0..5 {
            harness.step();
        }
        assert_eq!(tries.load(Ordering::Relaxed), expected_tries);
        assert!(!harness.state().start_hidden);
    }
}

#[test]
fn delete_removes_the_selected_rule_from_a_focused_row_but_edits_in_the_name_field() {
    let mut harness = harness();
    harness.state_mut().run(commands::RULE_ADD, json!({ "kind": "folder", "target": r"D:\games", "name": "Games" }));
    typing_a_name(&mut harness);
    harness.key_press(egui::Key::Delete);
    harness.run();
    assert_eq!(rules(&harness).len(), 2, "Delete in a text field belongs to the text");

    // By keyboard alone: focus a row, Space selects it, Delete removes it.
    harness.get_by_label("Games").focus();
    harness.run();
    harness.key_press(egui::Key::Space);
    harness.run();
    harness.key_press(egui::Key::Delete);
    harness.run();
    assert_eq!(rules(&harness), [("Browser".to_owned(), true)]);
}

#[test]
fn an_app_that_the_search_no_longer_lists_is_not_added() {
    // Found by review: Enter after a new search added the app clicked before, which was off the list.
    let mut harness = harness();
    let app = |name: &str| goosesplit_winsys::apps::RunningApp {
        pid: 7,
        exe: format!(r"C:\apps\{name}.exe").into(),
        name: name.to_owned(),
        window_title: None,
        has_window: true,
        instances: 1,
    };
    App::lock(&harness.state().controller).live.running_apps = goosesplit_ui_egui::backend::Loadable::Ready(Arc::new([app("Discord"), app("Steam")]));
    harness.state_mut().dialog = Some(Dialog::AddRunning { search: String::new(), picked: None });
    harness.run();
    harness.get_by_label("Discord").click();
    harness.run();
    let search = |harness: &mut Harness<'_, App>, text: &str| {
        let Some(Dialog::AddRunning { search, .. }) = &mut harness.state_mut().dialog else { panic!("the dialog is closed") };
        *search = text.to_owned();
        harness.run();
        harness.key_press(egui::Key::Enter);
        harness.run();
    };
    search(&mut harness, "steam");
    assert!(harness.state().dialog.is_some());
    assert!(rules(&harness).is_empty());
    // The choice is back with the app.
    search(&mut harness, "disc");
    assert_eq!(rules(&harness), [("Discord".to_owned(), true)]);
}

#[test]
fn a_long_rule_problem_wraps_inside_the_side_panel() {
    // Found by review: it ran out of the panel and took the texts below it along.
    let mut harness = harness();
    let id = harness.state_mut().run(commands::RULE_ADD, json!({ "kind": "folder", "target": r"D:\games", "name": "Games" })).unwrap();
    let rule = goosesplit_core::RuleId(id["id"].as_u64().unwrap());
    let problem = "Only part of it is covered: too many files or subfolders. Add its subfolders as rules of their own.";
    let resolved = goosesplit_winsys::resolve::Resolved { rule, exes: Vec::new(), problem: Some(problem.to_owned()), missing: false };
    App::lock(&harness.state().controller).live.set_resolved([Arc::new(resolved)]);
    harness.run();
    let help = harness.get_by_label_contains("Processes started by an excluded program").rect();
    let rects: Vec<egui::Rect> = harness.get_all_by_label(problem).map(|node| node.rect()).collect();
    assert_eq!(rects.len(), 2, "in the list and in the panel");
    for rect in rects.into_iter().chain([help]) {
        assert!(rect.right() <= 1180.0, "{rect:?}");
    }
}
