//! Everything the window needs from the system, behind one type, so the frame never blocks.
//!
//! The [`Backend`] owns the driver agent and one worker thread for the slow questions (which
//! programs does a folder hold, which apps are running, what does the firewall say). Requests
//! return at once; answers arrive in [`Live`] on a later frame. A headless backend answers
//! nothing, which is what the UI tests and the offscreen renderer use.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use goosesplit_core::{Rule, RuleId, TunnelChoice};
use goosesplit_splitdrv::{Agent, Plan, Status, TunnelSelector};
use goosesplit_winsys::apps::{Rgba, RunningApp, StoreApp};
use goosesplit_winsys::connections::Connection;
use goosesplit_winsys::firewall::{Profile, Report};
use goosesplit_winsys::resolve::Resolved;
use goosesplit_winsys::{apps, autostart, connections, firewall, probe, resolve};

/// Folder and Store-app rules are looked at again this often: a game update adds programs.
const RESOLVE_AGAIN: Duration = Duration::from_secs(60);
/// The connection test's helper, beside the app's executable.
const PROBE_EXE: &str = "goosesplit-probe.exe";
/// How long one IP echo service gets to answer the connection test.
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
/// Side of the app icons shown in lists, in pixels (drawn smaller on standard displays).
const APP_ICON_PIXELS: u32 = 32;
/// Most programs asked about in one firewall report.
const FIREWALL_PROGRAMS: usize = 400;
/// `CREATE_NO_WINDOW`: the helper is a console program and must not flash a console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Something that is fetched on request.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Loadable<T> {
    #[default]
    Idle,
    Loading,
    Ready(T),
}

impl<T> Loadable<T> {
    pub fn ready(&self) -> Option<&T> {
        match self {
            Loadable::Ready(value) => Some(value),
            _ => None,
        }
    }
}

/// What the firewall says about the programs that go around the VPN.
#[derive(Clone, Debug, PartialEq)]
pub struct FirewallView {
    pub report: Report,
    /// The firewall profile of the network the direct adapter is on. Rules must cover it.
    pub direct_profile: Option<Profile>,
    /// The direct adapter's name, for the explanation.
    pub direct_adapter: Option<String>,
}

impl FirewallView {
    /// Whether outbound connections need an allow rule on the direct adapter's profile.
    pub fn needs_rules(&self) -> bool {
        self.direct_profile.is_some_and(|wanted| {
            self.report.profiles.iter().any(|state| state.profile == wanted && state.firewall_enabled && state.outbound_blocked_by_default)
        })
    }

    /// The programs Windows Firewall will block on the direct connection: with outbound blocked
    /// by default, those without an allow rule; otherwise only those with a block rule.
    pub fn blocked(&self) -> Vec<&Path> {
        let Some(profile) = self.direct_profile else { return Vec::new() };
        let strict = self.needs_rules();
        self.report
            .apps
            .iter()
            .filter(|app| {
                let blocks = app.rules.iter().any(|rule| !rule.allow && rule.profiles.contains(&profile));
                if strict { !app.allowed_on(profile) } else { blocks }
            })
            .map(|app| app.exe.as_path())
            .collect()
    }
}

/// The outcome of "Test connection".
#[derive(Clone, Debug, PartialEq)]
pub struct TestResult {
    /// The address an ordinary program is seen with (this app).
    pub normal: Result<IpAddr, String>,
    /// The address an excluded program is seen with (the helper).
    pub excluded: Result<IpAddr, String>,
}

impl TestResult {
    /// Both addresses are known and differ: excluded programs really leave another way.
    pub fn split(&self) -> bool {
        matches!((&self.normal, &self.excluded), (Ok(normal), Ok(excluded)) if normal != excluded)
    }
}

/// The system as the window last saw it. Panels read this; nothing here is saved.
#[derive(Clone, Debug, Default)]
pub struct Live {
    pub status: Status,
    /// What each rule of the active profile stands for.
    pub resolved: HashMap<RuleId, Resolved>,
    pub running_apps: Loadable<Vec<RunningApp>>,
    pub store_apps: Loadable<Vec<StoreApp>>,
    pub connections: Vec<Connection>,
    pub firewall: Loadable<FirewallView>,
    pub test: Loadable<TestResult>,
    /// Whether the "start with Windows" task exists. `None`: not asked yet.
    pub autostart: Option<bool>,
    /// App icons that arrived since the last look, for the window to turn into textures.
    pub icons: Vec<(PathBuf, Option<Rgba>)>,
    /// Messages for the user: (text, is an error).
    pub notices: Vec<(String, bool)>,
}

enum Job {
    Resolve { enabled: bool, tunnel: TunnelSelector, rules: Vec<Rule> },
    RunningApps,
    StoreApps,
    Firewall { exes: Vec<PathBuf>, direct: Option<(u32, String)> },
    Connections(HashSet<u32>),
    Icon(PathBuf),
    Test,
    Autostart(Option<(bool, bool)>),
}

enum Outcome {
    Resolved(Vec<Resolved>),
    RunningApps(Vec<RunningApp>),
    StoreApps(Vec<StoreApp>),
    Firewall(Result<FirewallView, String>),
    Connections(Vec<Connection>),
    Icon(PathBuf, Option<Rgba>),
    Test(TestResult),
    Autostart(Result<bool, String>),
}

struct Real {
    agent: Arc<Agent>,
    jobs: Sender<Job>,
    outcomes: Receiver<Outcome>,
    /// The agent's status generation last copied into [`Live`].
    seen: Option<u64>,
}

/// The window's access to the driver and to Windows.
#[derive(Default)]
pub struct Backend {
    real: Option<Real>,
}

impl Backend {
    /// A backend that does nothing: for tests and offscreen rendering.
    pub fn headless() -> Self {
        Self::default()
    }

    /// Starts the driver agent and the worker. `wake` is called from other threads whenever
    /// something new is ready, to ask for a repaint.
    pub fn start(wake: impl Fn() + Send + Sync + Clone + 'static) -> Self {
        let agent = Arc::new(Agent::spawn(goosesplit_splitdrv::service::shipped_file(), wake.clone()));
        let (jobs, inbox) = mpsc::channel();
        let (answers, outcomes) = mpsc::channel();
        let worker_agent = agent.clone();
        let spawned = std::thread::Builder::new().name("goosesplit-worker".to_owned()).spawn(move || worker(&inbox, &answers, &worker_agent, &wake));
        if let Err(error) = spawned {
            log::error!("the worker thread could not be started: {error}");
        }
        Self { real: Some(Real { agent, jobs, outcomes, seen: None }) }
    }

    fn send(&self, job: Job) -> bool {
        self.real.as_ref().is_some_and(|real| real.jobs.send(job).is_ok())
    }

    /// Hands over what the configuration says now. The worker finds the programs behind the
    /// rules and gives the driver agent its plan.
    pub fn set_rules(&self, enabled: bool, tunnel: &TunnelChoice, rules: Vec<Rule>) {
        let tunnel = match tunnel {
            TunnelChoice::Auto => TunnelSelector::Auto,
            TunnelChoice::Adapter(name) => TunnelSelector::Named(name.clone()),
        };
        self.send(Job::Resolve { enabled, tunnel, rules });
    }

    pub fn load_running_apps(&self, live: &mut Live) {
        if self.send(Job::RunningApps) && live.running_apps.ready().is_none() {
            live.running_apps = Loadable::Loading;
        }
    }

    pub fn load_store_apps(&self, live: &mut Live) {
        if self.send(Job::StoreApps) && live.store_apps.ready().is_none() {
            live.store_apps = Loadable::Loading;
        }
    }

    /// Asks the firewall about every program the active rules stand for.
    pub fn load_firewall(&self, live: &mut Live) {
        let mut exes: Vec<PathBuf> = live.resolved.values().flat_map(|resolved| resolved.exes.iter().cloned()).collect();
        // The connection test's helper leaves through the direct adapter as well.
        exes.extend(probe_exe());
        exes.sort();
        exes.dedup();
        exes.truncate(FIREWALL_PROGRAMS);
        let direct = live.status.internet.as_ref().map(|adapter| (adapter.if_index, adapter.name.clone()));
        if self.send(Job::Firewall { exes, direct }) && live.firewall.ready().is_none() {
            live.firewall = Loadable::Loading;
        }
    }

    /// Asks for the open connections of the excluded processes.
    pub fn load_connections(&self, live: &Live) {
        self.send(Job::Connections(live.status.excluded.iter().map(|process| process.pid).collect()));
    }

    pub fn load_icon(&self, exe: &Path) {
        self.send(Job::Icon(exe.to_owned()));
    }

    pub fn run_test(&self, live: &mut Live) {
        if self.send(Job::Test) {
            live.test = Loadable::Loading;
        }
    }

    /// Asks whether the autostart task exists.
    pub fn query_autostart(&self) {
        self.send(Job::Autostart(None));
    }

    /// Creates or removes the autostart task.
    pub fn set_autostart(&self, enabled: bool, minimized: bool) {
        self.send(Job::Autostart(Some((enabled, minimized))));
    }

    pub fn install_driver(&self) {
        if let Some(real) = &self.real {
            real.agent.install_driver();
        }
    }

    pub fn remove_driver(&self) {
        if let Some(real) = &self.real {
            real.agent.remove_driver();
        }
    }

    pub fn refresh(&self) {
        if let Some(real) = &self.real {
            real.agent.refresh();
        }
    }

    /// Stops the driver agent and waits until the driver is reset. Call before the process exits.
    pub fn shutdown(&mut self) {
        if let Some(real) = self.real.take() {
            real.agent.shutdown();
        }
    }

    /// Copies what arrived since the last call into `live`. Cheap when nothing did.
    pub fn poll(&mut self, live: &mut Live) {
        let Some(real) = &mut self.real else { return };
        let generation = real.agent.generation();
        if real.seen != Some(generation) {
            live.status = real.agent.status();
            real.seen = Some(generation);
        }
        while let Ok(outcome) = real.outcomes.try_recv() {
            match outcome {
                Outcome::Resolved(resolved) => live.resolved = resolved.into_iter().map(|resolved| (resolved.rule, resolved)).collect(),
                Outcome::RunningApps(apps) => live.running_apps = Loadable::Ready(apps),
                Outcome::StoreApps(apps) => live.store_apps = Loadable::Ready(apps),
                Outcome::Firewall(Ok(view)) => live.firewall = Loadable::Ready(view),
                Outcome::Firewall(Err(error)) => {
                    live.firewall = Loadable::Idle;
                    live.notices.push((format!("Windows Firewall could not be read: {error}"), true));
                }
                Outcome::Connections(connections) => live.connections = connections,
                Outcome::Icon(exe, icon) => live.icons.push((exe, icon)),
                Outcome::Test(result) => live.test = Loadable::Ready(result),
                Outcome::Autostart(Ok(enabled)) => live.autostart = Some(enabled),
                Outcome::Autostart(Err(error)) => live.notices.push((format!("Starting with Windows could not be changed: {error}"), true)),
            }
        }
    }
}

fn probe_exe() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok()?.with_file_name(PROBE_EXE);
    beside.is_file().then_some(beside)
}

fn worker(inbox: &Receiver<Job>, answers: &Sender<Outcome>, agent: &Agent, wake: &(impl Fn() + Send + Sync)) {
    let mut rules: Option<(bool, TunnelSelector, Vec<Rule>)> = None;
    loop {
        let job = match inbox.recv_timeout(RESOLVE_AGAIN) {
            Ok(job) => job,
            // Time to look at the folders again.
            Err(RecvTimeoutError::Timeout) => match rules.clone() {
                Some((enabled, tunnel, rules)) => Job::Resolve { enabled, tunnel, rules },
                None => continue,
            },
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let outcome = match job {
            Job::Resolve { enabled, tunnel, rules: wanted } => {
                let resolved = resolve::resolve(&wanted);
                let mut exes: Vec<PathBuf> = resolved.iter().flat_map(|resolved| resolved.exes.iter().cloned()).collect();
                // The test helper is always excluded, so "Test connection" checks the real thing.
                exes.extend(probe_exe());
                agent.set_plan(Plan { enabled, tunnel: tunnel.clone(), exes });
                rules = Some((enabled, tunnel, wanted));
                Outcome::Resolved(resolved)
            }
            Job::RunningApps => Outcome::RunningApps(apps::running_apps()),
            Job::StoreApps => Outcome::StoreApps(apps::store_apps()),
            Job::Firewall { exes, direct } => Outcome::Firewall(firewall::inspect(&exes).map(|report| FirewallView {
                report,
                direct_profile: direct.as_ref().and_then(|(index, _)| firewall::adapter_profile(*index)),
                direct_adapter: direct.map(|(_, name)| name),
            })),
            Job::Connections(pids) => Outcome::Connections(connections::connections(&pids)),
            Job::Icon(exe) => {
                let icon = apps::exe_icon(&exe, APP_ICON_PIXELS);
                Outcome::Icon(exe, icon)
            }
            Job::Test => Outcome::Test(test()),
            Job::Autostart(None) => Outcome::Autostart(Ok(autostart::is_enabled())),
            Job::Autostart(Some((enabled, minimized))) => Outcome::Autostart(set_autostart(enabled, minimized)),
        };
        if answers.send(outcome).is_err() {
            return;
        }
        wake();
    }
}

fn set_autostart(enabled: bool, minimized: bool) -> Result<bool, String> {
    if enabled {
        let exe = std::env::current_exe().map_err(|error| error.to_string())?;
        autostart::enable(&exe, if minimized { "--minimized" } else { "" })?;
    } else {
        autostart::disable()?;
    }
    Ok(autostart::is_enabled())
}

/// Asks an IP echo service twice: from this process, and from the excluded helper.
fn test() -> TestResult {
    let normal = probe::public_ip(None, PROBE_TIMEOUT);
    let excluded = match probe_exe() {
        None => Err(format!("The test helper {PROBE_EXE} is missing beside the app.")),
        Some(helper) => match std::process::Command::new(helper).creation_flags(CREATE_NO_WINDOW).output() {
            Err(error) => Err(format!("The test helper could not be started: {error}")),
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                text.trim().parse().map_err(|_| "The test helper gave no address.".to_owned())
            }
            Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().trim_start_matches("error: ").to_owned()),
        },
    };
    TestResult { normal, excluded }
}
