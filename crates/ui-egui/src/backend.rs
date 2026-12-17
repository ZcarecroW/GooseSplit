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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use goosesplit_core::{Rule, RuleId, TunnelChoice};
use goosesplit_splitdrv::{Agent, Plan, Status, TunnelSelector};
use goosesplit_winsys::apps::{Rgba, RunningApp, StoreApp};
use goosesplit_winsys::connections::Connection;
use goosesplit_winsys::firewall::{Profile, Report};
use goosesplit_winsys::resolve::Resolved;
use goosesplit_winsys::update::{Release, Version};
use goosesplit_winsys::{apps, autostart, connections, firewall, probe, resolve, update};

/// This app's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Download progress is reported in steps of this many bytes.
const PROGRESS_STEP: u64 = 256 * 1024;

/// Folder and Store-app rules are looked at again this often: a game update adds programs.
const RESOLVE_AGAIN: Duration = Duration::from_secs(60);
/// The connection test's helper, beside the app's executable.
const PROBE_EXE: &str = "goosesplit-probe.exe";
/// How long one IP echo service gets to answer the connection test.
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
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

    /// The blocked programs the user's rules name: not the connection test's helper.
    pub fn blocked_by_rules(&self) -> usize {
        self.blocked().iter().filter(|exe| exe.file_name().is_none_or(|name| !name.eq_ignore_ascii_case(PROBE_EXE))).count()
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

/// Where an update of the app stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    /// Not looked yet.
    #[default]
    Unknown,
    Checking,
    /// This version is the newest, as found at that time.
    UpToDate(SystemTime),
    Available(Release),
    Downloading {
        release: Release,
        done: u64,
        total: u64,
    },
    /// Downloaded and checked, waiting to be installed.
    Ready {
        release: Release,
        installer: PathBuf,
    },
    /// The update helper runs and the app is closing.
    Installing(Release),
    /// The last step failed; with the release when there is one to try again.
    Failed {
        error: String,
        release: Option<Release>,
    },
}

impl UpdateState {
    /// The release this state is about.
    pub fn release(&self) -> Option<&Release> {
        match self {
            UpdateState::Available(release)
            | UpdateState::Downloading { release, .. }
            | UpdateState::Ready { release, .. }
            | UpdateState::Installing(release) => Some(release),
            UpdateState::Failed { release, .. } => release.as_ref(),
            UpdateState::Unknown | UpdateState::Checking | UpdateState::UpToDate(_) => None,
        }
    }

    /// Something is under way that another check or download must not disturb.
    pub fn busy(&self) -> bool {
        matches!(self, UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Installing(_))
    }
}

/// Whether `version` is newer than this app.
pub fn is_newer(version: Version) -> bool {
    Version::parse(VERSION).is_some_and(|current| version > current)
}

/// The system as the window last saw it. Panels read this; nothing here is saved.
#[derive(Clone, Debug, Default)]
pub struct Live {
    pub status: Status,
    /// What each rule of the active profile stands for.
    pub resolved: HashMap<RuleId, Resolved>,
    /// Counts every change of `resolved`. Zero: the rules were not looked at yet.
    pub resolved_revision: u64,
    pub running_apps: Loadable<Vec<RunningApp>>,
    pub store_apps: Loadable<Vec<StoreApp>>,
    pub connections: Vec<Connection>,
    pub firewall: Loadable<FirewallView>,
    pub test: Loadable<TestResult>,
    /// Whether the "start with Windows" task exists. `None`: not asked yet.
    pub autostart: Option<bool>,
    /// This copy lies where any program can replace it, so it must not be started with
    /// administrator rights by a task.
    pub autostart_unsafe: bool,
    /// App icons that arrived since the last look, with the size in pixels they were asked
    /// for, for the window to turn into textures.
    pub icons: Vec<(PathBuf, u32, Option<Rgba>)>,
    /// Messages for the user: (text, is an error).
    pub notices: Vec<(String, bool)>,
    pub update: UpdateState,
    /// Where the MSI installed this copy. `None`: a portable copy, which cannot update itself.
    pub installed_folder: Option<PathBuf>,
    /// The update helper has taken over: the app must close now.
    pub restart_for_update: bool,
}

/// What the configuration says the driver should do, before rules are turned into programs.
#[derive(Clone)]
struct Wanted {
    /// Its place in the order the user made the changes (see [`Planner`]).
    number: u64,
    enabled: bool,
    tunnel: TunnelSelector,
    /// All rules of the active profile, paused ones too: the window shows what those stand for.
    rules: Vec<Rule>,
}

/// The programs to exclude: those of the rules that are not paused.
fn programs(rules: &[Rule], resolved: &[Resolved]) -> Vec<PathBuf> {
    let active: HashSet<RuleId> = rules.iter().filter(|rule| rule.enabled).map(|rule| rule.id).collect();
    resolved.iter().filter(|resolved| active.contains(&resolved.rule)).flat_map(|resolved| resolved.exes.iter().cloned()).collect()
}

/// Hands plans to the driver agent in the order the user made the changes.
///
/// Finding the programs behind the rules can take a while (a large folder, a sleeping disk). The
/// main switch must not wait for it: switching off is passed on at once, and a search that was
/// started before and ends later no longer counts.
struct Planner {
    latest: Mutex<u64>,
    send: Box<dyn Fn(Plan) + Send + Sync>,
}

impl Planner {
    fn new(send: impl Fn(Plan) + Send + Sync + 'static) -> Self {
        Self { latest: Mutex::new(0), send: Box::new(send) }
    }

    fn lock(&self) -> MutexGuard<'_, u64> {
        self.latest.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Takes note of a change and returns its number.
    fn announce(&self, enabled: bool, tunnel: &TunnelSelector) -> u64 {
        let mut latest = self.lock();
        *latest += 1;
        if !enabled {
            (self.send)(Plan { enabled, tunnel: tunnel.clone(), exes: Vec::new() });
        }
        *latest
    }

    fn is_latest(&self, number: u64) -> bool {
        *self.lock() == number
    }

    /// Passes the finished plan on, unless the user has changed something since.
    fn apply(&self, number: u64, plan: Plan) -> bool {
        let latest = self.lock();
        let current = *latest == number;
        if current {
            (self.send)(plan);
        }
        current
    }
}

enum Job {
    Resolve(Wanted),
    RunningApps,
    StoreApps,
    Firewall { exes: Vec<PathBuf>, direct: Option<(u32, String)> },
    Connections(HashSet<u32>),
    Icon(PathBuf, u32),
    Autostart(Option<(bool, bool)>),
}

enum Outcome {
    Resolved(Vec<Resolved>),
    RunningApps(Vec<RunningApp>),
    StoreApps(Vec<StoreApp>),
    Firewall(Result<FirewallView, String>),
    Connections(Vec<Connection>),
    Icon(PathBuf, u32, Option<Rgba>),
    Test(TestResult),
    Autostart(Result<bool, String>),
    UpdateChecked { result: Result<Release, String>, manual: bool },
    UpdateProgress { done: u64, total: u64 },
    UpdateDownloaded(Result<(Release, PathBuf), (Release, String)>),
    UpdateStarted(Result<Release, (Release, String)>),
}

/// Asks the window for a frame within the given time (zero: now).
type Wake = Arc<dyn Fn(Duration) + Send + Sync>;

/// How soon a change of the driver's status is drawn. Each program that starts or ends around
/// the VPN changes it: with a busy rule (a terminal, an IDE, a build) that is dozens of times a
/// second, and one frame each kept the window drawing all the time. Changes within this time
/// share one frame.
const STATUS_REPAINT_AFTER: Duration = Duration::from_millis(250);

struct Real {
    agent: Arc<Agent>,
    planner: Arc<Planner>,
    jobs: Sender<Job>,
    /// For the update threads, which answer like the worker.
    answers: Sender<Outcome>,
    outcomes: Receiver<Outcome>,
    wake: Wake,
    /// Stops a download when the app closes.
    cancel: Arc<AtomicBool>,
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
    /// something new is ready, to ask for a frame within the time it is given (zero: now).
    pub fn start(wake: impl Fn(Duration) + Send + Sync + Clone + 'static) -> Self {
        let status_wake = wake.clone();
        let agent = Arc::new(Agent::spawn(goosesplit_splitdrv::service::shipped_file(), move || status_wake(STATUS_REPAINT_AFTER)));
        let (jobs, inbox) = mpsc::channel();
        let (answers, outcomes) = mpsc::channel();
        let plan_agent = agent.clone();
        let planner = Arc::new(Planner::new(move |plan| plan_agent.set_plan(plan)));
        let (worker_planner, worker_answers, worker_wake) = (planner.clone(), answers.clone(), wake.clone());
        let spawned = std::thread::Builder::new()
            .name("goosesplit-worker".to_owned())
            .spawn(move || worker(&inbox, &worker_answers, &worker_planner, &worker_wake));
        if let Err(error) = spawned {
            log::error!("the worker thread could not be started: {error}");
        }
        let real = Real { agent, planner, jobs, answers, outcomes, wake: Arc::new(wake), cancel: Arc::default(), seen: None };
        Self { real: Some(real) }
    }

    /// Where the MSI installed this copy, if it did (see [`Live::installed_folder`]).
    pub fn installed_folder(&self) -> Option<PathBuf> {
        self.real.as_ref().and_then(|_| update::installed_folder())
    }

    /// Whether this copy must not be started by the autostart task (see [`Live::autostart_unsafe`]).
    pub fn autostart_unsafe(&self) -> bool {
        self.real.is_some() && !std::env::current_exe().is_ok_and(|exe| autostart::is_protected(&exe))
    }

    /// Runs `job` on a thread of its own; it answers through the function it is given.
    fn spawn(&self, name: &str, job: impl FnOnce(&dyn Fn(Outcome)) + Send + 'static) -> bool {
        let Some(real) = &self.real else { return false };
        let (answers, wake) = (real.answers.clone(), real.wake.clone());
        let spawned = std::thread::Builder::new().name(name.to_owned()).spawn(move || {
            job(&|outcome| {
                if answers.send(outcome).is_ok() {
                    wake(Duration::ZERO);
                }
            });
        });
        spawned.map_err(|error| log::warn!("{name} could not be started: {error}")).is_ok()
    }

    /// Asks GitHub for the newest release. A `manual` check reports its result as a notice.
    pub fn check_update(&self, live: &mut Live, manual: bool) {
        if live.update.busy() {
            return;
        }
        let started = self.spawn("goosesplit-update-check", move |answer| answer(Outcome::UpdateChecked { result: update::check(VERSION), manual }));
        // A known update stays on show while it is looked for again.
        if started && !matches!(live.update, UpdateState::Available(_) | UpdateState::Ready { .. }) {
            live.update = UpdateState::Checking;
        }
    }

    /// Downloads and checks the release's installer. Only for a copy installed with the MSI.
    pub fn download_update(&self, live: &mut Live, release: Release) {
        let (Some(real), Some(folder)) = (&self.real, live.installed_folder.clone()) else { return };
        let cancel = real.cancel.clone();
        let wanted = release.clone();
        let started = self.spawn("goosesplit-update-download", move |answer| {
            let mut reported = 0;
            let result = update::download(&wanted, &folder, VERSION, &cancel, &mut |done, total| {
                if done - reported >= PROGRESS_STEP {
                    reported = done;
                    answer(Outcome::UpdateProgress { done, total });
                }
            });
            answer(Outcome::UpdateDownloaded(match result {
                Ok(installer) => Ok((wanted, installer)),
                Err(error) => Err((wanted, error)),
            }));
        });
        if started {
            let total = release.installer.size;
            live.update = UpdateState::Downloading { release, done: 0, total };
        }
    }

    /// Hands the downloaded installer to the update helper. When that worked,
    /// [`Live::restart_for_update`] is set and the app must close.
    pub fn install_update(&self, live: &mut Live, release: Release, installer: PathBuf, minimized: bool) {
        let Some(folder) = live.installed_folder.clone() else { return };
        let wanted = release.clone();
        let started = self.spawn("goosesplit-update-install", move |answer| {
            answer(Outcome::UpdateStarted(match update::start(&installer, &folder, minimized) {
                Ok(()) => Ok(wanted),
                Err(error) => Err((wanted, error)),
            }));
        });
        if started {
            live.update = UpdateState::Installing(release);
        }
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
        if let Some(real) = &self.real {
            let number = real.planner.announce(enabled, &tunnel);
            let _ = real.jobs.send(Job::Resolve(Wanted { number, enabled, tunnel, rules }));
        }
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

    /// Asks the firewall about every program that `rules` stand for.
    pub fn load_firewall(&self, live: &mut Live, rules: &[RuleId]) {
        let mut exes: Vec<PathBuf> = rules.iter().filter_map(|id| live.resolved.get(id)).flat_map(|resolved| resolved.exes.iter().cloned()).collect();
        // The connection test's helper leaves through the direct adapter as well.
        exes.extend(probe_exe());
        exes.sort();
        exes.dedup();
        let direct = live.status.internet.as_ref().map(|adapter| (adapter.if_index, adapter.name.clone()));
        if self.send(Job::Firewall { exes, direct }) && live.firewall.ready().is_none() {
            live.firewall = Loadable::Loading;
        }
    }

    /// Asks for the open connections of the excluded processes.
    pub fn load_connections(&self, live: &Live) {
        self.send(Job::Connections(live.status.excluded.iter().map(|process| process.pid).collect()));
    }

    /// Asks Windows for the icon of `exe`, drawn `pixels` wide.
    pub fn load_icon(&self, exe: &Path, pixels: u32) {
        self.send(Job::Icon(exe.to_owned(), pixels));
    }

    pub fn run_test(&self, live: &mut Live) {
        // On a thread of its own: it may wait a minute for an answer, and the worker is needed to
        // put the user's changes into effect.
        if live.test != Loadable::Loading && self.spawn("goosesplit-test", |answer| answer(Outcome::Test(test()))) {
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
            real.cancel.store(true, Ordering::Relaxed);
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
                Outcome::Resolved(resolved) => {
                    let resolved = resolved.into_iter().map(|resolved| (resolved.rule, resolved)).collect();
                    if live.resolved_revision == 0 || live.resolved != resolved {
                        live.resolved = resolved;
                        live.resolved_revision += 1;
                    }
                }
                Outcome::RunningApps(apps) => live.running_apps = Loadable::Ready(apps),
                Outcome::StoreApps(apps) => live.store_apps = Loadable::Ready(apps),
                Outcome::Firewall(Ok(view)) => live.firewall = Loadable::Ready(view),
                Outcome::Firewall(Err(error)) => {
                    live.firewall = Loadable::Idle;
                    live.notices.push((format!("Windows Firewall could not be read: {error}"), true));
                }
                Outcome::Connections(connections) => live.connections = connections,
                Outcome::Icon(exe, pixels, icon) => live.icons.push((exe, pixels, icon)),
                Outcome::Test(result) => live.test = Loadable::Ready(result),
                Outcome::Autostart(Ok(enabled)) => live.autostart = Some(enabled),
                Outcome::Autostart(Err(error)) => live.notices.push((format!("Starting with Windows could not be changed: {error}"), true)),
                Outcome::UpdateChecked { result, manual } => on_update_checked(live, result, manual),
                Outcome::UpdateProgress { done, total } => {
                    if let UpdateState::Downloading { done: so_far, total: expected, .. } = &mut live.update {
                        (*so_far, *expected) = (done, total);
                    }
                }
                Outcome::UpdateDownloaded(Ok((release, installer))) => live.update = UpdateState::Ready { release, installer },
                Outcome::UpdateDownloaded(Err((release, error))) | Outcome::UpdateStarted(Err((release, error))) => {
                    log::warn!("update to {} failed: {error}", release.version);
                    live.notices.push((format!("The update to GooseSplit {} failed: {error}", release.version), true));
                    live.update = UpdateState::Failed { error, release: Some(release) };
                }
                Outcome::UpdateStarted(Ok(release)) => {
                    log::info!("goosesplit: the update helper installs {}; closing", release.version);
                    live.update = UpdateState::Installing(release);
                    live.restart_for_update = true;
                }
            }
        }
    }
}

fn on_update_checked(live: &mut Live, result: Result<Release, String>, manual: bool) {
    match result {
        Ok(release) if is_newer(release.version) => {
            if manual {
                live.notices.push((format!("GooseSplit {} is available.", release.version), false));
            }
            // A download or an installer of the same version stays where it is.
            let same = live.update.release().is_some_and(|known| known.version == release.version);
            if !same || matches!(live.update, UpdateState::Failed { .. }) {
                live.update = UpdateState::Available(release);
            }
        }
        Ok(_) => {
            if manual {
                live.notices.push((format!("GooseSplit {VERSION} is the newest version."), false));
            }
            live.update = UpdateState::UpToDate(SystemTime::now());
        }
        Err(error) => {
            log::warn!("the update check failed: {error}");
            if manual {
                live.notices.push((format!("Could not look for updates: {error}"), true));
            }
            if matches!(live.update, UpdateState::Checking) {
                live.update = UpdateState::Failed { error, release: None };
            }
        }
    }
}

fn probe_exe() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok()?.with_file_name(PROBE_EXE);
    beside.is_file().then_some(beside)
}

fn worker(inbox: &Receiver<Job>, answers: &Sender<Outcome>, planner: &Planner, wake: &(impl Fn(Duration) + Send + Sync)) {
    // What was resolved last, and when it is due again: other jobs must not put that off.
    let mut again: Option<(Instant, Wanted)> = None;
    loop {
        let wait = again.as_ref().map_or(RESOLVE_AGAIN, |(due, _)| due.saturating_duration_since(Instant::now()));
        let received = if wait.is_zero() { Err(RecvTimeoutError::Timeout) } else { inbox.recv_timeout(wait) };
        let job = match received {
            Ok(job) => job,
            // Time to look at the folders again.
            Err(RecvTimeoutError::Timeout) => match again.take() {
                Some((_, wanted)) => Job::Resolve(wanted),
                None => continue,
            },
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let outcome = match job {
            Job::Resolve(wanted) => {
                again = None;
                if !planner.is_latest(wanted.number) {
                    // A newer change waits in the queue.
                    continue;
                }
                let resolved = resolve::resolve(&wanted.rules);
                let mut exes = programs(&wanted.rules, &resolved);
                // The test helper is always excluded, so "Test connection" checks the real thing.
                exes.extend(probe_exe());
                if !planner.apply(wanted.number, Plan { enabled: wanted.enabled, tunnel: wanted.tunnel.clone(), exes }) {
                    continue;
                }
                again = Some((Instant::now() + RESOLVE_AGAIN, wanted));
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
            Job::Icon(exe, pixels) => {
                let icon = apps::exe_icon(&exe, pixels);
                Outcome::Icon(exe, pixels, icon)
            }
            Job::Autostart(None) => Outcome::Autostart(Ok(autostart::is_enabled())),
            Job::Autostart(Some((enabled, minimized))) => Outcome::Autostart(set_autostart(enabled, minimized)),
        };
        if answers.send(outcome).is_err() {
            return;
        }
        wake(Duration::ZERO);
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

#[cfg(test)]
mod tests {
    use super::*;
    use goosesplit_core::{Document, RuleKind};

    #[test]
    fn a_paused_rule_excludes_nothing_although_the_window_knows_its_programs() {
        // Found by review: every rule's programs went to the driver, paused or not, so a paused
        // app kept going around the VPN while the window said "Paused".
        let mut document = Document::default();
        let active = document.active;
        let paused = document.add_rule(active, RuleKind::Exe, r"C:\apps\paused.exe", "").unwrap();
        document.add_rule(active, RuleKind::Exe, r"C:\apps\running.exe", "").unwrap();
        document.set_rule_enabled(paused, false).unwrap();
        let rules = &document.active_profile().rules;
        let resolved = resolve::resolve(rules);
        assert_eq!(resolved.len(), 2);
        assert_eq!(programs(rules, &resolved), [PathBuf::from(r"C:\apps\running.exe")]);
    }

    #[test]
    fn switching_off_does_not_wait_for_a_search_and_an_older_search_cannot_switch_on_again() {
        let plans = Arc::new(Mutex::new(Vec::new()));
        let sent = plans.clone();
        let planner = Planner::new(move |plan| sent.lock().unwrap().push(plan.enabled));
        let on = planner.announce(true, &TunnelSelector::Auto);
        assert!(plans.lock().unwrap().is_empty(), "the programs are not known yet");
        let off = planner.announce(false, &TunnelSelector::Auto);
        assert_eq!(*plans.lock().unwrap(), [false]);
        // The search for the first change ends only now.
        let plan = |enabled| Plan { enabled, ..Plan::default() };
        assert!(!planner.apply(on, plan(true)));
        assert!(planner.apply(off, plan(false)));
        assert_eq!(*plans.lock().unwrap(), [false, false]);
    }
}
