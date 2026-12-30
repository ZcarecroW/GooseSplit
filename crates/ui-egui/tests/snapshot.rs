//! Renders the window offscreen to PNG files, to look at a change without opening the app.
//!
//! `GOOSESPLIT_SNAPSHOT_DIR=<dir> cargo test -p goosesplit-ui-egui --test snapshot -- --ignored`
//!
//! Add a state here for everything worth seeing: an open dialog, an empty profile, the smallest
//! window. No test compares pictures: a screenshot is for eyes, the accessibility tree is for
//! asserts. The system behind the window is made up here, so the pictures are the same on any
//! machine and need no driver.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use egui_kittest::Harness;
use goosesplit_engine::commands;
use goosesplit_splitdrv::{Adapter, AdapterKind, DriverState, ExcludedProcess, LogLevel, LogLine, Status};
use goosesplit_ui_egui::app::DockTab;
use goosesplit_ui_egui::backend::{FirewallView, Loadable, TestResult, UpdateState};
use goosesplit_ui_egui::dialogs::Dialog;
use goosesplit_ui_egui::theme::Appearance;
use goosesplit_ui_egui::{App, UiState};
use goosesplit_winsys::apps::RunningApp;
use goosesplit_winsys::connections::{Connection, Proto};
use goosesplit_winsys::firewall::{AppReport, Profile, ProfileState, Report, RuleHit};
use goosesplit_winsys::resolve::Resolved;
use goosesplit_winsys::update::{self, Asset, Release, Version};
use serde_json::json;

const FIREFOX: &str = r"C:\Program Files\Mozilla Firefox\firefox.exe";
const STEAM: &str = r"D:\Games\Steam";
const NETFLIX: &str = "4DF9E0F8.Netflix_mcm4njqhnhss8";

fn adapter(name: &str, description: &str, kind: AdapterKind, index: u32, ip: [u8; 4]) -> Adapter {
    let gateway = kind != AdapterKind::Vpn;
    Adapter {
        name: name.to_owned(),
        description: description.to_owned(),
        if_index: index,
        kind,
        ipv4: Some(Ipv4Addr::from(ip)),
        ipv6: None,
        gateway_v4: gateway,
        gateway_v6: false,
        metric_v4: 25,
        windows_vpn: kind == AdapterKind::Vpn,
    }
}

/// A connected VPN with the driver engaged and two excluded apps running.
fn engaged() -> Status {
    let tunnel = adapter("GOOSEVPN", "GOOSEVPN", AdapterKind::Vpn, 31, [10, 8, 0, 2]);
    let internet = adapter("Ethernet", "Intel(R) Ethernet Controller", AdapterKind::Ethernet, 16, [192, 168, 1, 20]);
    let process = |pid: u32, image: &str, inherited: bool| ExcludedProcess { pid, image: PathBuf::from(image), inherited };
    let line = |level, text: &str| LogLine { number: 0, time: SystemTime::now(), level, text: text.to_owned() };
    Status {
        elevated: true,
        driver: DriverState::Engaged,
        adapters: vec![tunnel.clone(), internet.clone()],
        tunnel: Some(tunnel),
        internet: Some(internet),
        configured: 9,
        skipped: Vec::new(),
        excluded: vec![
            process(9120, FIREFOX, false),
            process(9344, FIREFOX, true),
            process(10212, FIREFOX, true),
            process(4408, r"D:\Games\Steam\steam.exe", false),
            process(7716, r"D:\Games\Steam\bin\cef\steamwebhelper.exe", true),
        ],
        log: VecDeque::from([
            line(LogLevel::Info, "VPN connection found: GOOSEVPN (10.8.0.2)"),
            line(LogLevel::Info, "Direct connection: Ethernet (192.168.1.20)"),
            line(LogLevel::Info, "Connected to the split tunnel driver."),
            line(LogLevel::Info, "9 program(s) set to go around the VPN."),
            line(LogLevel::Warning, "The driver's firewall sublayers stay until the next restart."),
            line(LogLevel::Info, r"Going around the VPN: C:\Program Files\Mozilla Firefox\firefox.exe (pid 9120)"),
        ]),
        logged: 6,
        actions_done: 0,
    }
}

/// An app with three rules, the first one selected, and a made-up live system.
fn filled(appearance: Appearance, tab: DockTab) -> App {
    let mut app = App::headless(UiState { appearance, dock_tab: tab, ..UiState::default() });
    let firefox = app.run(commands::RULE_ADD, json!({ "kind": "exe", "target": FIREFOX, "name": "Firefox" })).unwrap()["id"].as_u64().unwrap();
    let steam = app.run(commands::RULE_ADD, json!({ "kind": "folder", "target": STEAM, "name": "Steam library" })).unwrap()["id"].as_u64().unwrap();
    let netflix = app.run(commands::RULE_ADD, json!({ "kind": "storeApp", "target": NETFLIX, "name": "Netflix" })).unwrap()["id"].as_u64().unwrap();
    let teams =
        app.run(commands::RULE_ADD, json!({ "kind": "exe", "target": r"C:\Users\me\AppData\Local\Microsoft\Teams\current\Teams.exe" })).unwrap();
    app.run(commands::RULE_SET_ENABLED, json!({ "id": teams["id"], "enabled": false }));
    app.run(commands::PROFILE_ADD, json!({ "name": "Work", "activate": false }));
    app.run(commands::RULE_SELECT, json!({ "id": firefox }));
    {
        let mut controller = App::lock(&app.controller);
        let live = &mut controller.live;
        live.set_status(engaged());
        let steam_exes = ["steam.exe", r"bin\cef\steamwebhelper.exe", r"steamapps\common\Portal 2\portal2.exe", r"steamapps\common\Dota 2\dota2.exe"];
        let resolved = [
            (firefox, vec![PathBuf::from(FIREFOX)], None),
            (steam, steam_exes.iter().map(|exe| PathBuf::from(format!(r"{STEAM}\{exe}"))).collect(), None),
            (netflix, Vec::new(), Some("The app is not installed.".to_owned())),
        ];
        live.set_resolved(
            resolved
                .into_iter()
                .map(|(rule, exes, problem)| Arc::new(Resolved { rule: goosesplit_core::RuleId(rule), exes, problem, missing: false })),
        );
        let remote = |ip: [u8; 4], port| Some(SocketAddr::from((ip, port)));
        let local = |ip: [u8; 4]| SocketAddr::from((ip, 51234));
        live.connections = vec![
            Connection {
                pid: 9120,
                proto: Proto::Tcp,
                local: local([192, 168, 1, 20]),
                remote: remote([34, 107, 221, 82], 443),
                state: Some("Established"),
            },
            Connection {
                pid: 9344,
                proto: Proto::Tcp,
                local: local([10, 8, 0, 2]),
                remote: remote([151, 101, 1, 140], 443),
                state: Some("Established"),
            },
            Connection {
                pid: 4408,
                proto: Proto::Tcp,
                local: local([192, 168, 1, 20]),
                remote: remote([155, 133, 248, 34], 27021),
                state: Some("Established"),
            },
        ];
        let profiles = [Profile::Domain, Profile::Private, Profile::Public]
            .map(|profile| ProfileState { profile, active: profile == Profile::Public, firewall_enabled: true, outbound_blocked_by_default: true })
            .to_vec();
        let allow = RuleHit {
            name: "Firefox".to_owned(),
            group: "Windows Firewall Control".to_owned(),
            allow: true,
            profiles: vec![Profile::Domain, Profile::Private, Profile::Public],
            all_interface_types: true,
            interface_types: "All".to_owned(),
            restricted: false,
        };
        let apps = vec![
            AppReport { exe: PathBuf::from(FIREFOX), rules: vec![allow] },
            AppReport { exe: PathBuf::from(format!(r"{STEAM}\steam.exe")), rules: Vec::new() },
            AppReport { exe: PathBuf::from(format!(r"{STEAM}\steamapps\common\Portal 2\portal2.exe")), rules: Vec::new() },
        ];
        let view = FirewallView::new(Report { profiles, apps }, Some(Profile::Public), Some("Ethernet".to_owned()));
        live.firewall = Loadable::Ready(Arc::new(view));
        let running = |name: &str, exe: &str, window: bool, instances| RunningApp {
            pid: 1,
            exe: PathBuf::from(exe),
            name: name.to_owned(),
            window_title: window.then(|| name.to_owned()),
            has_window: window,
            instances,
        };
        live.running_apps = Loadable::Ready(Arc::new([
            running("Discord", r"C:\Users\me\AppData\Local\Discord\app-1.0.9219\Discord.exe", true, 6),
            running("Firefox", FIREFOX, true, 11),
            running("Spotify", r"C:\Users\me\AppData\Roaming\Spotify\Spotify.exe", true, 5),
            running("Windows Explorer", r"C:\Windows\explorer.exe", true, 1),
            running("Dropbox", r"C:\Program Files (x86)\Dropbox\Client\Dropbox.exe", false, 3),
            running("Steam Client Service", r"C:\Program Files (x86)\Common Files\Steam\steamservice.exe", false, 1),
        ]));
        live.test =
            Loadable::Ready(TestResult { normal: Ok(Ipv4Addr::new(203, 0, 113, 7).into()), excluded: Ok(Ipv4Addr::new(198, 51, 100, 24).into()) });
        live.autostart = Some(false);
        live.update = UpdateState::UpToDate(SystemTime::now());
        live.installed_folder = Some(PathBuf::from(r"C:\Program Files\GooseSplit"));
    }
    app
}

/// A newer release than this app, as GitHub would describe it.
fn newer_release() -> Release {
    let version = Version { major: 99, minor: 1, patch: 0 };
    let asset =
        |name: String| Asset { url: format!("https://github.com/ZcarecroW/GooseSplit/releases/download/v{version}/{name}"), name, size: 5_000_000 };
    Release {
        version,
        page: update::RELEASES_PAGE.to_owned(),
        notes: String::new(),
        installer: asset(update::installer_name(version)),
        sums: asset("SHA256SUMS.txt".to_owned()),
    }
}

fn render(app: App, size: [f32; 2], path: &std::path::Path) {
    render_scaled(app, size, 1.0, path);
}

/// Renders at a display scaling (`ppp` pixels per point; 1.5 is Windows' 150 %).
fn render_scaled(app: App, size: [f32; 2], ppp: f32, path: &std::path::Path) {
    // `build_eframe` runs the app as eframe does (`logic`, then `ui`) on the whole window. The
    // `build_ui_state` harness the other tests use wraps the UI in an 8 px frame.
    let mut harness = Harness::builder()
        .with_context_setup(|ctx| {
            // The faces the app uses, where this machine has them.
            let fonts = goosesplit_winsys::fonts::ui_fonts();
            let faces = goosesplit_ui_egui::theme::Faces { regular: fonts.regular, semibold: fonts.semibold, mono: fonts.mono };
            goosesplit_ui_egui::theme::install_fonts(ctx, faces);
        })
        .with_size(egui::vec2(size[0], size[1]))
        .with_pixels_per_point(ppp)
        .wgpu()
        .build_eframe(|_| app);
    harness.run();
    harness.render().unwrap().save(path).unwrap();
}

#[test]
#[ignore = "requires an offscreen GPU; run explicitly with --ignored"]
fn window_states() {
    let Some(dir) = std::env::var_os("GOOSESPLIT_SNAPSHOT_DIR").map(std::path::PathBuf::from) else {
        eprintln!("GOOSESPLIT_SNAPSHOT_DIR is not set; nothing rendered");
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let window = [1180.0, 720.0];
    render(filled(Appearance::Dark, DockTab::Details), window, &dir.join("window-dark.png"));
    render(filled(Appearance::Light, DockTab::Connections), window, &dir.join("window-light.png"));
    render(filled(Appearance::Dark, DockTab::Firewall), window, &dir.join("window-firewall.png"));
    render(filled(Appearance::Dark, DockTab::Log), window, &dir.join("window-log.png"));

    // A first start: no rules, no driver.
    let empty = App::headless(UiState::default());
    App::lock(&empty.controller).live.status = Status { elevated: true, driver: DriverState::NotInstalled, ..Status::default() };
    render(empty, window, &dir.join("window-empty.png"));

    type Make = fn() -> Dialog;
    let dialogs: [(&str, Make); 5] = [
        ("dialog-add-running", || Dialog::AddRunning {
            search: String::new(),
            picked: Some(PathBuf::from(r"C:\Users\me\AppData\Roaming\Spotify\Spotify.exe")),
        }),
        ("dialog-settings", || Dialog::Settings),
        ("dialog-test", || Dialog::Test),
        ("dialog-about", || Dialog::About),
        ("dialog-remove-driver", || Dialog::RemoveDriver),
    ];
    for (name, dialog) in dialogs {
        let mut app = filled(Appearance::Dark, DockTab::Details);
        app.dialog = Some(dialog());
        render(app, window, &dir.join(format!("{name}.png")));
    }
    render(filled(Appearance::Dark, DockTab::Details), [720.0, 480.0], &dir.join("window-minimum.png"));
    let mut tall = filled(Appearance::Dark, DockTab::Details);
    tall.dialog = Some(Dialog::Settings);
    render(tall, [720.0, 480.0], &dir.join("dialog-settings-minimum.png"));

    // A new version on offer, and the same while it downloads.
    let offered = filled(Appearance::Light, DockTab::Details);
    App::lock(&offered.controller).live.update = UpdateState::Available(newer_release());
    render(offered, window, &dir.join("window-update.png"));
    // Settings of a portable copy, under a profile with a very long name.
    let mut portable = filled(Appearance::Dark, DockTab::Details);
    portable.run(commands::PROFILE_RENAME, json!({ "name": "A very long profile name ".repeat(4) }));
    App::lock(&portable.controller).live.autostart_unsafe = true;
    render(portable, window, &dir.join("window-long-profile.png"));
    let mut portable = filled(Appearance::Dark, DockTab::Details);
    App::lock(&portable.controller).live.autostart_unsafe = true;
    portable.dialog = Some(Dialog::Settings);
    render(portable, window, &dir.join("dialog-settings-portable.png"));
    let downloading = filled(Appearance::Dark, DockTab::Details);
    App::lock(&downloading.controller).live.update = UpdateState::Downloading { release: newer_release(), done: 1_800_000, total: 5_000_000 };
    render(downloading, window, &dir.join("window-update-downloading.png"));

    // Windows' display scalings other than 100 %: text and icons must stay sharp.
    for (percent, ppp) in [(125, 1.25), (150, 1.5), (175, 1.75)] {
        render_scaled(filled(Appearance::Dark, DockTab::Firewall), window, ppp, &dir.join(format!("window-{percent}.png")));
    }
}
