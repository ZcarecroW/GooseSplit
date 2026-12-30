//! Everything the window needs from the system, behind one type, so the frame never blocks.
//!
//! The [`Backend`] owns the driver agent, one thread that turns rules into programs, and one
//! worker thread for the other slow questions (which apps are running, what does the firewall
//! say). Requests return at once; answers arrive in [`Live`] on a later frame. A headless backend
//! answers nothing, which is what the UI tests and the offscreen renderer use.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use goosesplit_core::{Rule, RuleId, RuleKind, TunnelChoice, target_key};
use goosesplit_splitdrv::{Agent, ExcludedProcess, Plan, Status, TunnelSelector};
use goosesplit_winsys::apps::{Rgba, RunningApp, StoreApp};
use goosesplit_winsys::connections::Connection;
use goosesplit_winsys::firewall::{AppReport, Profile, Report};
use goosesplit_winsys::resolve::Resolved;
use goosesplit_winsys::update::{Release, Version};
use goosesplit_winsys::{apps, autostart, connections, firewall, probe, resolve, update};

/// This app's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Download progress is reported in steps of this many bytes.
const PROGRESS_STEP: u64 = 256 * 1024;

/// A rule's programs are looked for again this often: a game update adds some, an app update
/// moves a Store app's.
const RESOLVE_AGAIN: Duration = Duration::from_secs(60);
/// But after a search that took long the pause is this many times as long, so that searching never
/// takes more than half a percent of the time: 150 000 files take a second or two.
const PAUSE_PER_SEARCH: u32 = 200;
/// And never longer than this.
const RESOLVE_AT_LATEST: Duration = Duration::from_secs(10 * 60);
/// Rules that are due within this time are looked at together.
const DUE_TOGETHER: Duration = Duration::from_secs(5);
/// The connection test's helper, beside the app's executable.
const PROBE_EXE: &str = "goosesplit-probe.exe";
/// How long one IP echo service gets to answer the connection test.
const PROBE_TIMEOUT: Duration = Duration::from_secs(6);
/// `CREATE_NO_WINDOW`: the helper is a console program and must not flash a console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Folder of Windows' own packaged components (file pickers, the lock screen), which are no use
/// as rules.
const SYSTEM_APPS: &str = r"\windows\systemapps\";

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
    /// See [`FirewallView::blocked`]. Worked out once: a folder rule can stand for thousands of
    /// programs, and the window asks in every frame.
    blocked: Vec<PathBuf>,
    blocked_by_rules: usize,
}

impl FirewallView {
    pub fn new(report: Report, direct_profile: Option<Profile>, direct_adapter: Option<String>) -> Self {
        let mut view = Self { report, direct_profile, direct_adapter, blocked: Vec::new(), blocked_by_rules: 0 };
        if let Some(profile) = direct_profile {
            let strict = view.needs_rules();
            let stopped = |app: &&AppReport| if strict { !app.allowed_on(profile) } else { app.blocks_on(profile) };
            view.blocked = view.report.apps.iter().filter(stopped).map(|app| app.exe.clone()).collect();
            view.blocked_by_rules = view.blocked.iter().filter(|exe| !is_probe(exe)).count();
        }
        view
    }

    /// Whether outbound connections need an allow rule on the direct adapter's profile.
    pub fn needs_rules(&self) -> bool {
        self.direct_profile.is_some_and(|wanted| {
            self.report.profiles.iter().any(|state| state.profile == wanted && state.firewall_enabled && state.outbound_blocked_by_default)
        })
    }

    /// The programs Windows Firewall will block on the direct connection: with outbound blocked
    /// by default, those without an allow rule; otherwise only those with a block rule.
    pub fn blocked(&self) -> &[PathBuf] {
        &self.blocked
    }

    /// How many of the blocked programs the user's rules name: not the connection test's helper.
    pub fn blocked_by_rules(&self) -> usize {
        self.blocked_by_rules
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
    pub resolved: HashMap<RuleId, Arc<Resolved>>,
    /// Counts every change of `resolved`. Zero: the rules were not looked at yet.
    pub resolved_revision: u64,
    /// The rules that stand for a program, by the program's [`exe_key`].
    rules_of: HashMap<String, Vec<RuleId>>,
    /// Which of the excluded processes (by their place in `status.excluded`) run a rule's programs.
    running: HashMap<RuleId, Vec<usize>>,
    pub running_apps: Loadable<Arc<[RunningApp]>>,
    pub store_apps: Loadable<Arc<[StoreApp]>>,
    pub connections: Vec<Connection>,
    pub firewall: Loadable<Arc<FirewallView>>,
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

impl Live {
    /// Takes in what the driver agent says.
    pub fn set_status(&mut self, status: Status) {
        self.status = status;
        self.match_processes();
    }

    /// Takes in what the rules stand for now.
    pub fn set_resolved(&mut self, resolved: impl IntoIterator<Item = Arc<Resolved>>) {
        self.resolved = resolved.into_iter().map(|resolved| (resolved.rule, resolved)).collect();
        self.resolved_revision += 1;
        self.rules_of.clear();
        for resolved in self.resolved.values() {
            for exe in &resolved.exes {
                self.rules_of.entry(exe_key(exe)).or_default().push(resolved.rule);
            }
        }
        self.match_processes();
    }

    /// Finds each rule's processes. Once per change rather than per frame and rule: a folder rule
    /// can stand for thousands of programs.
    fn match_processes(&mut self) {
        self.running.clear();
        for (place, process) in self.status.excluded.iter().enumerate() {
            for rule in self.rules_of.get(&exe_key(&process.image)).into_iter().flatten() {
                self.running.entry(*rule).or_default().push(place);
            }
        }
    }

    /// The excluded processes that run one of the rule's programs.
    pub fn running(&self, rule: RuleId) -> Vec<&ExcludedProcess> {
        self.running.get(&rule).into_iter().flatten().filter_map(|place| self.status.excluded.get(*place)).collect()
    }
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
fn programs(rules: &[Rule], resolved: &[Arc<Resolved>]) -> Vec<PathBuf> {
    let active: HashSet<RuleId> = rules.iter().filter(|rule| rule.enabled).map(|rule| rule.id).collect();
    resolved.iter().filter(|resolved| active.contains(&resolved.rule)).flat_map(|resolved| resolved.exes.iter().cloned()).collect()
}

/// What a rule names, whichever profile it is in: its kind and the key of its target.
type Subject = (RuleKind, String);

fn subject(rule: &Rule) -> Subject {
    (rule.kind, target_key(&rule.target))
}

/// How program paths are compared: Windows does not tell upper from lower case.
fn exe_key(exe: &Path) -> String {
    target_key(&exe.to_string_lossy())
}

/// Hands plans to the driver agent in the order the user made the changes.
///
/// Finding the programs behind the rules can take a while (a large folder, a sleeping disk). What
/// the user takes out of the exclusion must not wait for it: switching off is passed on at once,
/// and so is the last plan without the programs of a rule that was paused, removed or left behind
/// in another profile. What comes in waits for the search. A search that was started before a
/// change and ends after it no longer counts.
struct Planner {
    progress: Mutex<Progress>,
    /// Where the connection test's helper is, if it is there at all. It stays in every plan: with
    /// an empty one the agent would close the default route it opened, only to open it again.
    helper: Option<PathBuf>,
    send: Box<dyn Fn(Plan) + Send + Sync>,
}

#[derive(Default)]
struct Progress {
    /// The number of the newest change.
    latest: u64,
    /// The plan the agent has.
    sent: Option<Plan>,
    /// What the last finished search found, by what the rules name: another profile may hold the
    /// same app under another id.
    found: HashMap<Subject, Arc<Resolved>>,
}

impl Progress {
    /// The plan the agent has, less every program that no rule of `rules` in effect is known to
    /// stand for. `None` when nothing goes away. Asks Windows nothing: it runs in a frame.
    fn reduced(&self, tunnel: &TunnelSelector, rules: &[Rule], helper: Option<&Path>) -> Option<Plan> {
        let sent = self.sent.as_ref().filter(|sent| sent.enabled)?;
        let mut keep: HashSet<String> = helper.map(exe_key).into_iter().collect();
        for rule in rules.iter().filter(|rule| rule.enabled) {
            match rule.kind {
                RuleKind::Exe => drop(keep.insert(target_key(&rule.target))),
                _ => keep.extend(self.found.get(&subject(rule)).into_iter().flat_map(|found| &found.exes).map(|exe| exe_key(exe))),
            }
        }
        let exes: Vec<PathBuf> = sent.exes.iter().filter(|exe| keep.contains(&exe_key(exe))).cloned().collect();
        (exes.len() < sent.exes.len()).then(|| Plan { enabled: true, tunnel: tunnel.clone(), exes })
    }
}

impl Planner {
    fn new(helper: Option<PathBuf>, send: impl Fn(Plan) + Send + Sync + 'static) -> Self {
        Self { progress: Mutex::default(), helper, send: Box::new(send) }
    }

    fn lock(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Takes note of a change, passes on at once what it takes out, and returns its number.
    fn announce(&self, enabled: bool, tunnel: &TunnelSelector, rules: &[Rule]) -> u64 {
        let mut progress = self.lock();
        progress.latest += 1;
        let now = if enabled {
            progress.reduced(tunnel, rules, self.helper.as_deref())
        } else {
            Some(Plan { enabled, tunnel: tunnel.clone(), exes: Vec::new() })
        };
        if let Some(plan) = now {
            self.pass_on(&mut progress, plan);
        }
        progress.latest
    }

    fn is_latest(&self, number: u64) -> bool {
        self.lock().latest == number
    }

    /// Passes the finished plan on, made from what was `resolved` for `rules`, unless the user has
    /// changed something since.
    fn apply(&self, number: u64, plan: Plan, rules: &[Rule], resolved: &[Arc<Resolved>]) -> bool {
        let mut progress = self.lock();
        let current = progress.latest == number;
        if current {
            progress.found = rules.iter().map(subject).zip(resolved.iter().cloned()).collect();
            self.pass_on(&mut progress, plan);
        }
        current
    }

    /// Under the lock, so that the agent gets the plans in this order.
    fn pass_on(&self, progress: &mut Progress, plan: Plan) {
        progress.sent = Some(plan.clone());
        (self.send)(plan);
    }
}

enum Job {
    RunningApps,
    StoreApps,
    Firewall { exes: Vec<PathBuf>, direct: Option<(u32, String)> },
    Connections(HashSet<u32>),
    Icon(PathBuf, u32),
    Autostart(Option<(bool, bool)>),
}

enum Outcome {
    Resolved(Vec<Arc<Resolved>>),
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
    /// For the resolver thread, which has nothing else to do: the user's changes must not wait
    /// behind a list of Store apps or a screenful of icons.
    wanted: Sender<Wanted>,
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

    /// Starts the driver agent, the resolver and the worker. `wake` is called from other threads whenever
    /// something new is ready, to ask for a frame within the time it is given (zero: now).
    pub fn start(wake: impl Fn(Duration) + Send + Sync + Clone + 'static) -> Self {
        let status_wake = wake.clone();
        let agent = Arc::new(Agent::spawn(goosesplit_splitdrv::service::shipped_file(), move || status_wake(STATUS_REPAINT_AFTER)));
        let (wanted, changes) = mpsc::channel();
        let (jobs, inbox) = mpsc::channel();
        let (answers, outcomes) = mpsc::channel();
        let plan_agent = agent.clone();
        let planner = Arc::new(Planner::new(beside_app(PROBE_EXE), move |plan| plan_agent.set_plan(plan)));
        let (resolver_planner, resolver_answers, resolver_wake) = (planner.clone(), answers.clone(), wake.clone());
        let resolver = std::thread::Builder::new()
            .name("goosesplit-resolver".to_owned())
            .spawn(move || resolver(&changes, &resolver_answers, &resolver_planner, &resolver_wake));
        if let Err(error) = resolver {
            log::error!("the resolver thread could not be started: {error}");
        }
        let (worker_answers, worker_wake) = (answers.clone(), wake.clone());
        let worker = std::thread::Builder::new().name("goosesplit-worker".to_owned()).spawn(move || worker(&inbox, &worker_answers, &worker_wake));
        if let Err(error) = worker {
            log::error!("the worker thread could not be started: {error}");
        }
        let real = Real { agent, planner, wanted, jobs, answers, outcomes, wake: Arc::new(wake), cancel: Arc::default(), seen: None };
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

    /// The driver agent. Its [`Agent::shutdown`] resets the driver whoever calls it, so a way out
    /// that cannot reach the backend can still leave the driver as it was found.
    pub fn agent(&self) -> Option<Arc<Agent>> {
        self.real.as_ref().map(|real| real.agent.clone())
    }

    /// Hands over what the configuration says now. The resolver finds the programs behind the
    /// rules and gives the driver agent its plan.
    pub fn set_rules(&self, enabled: bool, tunnel: &TunnelChoice, rules: Vec<Rule>) {
        let tunnel = match tunnel {
            TunnelChoice::Auto => TunnelSelector::Auto,
            TunnelChoice::Adapter(name) => TunnelSelector::Named(name.clone()),
        };
        if let Some(real) = &self.real {
            let number = real.planner.announce(enabled, &tunnel, &rules);
            let _ = real.wanted.send(Wanted { number, enabled, tunnel, rules });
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
        // On a thread of its own: it may wait a minute for an answer, and the worker is needed for
        // everything else the window asks.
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
            live.set_status(real.agent.status());
            real.seen = Some(generation);
        }
        while let Ok(outcome) = real.outcomes.try_recv() {
            match outcome {
                Outcome::Resolved(resolved) => live.set_resolved(resolved),
                Outcome::RunningApps(apps) => live.running_apps = Loadable::Ready(apps.into()),
                Outcome::StoreApps(apps) => live.store_apps = Loadable::Ready(apps.into()),
                Outcome::Firewall(Ok(view)) => live.firewall = Loadable::Ready(Arc::new(view)),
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

/// The path of `name` in the app's own folder, whether or not it is there.
fn beside_app(name: &str) -> Option<PathBuf> {
    std::env::current_exe().ok().map(|exe| exe.with_file_name(name))
}

fn probe_exe() -> Option<PathBuf> {
    beside_app(PROBE_EXE).filter(|exe| exe.is_file())
}

fn is_probe(exe: &Path) -> bool {
    exe.file_name().is_some_and(|name| name.eq_ignore_ascii_case(PROBE_EXE))
}

/// What a rule was found to stand for, and when to look again.
struct Found {
    resolved: Arc<Resolved>,
    due: Instant,
}

/// How long the result of a search that `took` so long is good for. Waiting for a network or a disk
/// that did not answer is no search: it may be there in a moment.
fn pause_after(took: Duration, missing: bool) -> Duration {
    if missing { RESOLVE_AGAIN } else { took.saturating_mul(PAUSE_PER_SEARCH).clamp(RESOLVE_AGAIN, RESOLVE_AT_LATEST) }
}

/// Remembers what the rules stand for, each until it is due: a change of one rule does not search
/// the folders of the others again, and a large folder does not hold up a small one.
#[derive(Default)]
struct Finder {
    found: HashMap<Subject, Found>,
}

impl Finder {
    /// What each of `rules` stands for, in their order. Asks `search` about those that are new or due.
    fn find(&mut self, rules: &[Rule], search: impl Fn(&Rule) -> Resolved) -> Vec<Arc<Resolved>> {
        let mut known = std::mem::take(&mut self.found);
        let find = |rule: &Rule| {
            let subject = subject(rule);
            // An imported configuration can name the same folder twice.
            let found = match known.remove(&subject).or_else(|| self.found.remove(&subject)) {
                Some(found) if found.due > Instant::now() + DUE_TOGETHER => {
                    // Another profile knows the same app under another id.
                    let same = found.resolved.rule == rule.id;
                    let resolved = if same { found.resolved } else { Arc::new(Resolved { rule: rule.id, ..(*found.resolved).clone() }) };
                    Found { resolved, due: found.due }
                }
                _ => {
                    let started = Instant::now();
                    let resolved = Arc::new(search(rule));
                    let due = Instant::now() + pause_after(started.elapsed(), resolved.missing);
                    Found { resolved, due }
                }
            };
            let resolved = found.resolved.clone();
            self.found.insert(subject, found);
            resolved
        };
        rules.iter().map(find).collect()
    }

    fn next_due(&self) -> Option<Instant> {
        self.found.values().map(|found| found.due).min()
    }
}

/// Turns the rules into programs after every change, and again when they are due.
fn resolver(changes: &Receiver<Wanted>, answers: &Sender<Outcome>, planner: &Planner, wake: &(impl Fn(Duration) + Send + Sync)) {
    let mut finder = Finder::default();
    // What was asked last, to look at it again, and what the window knows.
    let mut last: Option<Wanted> = None;
    let mut told: Option<Vec<Arc<Resolved>>> = None;
    loop {
        let received = match finder.next_due().filter(|_| last.is_some()) {
            Some(due) => changes.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => changes.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let wanted = match received {
            Ok(wanted) => wanted,
            Err(RecvTimeoutError::Timeout) => match last.take() {
                Some(wanted) => wanted,
                None => continue,
            },
            Err(RecvTimeoutError::Disconnected) => return,
        };
        last = None;
        if !planner.is_latest(wanted.number) {
            // A newer change waits in the queue.
            continue;
        }
        let resolved = finder.find(&wanted.rules, resolve::resolve);
        let mut exes = programs(&wanted.rules, &resolved);
        // The test helper is always excluded, so "Test connection" checks the real thing.
        exes.extend(probe_exe());
        let plan = Plan { enabled: wanted.enabled, tunnel: wanted.tunnel.clone(), exes };
        if !planner.apply(wanted.number, plan, &wanted.rules, &resolved) {
            continue;
        }
        last = Some(wanted);
        // Mostly everything is as it was, and the window need not draw for that.
        if told.as_ref() != Some(&resolved) {
            told = Some(resolved.clone());
            if answers.send(Outcome::Resolved(resolved)).is_err() {
                return;
            }
            wake(Duration::ZERO);
        }
    }
}

/// Answers the other questions, one after the other, until the backend is gone.
fn worker(inbox: &Receiver<Job>, answers: &Sender<Outcome>, wake: &(impl Fn(Duration) + Send + Sync)) {
    for job in inbox {
        let outcome = match job {
            Job::RunningApps => Outcome::RunningApps(apps::running_apps()),
            Job::StoreApps => {
                let mut found = apps::store_apps();
                found.retain(|app| !app.install_dir.to_string_lossy().to_lowercase().contains(SYSTEM_APPS));
                Outcome::StoreApps(found)
            }
            Job::Firewall { exes, direct } => Outcome::Firewall(firewall::inspect(&exes).map(|report| {
                let profile = direct.as_ref().and_then(|(index, _)| firewall::adapter_profile(*index));
                FirewallView::new(report, profile, direct.map(|(_, name)| name))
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
    use goosesplit_core::Document;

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
        let resolved: Vec<_> = rules.iter().map(resolve::resolve).map(Arc::new).collect();
        assert_eq!(resolved.len(), 2);
        assert_eq!(programs(rules, &resolved), [PathBuf::from(r"C:\apps\running.exe")]);
    }

    fn rule(id: u64, kind: RuleKind, target: &str, enabled: bool) -> Rule {
        Rule { id: RuleId(id), kind, target: target.to_owned(), name: String::new(), enabled }
    }

    #[test]
    fn only_new_and_due_rules_are_searched_and_slow_ones_less_often() {
        // Found by measuring: a rule for a folder with 150 000 files was searched for 1.7 s every minute.
        let asked = std::cell::RefCell::new(Vec::new());
        let search = |rule: &Rule| {
            asked.borrow_mut().push(rule.id.0);
            Resolved { rule: rule.id, exes: vec![PathBuf::from(&rule.target).join("a.exe")], problem: None, missing: false }
        };
        let mut finder = Finder::default();
        let games = rule(1, RuleKind::Folder, r"D:\games", true);
        finder.find(std::slice::from_ref(&games), search);
        finder.find(&[games, rule(2, RuleKind::Folder, r"D:\tools", true)], search);
        assert_eq!(asked.take(), [1, 2], "a change searches only what is new");
        // Another profile with the same folder: known, but under its own id.
        let found = finder.find(&[rule(7, RuleKind::Folder, "d:/Games/", true)], search);
        assert_eq!((asked.take(), found[0].rule, found[0].exes.len()), (vec![], RuleId(7), 1));
        finder.found.values_mut().for_each(|found| found.due = Instant::now());
        finder.find(&[rule(7, RuleKind::Folder, r"D:\games", true)], search);
        assert_eq!(asked.take(), [7], "it was due");

        let twice = [rule(7, RuleKind::Folder, r"D:\games", true), rule(8, RuleKind::Folder, r"D:\games", true)];
        finder.find(&twice, search);
        assert!(asked.take().is_empty(), "the same folder under two rules is searched once");

        assert_eq!(pause_after(Duration::from_millis(5), false), RESOLVE_AGAIN);
        assert_eq!(pause_after(Duration::from_millis(1700), false), Duration::from_secs(340));
        assert_eq!(pause_after(Duration::from_secs(60), false), RESOLVE_AT_LATEST);
        // Found by review: a network drive that was not there yet at sign-in would have waited ten minutes.
        assert_eq!(pause_after(Duration::from_secs(20), true), RESOLVE_AGAIN);
    }

    #[test]
    fn a_process_belongs_to_its_rule_however_windows_spells_the_path() {
        // The driver reports paths in lower case, umlauts too: such an app was excluded, but shown as not running.
        let mut live = Live::default();
        let resolved = |id, exes: &[&str]| {
            Arc::new(Resolved { rule: RuleId(id), exes: exes.iter().map(PathBuf::from).collect(), problem: None, missing: false })
        };
        live.set_resolved([resolved(1, &[r"C:\Spiele\ÄRGER\Übung.exe", r"C:\Spiele\b.exe"]), resolved(2, &[r"C:\spiele\b.exe"]), resolved(3, &[])]);
        let process = |pid, image: &str| ExcludedProcess { pid, image: PathBuf::from(image), inherited: false };
        let excluded = vec![process(10, r"C:\spiele\ärger\übung.exe"), process(11, r"C:\spiele\b.exe"), process(12, r"C:\other.exe")];
        live.set_status(Status { excluded, ..Status::default() });
        let pids = |id| live.running(RuleId(id)).iter().map(|process| process.pid).collect::<Vec<_>>();
        assert_eq!((pids(1), pids(2), pids(3)), (vec![10, 11], vec![11], vec![]));
    }

    /// A planner whose plans land in the list beside it.
    fn planner() -> (Planner, Arc<Mutex<Vec<Plan>>>) {
        let plans = Arc::new(Mutex::new(Vec::new()));
        let sent = plans.clone();
        (Planner::new(Some(PathBuf::from(r"C:\app\probe.exe")), move |plan| sent.lock().unwrap().push(plan)), plans)
    }

    #[test]
    fn switching_off_does_not_wait_for_a_search_and_an_older_search_cannot_switch_on_again() {
        let (planner, plans) = planner();
        let sent = || plans.lock().unwrap().iter().map(|plan| plan.enabled).collect::<Vec<_>>();
        let on = planner.announce(true, &TunnelSelector::Auto, &[]);
        assert!(sent().is_empty(), "the programs are not known yet");
        let off = planner.announce(false, &TunnelSelector::Auto, &[]);
        assert_eq!(sent(), [false]);
        // The search for the first change ends only now.
        let plan = |enabled| Plan { enabled, ..Plan::default() };
        assert!(!planner.apply(on, plan(true), &[], &[]));
        assert!(planner.apply(off, plan(false), &[], &[]));
        assert_eq!(sent(), [false, false]);
    }

    #[test]
    fn what_a_change_takes_out_does_not_wait_for_a_search_and_what_stays_is_not_dropped() {
        let (planner, plans) = planner();
        let games = [r"D:\games\a.exe", r"D:\games\b.exe"];
        let announce = |rules: &[Rule]| planner.announce(true, &TunnelSelector::Auto, rules);
        let last = || plans.lock().unwrap().last().unwrap().exes.iter().map(|exe| exe.display().to_string()).collect::<Vec<_>>();
        let count = || plans.lock().unwrap().len();

        let rules = [rule(1, RuleKind::Folder, r"D:\games", true), rule(2, RuleKind::Exe, r"C:\apps\browser.exe", true)];
        let first = announce(&rules);
        assert_eq!(count(), 0, "nothing is known before the first search");
        let found = |rule: &Rule, exes: &[&str]| {
            Arc::new(Resolved { rule: rule.id, exes: exes.iter().map(PathBuf::from).collect(), problem: None, missing: false })
        };
        let resolved = [found(&rules[0], &games), found(&rules[1], &[r"C:\apps\browser.exe"])];
        let mut exes = programs(&rules, &resolved);
        exes.push(PathBuf::from(r"C:\app\probe.exe"));
        assert!(planner.apply(first, Plan { enabled: true, exes, ..Plan::default() }, &rules, &resolved));

        // Another profile: the same folder under another id and spelling, no browser, a new app.
        announce(&[rule(7, RuleKind::Folder, "d:/Games/", true), rule(8, RuleKind::Exe, r"C:\apps\new.exe", true)]);
        assert_eq!((count(), last()), (2, vec![games[0].to_owned(), games[1].to_owned(), r"C:\app\probe.exe".to_owned()]));
        // Adding or resuming takes nothing out: it waits for the search.
        announce(&[rule(1, RuleKind::Folder, r"D:\games", true), rule(2, RuleKind::Exe, r"C:\apps\browser.exe", true)]);
        assert_eq!(count(), 2);
        // With every rule paused the test helper is left.
        announce(&[rule(1, RuleKind::Folder, r"D:\games", false)]);
        assert_eq!((count(), last()), (3, vec![r"C:\app\probe.exe".to_owned()]));
    }
}
