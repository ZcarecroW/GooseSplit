//! Smoke tests against the live system.
//!
//! Run them with `cargo test -p goosesplit-winsys -- --ignored --nocapture`: they print what they find and assert only
//! what holds on every machine. Nothing here changes the system (the autostart task is never registered or removed).

use std::collections::HashSet;
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use goosesplit_winsys::connections::Proto;
use goosesplit_winsys::firewall::Profile;
use goosesplit_winsys::{apps, autostart, connections, firewall, probe, update};

const LIVE: &str = "talks to the live system";

fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("System32")
}

#[test]
#[ignore = "talks to the live system"]
fn running_apps_lists_real_programs() {
    let started = Instant::now();
    let running = apps::running_apps();
    println!("{LIVE}: {} running apps in {:?}", running.len(), started.elapsed());
    for app in &running {
        println!("  {:>6} x{:<3} {} | {:?} | {}", app.pid, app.instances, app.name, app.window_title, app.exe.display());
    }
    assert!(!running.is_empty());
    assert!(running.iter().any(|app| app.exe.is_file()), "at least one listed executable exists");
    for app in &running {
        assert!(app.instances >= 1 && !app.name.is_empty() && app.pid != 0);
        assert_eq!(app.has_window, app.window_title.is_some());
    }
    // Windowed apps come first, and each group is sorted by name.
    let order: Vec<(bool, String)> = running.iter().map(|app| (!app.has_window, app.name.to_lowercase())).collect();
    assert!(order.is_sorted(), "{order:?}");
    // One entry per executable.
    let distinct: HashSet<String> = running.iter().map(|app| app.exe.to_string_lossy().to_lowercase()).collect();
    assert_eq!(distinct.len(), running.len());

    // The test binary itself is a background process outside %SystemRoot%, so it is listed.
    let me = std::env::current_exe().expect("own path");
    let own = running.iter().find(|app| app.exe.to_string_lossy().eq_ignore_ascii_case(&me.to_string_lossy()));
    println!("own entry: {own:?}");
    assert!(own.is_some(), "the test's own executable {} is listed", me.display());
}

#[test]
#[ignore = "talks to the live system"]
fn store_apps_are_listed() {
    let started = Instant::now();
    let store = apps::store_apps();
    println!("{} store apps in {:?}", store.len(), started.elapsed());
    for app in &store {
        println!("  {} | {} | {} exes | {}", app.display_name, app.family_name, app.exes.len(), app.install_dir.display());
    }
    for app in &store {
        assert!(!app.family_name.is_empty() && !app.display_name.is_empty() && !app.exes.is_empty());
        assert!(app.exes.iter().all(|exe| exe.starts_with(&app.install_dir)));
    }
    let names: Vec<String> = store.iter().map(|app| app.display_name.to_lowercase()).collect();
    assert!(names.is_sorted());

    if let Some(first) = store.first() {
        let again = apps::store_app(&first.family_name);
        println!("lookup of {}: {:?}", first.family_name, again.as_ref().map(|app| &app.install_dir));
        assert_eq!(again.as_ref(), Some(first));
    }
    assert_eq!(apps::store_app("NoSuchPackage_0000000000000"), None);
}

#[test]
#[ignore = "talks to the live system"]
fn store_apps_work_from_several_threads() {
    // The UI calls from worker threads that come and go; COM state must survive that.
    for round in 0..3 {
        let count = std::thread::spawn(|| apps::store_apps().len()).join().expect("no panic");
        println!("round {round}: {count} store apps");
    }
}

#[test]
#[ignore = "talks to the live system"]
fn exes_in_finds_cmd() {
    let started = Instant::now();
    let found = apps::exes_in(&system32());
    println!("{} exes under {} in {:?}", found.exes.len(), system32().display(), started.elapsed());
    assert!(found.exes.len() <= 2000);
    assert!(found.exes.is_sorted());
    assert!(found.exes.iter().any(|exe| exe.file_name().is_some_and(|name| name.eq_ignore_ascii_case("cmd.exe"))));
    assert!(apps::exes_in(Path::new(r"C:\no\such\directory")).exes.is_empty());
}

#[test]
#[ignore = "talks to the live system"]
fn notepad_has_an_icon_and_a_description() {
    let notepad = system32().join("notepad.exe");
    for size in [16, 32, 48] {
        let icon = apps::exe_icon(&notepad, size).expect("notepad icon");
        let opaque = icon.pixels.as_chunks::<4>().0.iter().filter(|pixel| pixel[3] == 255).count();
        let transparent = icon.pixels.as_chunks::<4>().0.iter().filter(|pixel| pixel[3] == 0).count();
        let colours: HashSet<&[u8]> = icon.pixels.as_chunks::<4>().0.iter().map(|pixel| &pixel[..3]).collect();
        println!("notepad icon at {size}: {}x{}, {opaque} opaque, {transparent} transparent, {} colours", icon.width, icon.height, colours.len());
        assert_eq!((icon.width, icon.height), (size, size));
        assert_eq!(icon.pixels.len(), (icon.width * icon.height * 4) as usize);
        assert!(opaque > 0, "at least one opaque pixel");
        assert!(colours.len() > 2, "more than a flat fill");
    }
    // A file without an icon of its own gets the shell's icon for its type.
    let hosts = system32().join(r"drivers\etc\hosts");
    println!("hosts icon: {:?}", apps::exe_icon(&hosts, 32).map(|icon| (icon.width, icon.height)));
    assert_eq!(apps::exe_icon(Path::new(r"C:\no\such\file.exe"), 32), None);

    let description = apps::file_description(&notepad);
    println!("notepad description: {description:?}");
    assert!(description.is_some_and(|text| !text.is_empty()));
    assert_eq!(apps::file_description(&hosts), None);
}

#[test]
#[ignore = "talks to the live system"]
fn connections_show_own_sockets() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let listen_port = listener.local_addr().expect("address").port();
    let client = TcpStream::connect(("127.0.0.1", listen_port)).expect("connect");
    let client_addr = client.local_addr().expect("address");
    let (_accepted, _) = listener.accept().expect("accept");
    let listener6 = TcpListener::bind("[::1]:0").expect("IPv6 listener");
    let udp = UdpSocket::bind("127.0.0.1:0").expect("UDP socket");
    let udp6 = UdpSocket::bind("[::1]:0").expect("IPv6 UDP socket");

    let found = connections::connections(&HashSet::from([std::process::id()]));
    for connection in &found {
        println!("  {connection:?}");
    }
    assert!(found.iter().all(|c| c.pid == std::process::id()));
    let has = |proto: Proto, local: std::net::SocketAddr| found.iter().any(|c| c.proto == proto && c.local == local);
    let listening =
        found.iter().find(|c| c.proto == Proto::Tcp && c.local.port() == listen_port && c.state == Some("Listen")).expect("the listener is listed");
    assert_eq!(listening.remote, None);
    let outgoing = found.iter().find(|c| c.proto == Proto::Tcp && c.local == client_addr).expect("the client connection is listed");
    assert_eq!(outgoing.state, Some("Established"));
    assert_eq!(outgoing.remote.map(|remote| remote.port()), Some(listen_port));
    assert!(found.iter().any(|c| c.proto == Proto::Tcp && c.local.port() == listener6.local_addr().expect("address").port() && c.local.is_ipv6()));
    assert!(has(Proto::Udp, udp.local_addr().expect("address")));
    assert!(found.iter().any(|c| c.proto == Proto::Udp && c.local.port() == udp6.local_addr().expect("address").port() && c.local.is_ipv6()));
    let order: Vec<_> = found.iter().map(|c| (c.pid, c.proto, c.local)).collect();
    assert!(order.is_sorted());

    assert!(connections::connections(&HashSet::new()).is_empty());
}

#[test]
#[ignore = "talks to the live system"]
fn firewall_reports_three_profiles() {
    let report = firewall::inspect(&[]).expect("firewall policy");
    println!("{:#?}", report.profiles);
    assert_eq!(report.profiles.iter().map(|state| state.profile).collect::<Vec<_>>(), [Profile::Domain, Profile::Private, Profile::Public]);
    assert!(report.apps.is_empty());
}

#[test]
#[ignore = "talks to the live system"]
fn firewall_finds_rules_for_programs() {
    // svchost has outbound rules on every Windows installation ("Core Networking - DNS (UDP-Out)" and others), written
    // with %SystemRoot% in the rule; the second path has none.
    let svchost = system32().join("svchost.exe");
    let nothing = PathBuf::from(r"C:\no\such\program.exe");
    let mut exes = vec![svchost.clone(), nothing.clone()];
    exes.extend(apps::running_apps().into_iter().filter(|app| app.has_window).map(|app| app.exe));

    let started = Instant::now();
    let report = firewall::inspect(&exes).expect("firewall policy");
    println!("inspected {} programs in {:?}", exes.len(), started.elapsed());
    assert_eq!(report.apps.iter().map(|app| &app.exe).collect::<Vec<_>>(), exes.iter().collect::<Vec<_>>());
    for app in &report.apps {
        let allowed: Vec<Profile> =
            [Profile::Domain, Profile::Private, Profile::Public].into_iter().filter(|profile| app.allowed_on(*profile)).collect();
        println!("  {}: {} rules, allowed on {allowed:?}", app.exe.display(), app.rules.len());
        for rule in app.rules.iter().take(4) {
            println!("      {rule:?}");
        }
    }
    let svchost_rules = &report.apps.first().expect("first entry").rules;
    assert!(!svchost_rules.is_empty(), "svchost has outbound rules");
    assert!(svchost_rules.iter().any(|rule| rule.restricted), "the svchost rules are narrowed to services and ports");
    assert!(report.apps.get(1).is_some_and(|app| app.rules.is_empty()));
}

#[test]
#[ignore = "talks to the live system"]
fn adapter_profiles_are_readable() {
    // Interface indexes are small numbers; print what each one maps to.
    let found: Vec<(u32, Profile)> = (1..=64).filter_map(|index| firewall::adapter_profile(index).map(|profile| (index, profile))).collect();
    println!("adapter profiles by interface index: {found:?}");
    assert_eq!(firewall::adapter_profile(u32::MAX), None);
}

#[test]
#[ignore = "talks to the live system"]
fn autostart_state_is_readable() {
    // Only the query: registering or removing the task would change the system.
    println!("autostart task present: {}", autostart::is_enabled());
}

#[test]
#[ignore = "talks to the live system"]
fn public_ip_probe() {
    // A network failure is a finding to print, not a test failure.
    let started = Instant::now();
    println!("public address (default route): {:?} in {:?}", probe::public_ip(None, Duration::from_secs(5)), started.elapsed());
    // Bound to the local address of the adapter that holds the default route (no packet is sent to find it).
    let default_route =
        UdpSocket::bind("0.0.0.0:0").and_then(|socket| socket.connect("192.0.2.1:9").and_then(|()| socket.local_addr())).map(|local| local.ip());
    // Set GOOSESPLIT_PROBE_BIND to a physical adapter's address to see the address a bypassing app would have.
    let chosen = std::env::var("GOOSESPLIT_PROBE_BIND").ok().and_then(|text| text.trim().parse().ok());
    for local in default_route.ok().into_iter().chain(chosen) {
        let started = Instant::now();
        println!("public address bound to {local}: {:?} in {:?}", probe::public_ip(Some(local), Duration::from_secs(5)), started.elapsed());
    }
    // Bound to an address no adapter has: every service must fail at bind, quickly.
    let unbound = probe::public_ip(Some("192.0.2.1".parse().expect("literal")), Duration::from_secs(5));
    println!("bound to 192.0.2.1: {unbound:?}");
    assert!(unbound.is_err());
}

#[test]
#[ignore = "talks to GitHub"]
fn the_newest_release_is_found_and_its_installer_matches_its_checksum() {
    let started = Instant::now();
    let release = update::check("0.0.0").expect("the newest release");
    println!("newest release: {} at {} in {:?}", release.version, release.page, started.elapsed());
    assert_eq!(release.installer.name, update::installer_name(release.version));
    // Through GitHub's redirect to its file host, into a folder of its own, checked and kept.
    let folder = std::env::temp_dir().join(format!("goosesplit-update-test-{}", std::process::id()));
    let mut seen = 0;
    let installer = update::download(&release, &folder, "0.0.0", &AtomicBool::new(false), &mut |done, _| seen = done).expect("the installer");
    println!("downloaded {seen} bytes to {} in {:?}", installer.display(), started.elapsed());
    assert_eq!(std::fs::metadata(&installer).map(|metadata| metadata.len()).ok(), Some(release.installer.size));
    std::fs::remove_dir_all(&folder).expect("clean up");
}
