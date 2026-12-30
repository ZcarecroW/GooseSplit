//! The agent: one thread that keeps the driver in step with what the user wants and with the
//! network, and tells everyone else what is going on.
//!
//! The owner hands it a [`Plan`] (on or off, which adapter is the tunnel, which programs) and
//! reads a [`Status`]. Nothing here blocks the caller: every method only sends a message.
//!
//! Shutting down resets the driver, which removes its filters: without the agent nobody would
//! update the addresses, so the driver must not stay engaged.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use crate::driver::{self, Addresses, Device, Event, OpenError, State, Waited};
use crate::net::{self, Adapter, TunnelSelector};
use crate::paths::{self, Volumes};
use crate::service::{self, ServiceError, ServiceState};
use crate::win::{self, Handle};
use crate::{is_elevated, sublayers};

/// Log lines kept for the UI.
const LOG_LINES: usize = 500;
/// The network is looked at this often even when Windows reports no change.
const POLL: Duration = Duration::from_secs(5);
/// After a failure the driver is tried again this often.
const RETRY: Duration = Duration::from_secs(10);
/// The device paths of an unchanged plan are looked up again this often: a link, a drive letter
/// or a network share behind them may have changed. Not on every pass, because each lookup opens
/// the program's file, and a folder rule can stand for thousands.
const LOOK_UP_AGAIN: Duration = Duration::from_secs(60);

/// What the user wants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The main switch.
    pub enabled: bool,
    pub tunnel: TunnelSelector,
    /// The programs to exclude, as full `C:\…` paths. Their child processes follow them.
    pub exes: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DriverState {
    #[default]
    Unknown,
    /// This process has no administrator rights; the driver cannot be reached.
    NeedsElevation,
    NotInstalled,
    /// Another product has the same driver loaded.
    Conflict(String),
    /// Loaded and idle: nothing to exclude, or no VPN connection.
    Ready,
    /// Excluding the configured programs.
    Engaged,
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    /// One of very many: a program that was started by an excluded one. A full log drops these first,
    /// and they stay out of the log file.
    Detail,
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
    /// Its place among all lines ever logged, counted from zero. A reader that has seen
    /// [`Status::logged`] lines has not seen those numbered from there on.
    pub number: u64,
    pub time: SystemTime,
    pub level: LogLevel,
    pub text: String,
}

/// A process whose traffic goes around the tunnel right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExcludedProcess {
    pub pid: u32,
    /// The program's path, with a drive letter where it has one.
    pub image: PathBuf,
    /// Excluded because its parent is, not because a rule names it.
    pub inherited: bool,
}

/// Everything the UI and the CLI show about the driver and the network.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub elevated: bool,
    pub driver: DriverState,
    /// Every adapter that is up, for the adapter picker.
    pub adapters: Vec<Adapter>,
    pub tunnel: Option<Adapter>,
    /// The adapter excluded apps leave through.
    pub internet: Option<Adapter>,
    /// How many programs the driver was told to exclude.
    pub configured: usize,
    /// Programs of the plan whose path could not be turned into a device path, with the reason.
    pub skipped: Vec<(PathBuf, String)>,
    pub excluded: Vec<ExcludedProcess>,
    /// Oldest first, but not all of them: a full log drops details before other lines.
    pub log: VecDeque<LogLine>,
    /// How many lines were ever logged, dropped ones included.
    pub logged: u64,
    /// How many requests to install or remove the driver have been carried out or have failed.
    pub actions_done: u64,
}

#[derive(Clone)]
enum Request {
    Plan(Plan),
    Refresh,
    NetworkChanged,
    Install,
    Remove,
    Event(Event),
    Shutdown,
}

/// What the agent shares with its owner.
struct Shared {
    status: Mutex<Status>,
    /// Counts every change of `status`, so a reader can tell cheaply whether to look again.
    generation: AtomicU64,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Status> {
        // A panic while the lock was held leaves plain data behind; keep serving it.
        self.status.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        self.update_if(|status| {
            change(status);
            true
        });
    }

    /// Like [`Shared::update`], but nobody is told when `change` says it changed nothing.
    fn update_if(&self, change: impl FnOnce(&mut Status) -> bool) {
        if change(&mut self.lock()) {
            self.generation.fetch_add(1, Ordering::Relaxed);
            (self.wake)();
        }
    }

    fn log(&self, level: LogLevel, text: impl Into<String>) {
        let text = text.into();
        match level {
            LogLevel::Detail => log::debug!("{text}"),
            LogLevel::Info => log::info!("{text}"),
            LogLevel::Warning => log::warn!("{text}"),
            LogLevel::Error => log::error!("{text}"),
        }
        self.update(|status| {
            keep_line(&mut status.log, LogLine { number: status.logged, time: SystemTime::now(), level, text });
            status.logged += 1;
        });
    }
}

/// The handle to the agent thread. Dropping it shuts the agent down and resets the driver.
pub struct Agent {
    requests: Sender<Request>,
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Agent {
    /// Starts the agent. `driver_file` is the shipped `mullvad-split-tunnel.sys`, used when the
    /// driver is installed; `wake` is called (from the agent's thread) whenever the status changed.
    pub fn spawn(driver_file: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (requests, inbox) = mpsc::channel();
        let shared = Arc::new(Shared { status: Mutex::new(Status::default()), generation: AtomicU64::new(0), wake: Box::new(wake) });
        let worker = Worker::new(driver_file, shared.clone(), requests.clone());
        let thread = std::thread::Builder::new().name("goosesplit-agent".to_owned()).spawn(move || worker.run(&inbox)).ok();
        if thread.is_none() {
            shared.log(LogLevel::Error, "The driver agent could not be started.");
        }
        Self { requests, shared, thread: Mutex::new(thread) }
    }

    /// Stops the agent and waits until it has reset the driver. Call before the process exits:
    /// a driver left engaged would keep redirecting with addresses nobody updates any more.
    /// Later calls, and later requests, do nothing.
    pub fn shutdown(&self) {
        let _ = self.requests.send(Request::Shutdown);
        let thread = self.thread.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }

    pub fn set_plan(&self, plan: Plan) {
        let _ = self.requests.send(Request::Plan(plan));
    }

    /// Looks at the driver and the network again now.
    pub fn refresh(&self) {
        let _ = self.requests.send(Request::Refresh);
    }

    /// Installs and starts the driver. Needs administrator rights; the outcome shows in the status.
    pub fn install_driver(&self) {
        let _ = self.requests.send(Request::Install);
    }

    /// Resets, unloads and removes the driver.
    pub fn remove_driver(&self) {
        let _ = self.requests.send(Request::Remove);
    }

    pub fn status(&self) -> Status {
        self.shared.lock().clone()
    }

    /// Changes whenever [`Agent::status`] would return something new.
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Relaxed)
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The open driver with the thread that reads its events.
struct Attached {
    device: Arc<Device>,
    quit: Arc<Handle>,
    events: Option<JoinHandle<()>>,
}

impl Attached {
    /// Stops the event thread. The device handle closes when the last reference is dropped.
    fn detach(mut self) {
        win::signal(&self.quit);
        if let Some(events) = self.events.take() {
            let _ = events.join();
        }
    }
}

/// An adapter on which this agent cleared "ignore default routes" for one address family.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OpenedRoute {
    if_index: u32,
    v6: bool,
    /// The VPN connections (interface indexes) the flag was set for. Once all of them have ended,
    /// Windows has cleared the flag itself.
    owners: Vec<u32>,
}

/// The connections Windows ignores the default routes of other adapters for: those of its own
/// VPN client, whether or not one of them is the selected tunnel. Without any, the tunnel is all
/// there is to go by.
fn route_owners(adapters: &[Adapter], tunnel: &Adapter) -> Vec<u32> {
    let windows_vpns: Vec<u32> = adapters.iter().filter(|adapter| adapter.windows_vpn).map(|adapter| adapter.if_index).collect();
    if windows_vpns.is_empty() { vec![tunnel.if_index] } else { windows_vpns }
}

/// The routes (adapter, IPv6?) that connections moved to `internet` use, given the addresses the
/// driver gets. Its IPv4 address in IPv6 form travels on IPv4 routes, so the IPv6 ones stay closed.
fn needed_routes(internet: &Adapter, addresses: &Addresses) -> Vec<(u32, bool)> {
    let v4 = addresses.internet_v4.is_some();
    let v6 = addresses.internet_v6.is_some_and(|ip| ip.to_ipv4_mapped().is_none());
    [(v4, false), (v6, true)].into_iter().filter(|(used, _)| *used).map(|(_, v6)| (internet.if_index, v6)).collect()
}

/// Splits the opened routes into those to keep open and those to close again. A route whose VPN
/// connections have all ended is in neither: closing it now would cut the adapter off.
fn settle_routes(opened: Vec<OpenedRoute>, needed: &[(u32, bool)], adapters: &[Adapter]) -> (Vec<OpenedRoute>, Vec<OpenedRoute>) {
    opened
        .into_iter()
        .filter(|route| adapters.iter().any(|adapter| route.owners.contains(&adapter.if_index)))
        .partition(|route| needed.contains(&(route.if_index, route.v6)))
}

/// The plan's programs as the driver names them.
struct Programs {
    device_paths: Vec<OsString>,
    /// Programs without a device path, with the reason.
    skipped: Vec<(PathBuf, String)>,
    looked_up: Instant,
}

impl Programs {
    fn look_up(exes: &[PathBuf]) -> Self {
        let (mut device_paths, mut skipped) = (Vec::new(), Vec::new());
        for exe in exes {
            match paths::device_path(exe) {
                Ok(path) => device_paths.push(path),
                Err(error) => skipped.push((exe.clone(), error.to_string())),
            }
        }
        device_paths.sort();
        device_paths.dedup();
        Self { device_paths, skipped, looked_up: Instant::now() }
    }
}

/// Takes the requests for a pass that follow each other in the inbox, so that one pass answers
/// them all: a VPN that connects is reported many times over. Returns whether one of them came
/// from the user, and the first other request, which was taken out too and is next in turn.
fn fold_passes(inbox: &Receiver<Request>) -> (bool, Option<Request>) {
    let mut asked = false;
    loop {
        match inbox.try_recv() {
            Ok(Request::Refresh) => asked = true,
            Ok(Request::NetworkChanged) => {}
            Ok(other) => return (asked, Some(other)),
            Err(_) => return (asked, None),
        }
    }
}

/// Adds a line to a log of at most [`LOG_LINES`]. When it is full the oldest detail goes, and only
/// without one the oldest line: a build in an excluded terminal starts hundreds of programs a
/// minute, which pushed out when the VPN connected and what went wrong.
fn keep_line(log: &mut VecDeque<LogLine>, line: LogLine) {
    if log.len() >= LOG_LINES {
        let oldest = log.iter().position(|line| line.level == LogLevel::Detail).unwrap_or(0);
        log.remove(oldest);
    }
    log.push_back(line);
}

/// Stores `value` and says whether it is a new one.
fn replace<T: PartialEq>(slot: &mut T, value: T) -> bool {
    let changed = *slot != value;
    *slot = value;
    changed
}

struct Worker {
    driver_file: PathBuf,
    shared: Arc<Shared>,
    requests: Sender<Request>,
    plan: Plan,
    /// The plan's programs, until they have to be looked up again.
    programs: Option<Programs>,
    /// When the driver and the network are looked at next, whatever else happens until then.
    next_pass: Instant,
    attached: Option<Attached>,
    /// What the driver was last told, to tell it only about changes.
    applied_paths: Vec<OsString>,
    applied_addresses: Option<Addresses>,
    excluded: BTreeMap<u32, ExcludedProcess>,
    volumes: Volumes,
    /// Where this agent cleared "ignore default routes", to set it again when nothing is excluded
    /// any more.
    opened_routes: Vec<OpenedRoute>,
    /// Whether the file of a driver that was running already has been checked.
    file_checked: bool,
    /// The last failure that was logged, so a problem that stays is reported once.
    last_failure: Option<String>,
    /// The same for a default route that could not be made usable, which is tried on every pass.
    last_route_failure: Option<String>,
}

impl Worker {
    fn new(driver_file: PathBuf, shared: Arc<Shared>, requests: Sender<Request>) -> Self {
        Self {
            driver_file,
            shared,
            requests,
            plan: Plan::default(),
            programs: None,
            next_pass: Instant::now(),
            attached: None,
            applied_paths: Vec::new(),
            applied_addresses: None,
            excluded: BTreeMap::new(),
            volumes: Volumes::load(),
            opened_routes: Vec::new(),
            file_checked: false,
            last_failure: None,
            last_route_failure: None,
        }
    }

    fn run(mut self, inbox: &Receiver<Request>) {
        let _watch = net::Watch::start(self.requests.clone(), Request::NetworkChanged);
        self.shared.update(|status| status.elevated = is_elevated());
        self.sync();
        let mut next_request = None;
        loop {
            let request = match next_request.take() {
                Some(request) => Ok(request),
                None => inbox.recv_timeout(self.next_pass.saturating_duration_since(Instant::now())),
            };
            match request {
                // The pass is due: see below.
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) | Ok(Request::Shutdown) => break,
                Ok(Request::Plan(plan)) => {
                    if plan != self.plan {
                        self.plan = plan;
                        self.programs = None;
                        self.sync();
                    }
                }
                Ok(request @ (Request::Refresh | Request::NetworkChanged)) => {
                    let (asked, other) = fold_passes(inbox);
                    next_request = other;
                    if asked || matches!(request, Request::Refresh) {
                        self.programs = None;
                    }
                    self.sync();
                }
                Ok(Request::Install) => {
                    self.install();
                    self.shared.update(|status| status.actions_done += 1);
                }
                Ok(Request::Remove) => {
                    self.remove();
                    self.shared.update(|status| status.actions_done += 1);
                }
                Ok(Request::Event(event)) => self.on_event(event),
            }
            // Also after a request: driver events can come so often that the inbox is never quiet.
            if Instant::now() >= self.next_pass {
                self.sync();
            }
        }
        self.release();
    }

    fn fail(&mut self, text: String) {
        if self.last_failure.as_deref() != Some(text.as_str()) {
            self.shared.log(LogLevel::Error, text.clone());
            self.last_failure = Some(text.clone());
        }
        self.shared.update(|status| status.driver = DriverState::Failed(text));
        self.next_pass = Instant::now() + RETRY;
    }

    fn install(&mut self) {
        if !is_elevated() {
            return self.fail("Installing the driver needs administrator rights.".to_owned());
        }
        self.shared
            .log(LogLevel::Info, format!("Installing the split tunnel driver {} from {}", service::DRIVER_VERSION, self.driver_file.display()));
        match service::install(&self.driver_file) {
            Ok(()) => {
                self.shared.log(LogLevel::Info, "The driver is installed and running.");
                self.last_failure = None;
                self.sync();
            }
            Err(error) => self.fail(format!("The driver could not be installed: {error}")),
        }
    }

    /// Lets excluded apps reach the internet through the `needed` routes of `internet`: clears
    /// "ignore default routes" where Windows set it for the VPN, and remembers where, to set it
    /// again later.
    fn open_routes(&mut self, needed: &[(u32, bool)], internet: &Adapter, tunnel: &Adapter, adapters: &[Adapter]) {
        for &(if_index, v6) in needed {
            let route = OpenedRoute { if_index, v6, owners: route_owners(adapters, tunnel) };
            let known = self.opened_routes.iter().position(|opened| (opened.if_index, opened.v6) == (if_index, v6));
            let tunnel_is_default = if v6 { tunnel.gateway_v6 } else { tunnel.gateway_v4 };
            match net::default_routes_ignored(if_index, v6) {
                Ok(true) => match net::set_default_routes_ignored(if_index, v6, false) {
                    Ok(()) => {
                        // Windows set it again, so for a connection that may be new.
                        if let Some(known) = known {
                            self.opened_routes.remove(known);
                        }
                        self.opened_routes.push(route);
                        self.last_route_failure = None;
                        let family = if v6 { "IPv6" } else { "IPv4" };
                        self.shared
                            .log(LogLevel::Info, format!("Default routes of {} ({family}) are usable again for excluded apps.", internet.name));
                    }
                    Err(error) => {
                        let text = format!("Could not make the default route of {} usable: {error}", internet.name);
                        if self.last_route_failure.as_ref() != Some(&text) {
                            self.shared.log(LogLevel::Error, text.clone());
                            self.last_route_failure = Some(text);
                        }
                    }
                },
                // Already clear although a Windows VPN connection with a default route is up:
                // Windows always sets the flag for those, so an earlier run of this app that did
                // not end in an orderly way cleared it. Take it over, to set it again on the way out.
                Ok(false) if tunnel.windows_vpn && tunnel_is_default && known.is_none() => self.opened_routes.push(route),
                _ => {}
            }
        }
    }

    /// Puts "ignore default routes" back where this agent cleared it, except on the `needed`
    /// routes. Only while the VPN connection it was set for is up, whichever tunnel is selected:
    /// after that Windows has cleared the flag itself, and setting it would cut the adapter off.
    fn close_routes(&mut self, needed: &[(u32, bool)], adapters: &[Adapter]) {
        let (kept, closing) = settle_routes(std::mem::take(&mut self.opened_routes), needed, adapters);
        self.opened_routes = kept;
        for OpenedRoute { if_index, v6, .. } in closing {
            if let Err(error) = net::set_default_routes_ignored(if_index, v6, true) {
                self.shared.log(LogLevel::Warning, format!("Could not restore \"ignore default routes\" on adapter {if_index}: {error}"));
            }
        }
    }

    /// Resets the driver and lets go of it. Whether it may be unloaded then is for
    /// [`driver::reset_before_unload`] to say: having nothing to let go of does not mean so.
    fn release(&mut self) {
        let adapters = net::adapters().unwrap_or_default();
        self.close_routes(&[], &adapters);
        self.forget();
        let Some(attached) = self.attached.take() else { return };
        let reset = attached.device.reset();
        if let Err(error) = &reset {
            self.shared.log(LogLevel::Error, format!("The driver could not be reset: {error}. Restart Windows before removing it."));
        }
        attached.detach();
        self.shared.update(|status| {
            status.excluded.clear();
            status.configured = 0;
        });
    }

    /// Forgets what the driver was told and what it reported: it starts afresh.
    fn forget(&mut self) {
        self.programs = None;
        self.applied_paths.clear();
        self.applied_addresses = None;
        self.excluded.clear();
    }

    fn remove(&mut self) {
        if !is_elevated() {
            return self.fail("Removing the driver needs administrator rights.".to_owned());
        }
        self.release();
        // A stopped service has no driver in memory. Otherwise the driver must say it is reset.
        let loaded = !matches!(service::state(), Ok(ServiceState::NotInstalled | ServiceState::Stopped));
        if loaded && let Err(error) = driver::reset_before_unload() {
            return self.fail(format!("The driver was not removed because it could not be reset: {error}. Restart Windows and try again."));
        }
        // SAFETY: the driver is not loaded, or was just found reset, and no device handle is open.
        let removed = unsafe { service::remove() };
        match removed {
            Ok(()) => {
                if let Err(error) = sublayers::remove() {
                    self.shared.log(LogLevel::Warning, format!("The driver's firewall sublayers stay until the next restart: {error}"));
                }
                self.shared.log(LogLevel::Info, "The driver was removed.");
                self.last_failure = None;
                self.sync();
            }
            Err(error) => self.fail(format!("The driver could not be removed: {error}")),
        }
    }

    /// Opens the driver and takes it to *Ready*.
    fn attach(&mut self) -> Result<(), String> {
        if service::state().map_err(|error| error.to_string())? != ServiceState::Running {
            service::start(&self.driver_file).map_err(|error| format!("The driver could not be started: {error}"))?;
        } else if !self.file_checked && matches!(service::verify_installed(), Err(ServiceError::WrongFile(_))) {
            // Left loaded by a version of the app that shipped another one. Not worth unloading
            // it for: the next start of the service replaces the file.
            self.shared.log(
                LogLevel::Warning,
                format!(
                    "The running split tunnel driver is not version {}, which this version of GooseSplit ships. That one is used after the next restart of Windows.",
                    service::DRIVER_VERSION
                ),
            );
        }
        self.file_checked = true;
        sublayers::ensure().map_err(|error| error.to_string())?;
        let device = Device::open().map_err(|error| match error {
            OpenError::InUse => "Another program is using the split tunnel driver (is GooseSplit already running?).".to_owned(),
            other => other.to_string(),
        })?;
        device.prepare(&sublayers::BASELINE, &sublayers::DNS).map_err(|error| format!("The driver could not be initialized: {error}"))?;
        let device = Arc::new(device);
        let quit = Arc::new(win::event(true).map_err(|error| error.to_string())?);
        let (events_device, events_quit, requests) = (device.clone(), quit.clone(), self.requests.clone());
        let events = std::thread::Builder::new()
            .name("goosesplit-driver-events".to_owned())
            .spawn(move || {
                loop {
                    match events_device.next_event(&events_quit) {
                        Ok(Waited::Event(event)) => {
                            if requests.send(Request::Event(event)).is_err() {
                                break;
                            }
                        }
                        Ok(Waited::Unreadable) => log::warn!("the driver reported an event this version does not understand"),
                        Ok(Waited::Quit) => break,
                        // A reset aborts the pending request; give the driver a moment, then ask
                        // again, unless the agent is letting go of the driver.
                        Err(_) => {
                            if win::wait(&events_quit, 500) {
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        self.attached = Some(Attached { device, quit, events: Some(events) });
        self.forget();
        self.volumes = Volumes::load();
        self.shared.log(LogLevel::Info, "Connected to the split tunnel driver.");
        Ok(())
    }

    /// Brings the driver in line with the plan and the network, and publishes the result.
    fn sync(&mut self) {
        let adapters = net::adapters().unwrap_or_default();
        let tunnel = net::pick_tunnel(&adapters, &self.plan.tunnel).cloned();
        let internet = net::pick_internet(&adapters, tunnel.as_ref()).cloned();
        let previous = {
            let status = self.shared.lock();
            (status.tunnel.clone(), status.internet.clone())
        };
        if previous.0 != tunnel {
            match &tunnel {
                Some(adapter) => self.shared.log(LogLevel::Info, format!("VPN connection found: {} ({})", adapter.name, describe(adapter))),
                None => self.shared.log(LogLevel::Info, "No VPN connection."),
            }
        }
        if previous.1 != internet
            && let Some(adapter) = &internet
        {
            self.shared.log(LogLevel::Info, format!("Direct connection: {} ({})", adapter.name, describe(adapter)));
        }

        let driver = self.sync_driver(tunnel.as_ref(), internet.as_ref(), &adapters);
        let driver = match driver {
            Ok(state) => {
                self.last_failure = None;
                state
            }
            Err(text) => {
                if self.last_failure.as_deref() != Some(text.as_str()) {
                    self.shared.log(LogLevel::Error, text.clone());
                    self.last_failure = Some(text.clone());
                }
                DriverState::Failed(text)
            }
        };
        self.next_pass = Instant::now() + if matches!(driver, DriverState::Failed(_)) { RETRY } else { POLL };
        let excluded: Vec<ExcludedProcess> = self.excluded.values().cloned().collect();
        let skipped = self.programs.as_ref().map(|programs| programs.skipped.clone()).unwrap_or_default();
        // Most passes find everything as it was. The window redraws when it is told of a change.
        self.shared.update_if(|status| {
            [
                replace(&mut status.elevated, is_elevated()),
                replace(&mut status.adapters, adapters),
                replace(&mut status.tunnel, tunnel),
                replace(&mut status.internet, internet),
                replace(&mut status.driver, driver),
                replace(&mut status.configured, self.applied_paths.len()),
                replace(&mut status.skipped, skipped),
                replace(&mut status.excluded, excluded),
            ]
            .contains(&true)
        });
    }

    fn sync_driver(&mut self, tunnel: Option<&Adapter>, internet: Option<&Adapter>, adapters: &[Adapter]) -> Result<DriverState, String> {
        if let Some(owner) = service::foreign_owner() {
            self.release();
            return Ok(DriverState::Conflict(owner.to_owned()));
        }
        match service::state().map_err(|error| error.to_string())? {
            ServiceState::NotInstalled => {
                self.release();
                return Ok(DriverState::NotInstalled);
            }
            _ if !is_elevated() => return Ok(DriverState::NeedsElevation),
            _ => {}
        }
        if self.attached.is_none() {
            self.attach()?;
        }
        let Some(device) = self.attached.as_ref().map(|attached| attached.device.clone()) else {
            return Err("The driver is not connected.".to_owned());
        };

        // Which programs. Off, or no rules: an empty configuration.
        if !self.plan.enabled {
            self.programs = None;
        } else if self.programs.as_ref().is_none_or(|programs| programs.looked_up.elapsed() >= LOOK_UP_AGAIN) {
            self.programs = Some(Programs::look_up(&self.plan.exes));
        }
        let wanted = self.programs.as_ref().map(|programs| programs.device_paths.as_slice()).unwrap_or_default();
        if wanted != self.applied_paths {
            device.set_config(wanted).map_err(|error| format!("The driver refused the list of programs: {error}"))?;
            let programs = if wanted.len() == 1 { "program" } else { "programs" };
            self.shared.log(LogLevel::Info, format!("{} {programs} set to go around the VPN.", wanted.len()));
            self.applied_paths = wanted.to_vec();
        }

        // Which addresses. Without a tunnel, or without a way around it, there is nothing to redirect.
        let addresses = match (tunnel, internet) {
            (Some(tunnel), Some(internet)) => net::driver_addresses(tunnel, internet),
            _ => Addresses::default(),
        };
        if self.applied_addresses != Some(addresses) {
            device.register_ips(&addresses).map_err(|error| format!("The driver refused the adapter addresses: {error}"))?;
            self.applied_addresses = Some(addresses);
        }
        // Redirected sockets need a route: see `net::default_routes_ignored`.
        match (tunnel, internet) {
            (Some(tunnel), Some(internet)) if !self.applied_paths.is_empty() => {
                let needed = needed_routes(internet, &addresses);
                self.close_routes(&needed, adapters);
                self.open_routes(&needed, internet, tunnel, adapters);
            }
            _ => self.close_routes(&[], adapters),
        }

        match device.state().map_err(|error| error.to_string())? {
            State::Engaged => Ok(DriverState::Engaged),
            State::Ready => {
                // It excludes nothing now. When many programs stop being excluded at once it drops
                // some of the events that say so, and never repeats them.
                self.excluded.clear();
                Ok(DriverState::Ready)
            }
            State::Zombie => Err("The driver is stuck after a failed reset. Restart Windows.".to_owned()),
            other => {
                // Someone reset the driver behind our back: start over on the next pass.
                if let Some(attached) = self.attached.take() {
                    attached.detach();
                }
                self.forget();
                Err(format!("The driver was in an unexpected state ({other:?}); reconnecting."))
            }
        }
    }

    /// The path people know for a device path. A drive that came after the driver was opened is
    /// looked up again.
    fn dos_path(&mut self, device_path: &str) -> PathBuf {
        let path = self.volumes.to_dos(device_path);
        if path.as_os_str() != device_path {
            return path;
        }
        self.volumes = Volumes::load();
        self.volumes.to_dos(device_path)
    }

    fn on_event(&mut self, event: Event) {
        match event {
            // Still in the inbox from before the driver was let go of.
            Event::Started { .. } if self.attached.is_none() => {}
            Event::Started { pid, reason, image } => {
                let image = self.dos_path(&image);
                let inherited = reason.by_inheritance();
                let level = if inherited { LogLevel::Detail } else { LogLevel::Info };
                self.shared.log(level, format!("Going around the VPN: {} (pid {pid})", image.display()));
                self.excluded.insert(pid, ExcludedProcess { pid, image, inherited });
            }
            Event::Stopped { pid, .. } => {
                self.excluded.remove(&pid);
            }
            Event::StartFailed { pid, image } => {
                let image = self.dos_path(&image);
                self.shared.log(LogLevel::Error, format!("The driver could not exclude {} (pid {pid}).", image.display()));
            }
            Event::StopFailed { pid, image } => {
                // Only sent for a process that has ended.
                self.excluded.remove(&pid);
                let image = self.dos_path(&image);
                self.shared.log(LogLevel::Error, format!("The driver could not stop excluding {} (pid {pid}).", image.display()));
            }
            Event::Message { status, text } => self.shared.log(LogLevel::Error, format!("Driver: {text} (status {status:#010x})")),
        }
        let excluded: Vec<ExcludedProcess> = self.excluded.values().cloned().collect();
        self.shared.update_if(|status| replace(&mut status.excluded, excluded));
    }
}

fn describe(adapter: &Adapter) -> String {
    match (adapter.ipv4, adapter.ipv6) {
        (Some(v4), Some(v6)) => format!("{v4}, {v6}"),
        (Some(v4), None) => v4.to_string(),
        (None, Some(v6)) => v6.to_string(),
        (None, None) => "no address".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::AdapterKind;

    fn adapter(if_index: u32, kind: AdapterKind, windows_vpn: bool) -> Adapter {
        Adapter {
            name: format!("adapter {if_index}"),
            description: String::new(),
            if_index,
            kind,
            ipv4: Some([10, 0, 0, if_index as u8].into()),
            ipv6: None,
            gateway_v4: true,
            gateway_v6: false,
            metric_v4: 25,
            windows_vpn,
        }
    }

    #[test]
    fn the_route_flag_is_restored_only_while_the_vpn_it_was_set_for_is_up() {
        let ethernet = adapter(16, AdapterKind::Ethernet, false);
        let (goose, tailscale) = (adapter(31, AdapterKind::Vpn, true), adapter(40, AdapterKind::Vpn, false));
        let all = [ethernet.clone(), goose.clone(), tailscale.clone()];
        // Whichever VPN is selected as the tunnel, Windows' own one is why the flag was set.
        assert_eq!(route_owners(&all, &tailscale), [31]);
        assert_eq!(route_owners(&[ethernet.clone(), tailscale.clone()], &tailscale), [40]);
        let opened = vec![OpenedRoute { if_index: 16, v6: false, owners: route_owners(&all, &goose) }];

        // It is up and nothing is excluded any more: restored, even if no tunnel is selected.
        assert_eq!(settle_routes(opened.clone(), &[], &all), (vec![], opened.clone()));
        // Still needed: kept. The direct adapter changed: restored on the old one.
        assert_eq!(settle_routes(opened.clone(), &[(16, false)], &all), (opened.clone(), vec![]));
        assert_eq!(settle_routes(opened.clone(), &[(17, false)], &all), (vec![], opened.clone()));
        // It has ended, or came back as another interface, while a second VPN is up: forgotten,
        // needed or not. Setting the flag now would leave the PC without internet access.
        for adapters in [vec![ethernet.clone(), tailscale.clone()], vec![ethernet, adapter(32, AdapterKind::Vpn, true), tailscale]] {
            assert_eq!(settle_routes(opened.clone(), &[], &adapters), (vec![], vec![]));
            assert_eq!(settle_routes(opened.clone(), &[(16, false)], &adapters), (vec![], vec![]));
        }
    }

    #[test]
    fn a_full_log_drops_details_before_anything_else() {
        let line = |level, n: usize| LogLine { number: n as u64, time: SystemTime::UNIX_EPOCH, level, text: n.to_string() };
        let mut log = VecDeque::from([line(LogLevel::Info, 0)]);
        (1..=2 * LOG_LINES).for_each(|n| keep_line(&mut log, line(LogLevel::Detail, n)));
        assert_eq!((log.len(), log[0].text.as_str(), log[1].text.as_str()), (LOG_LINES, "0", "502"));
        // Without details left, the oldest goes.
        (1..=LOG_LINES).for_each(|n| keep_line(&mut log, line(LogLevel::Info, n)));
        assert_eq!((log.len(), log[0].text.as_str()), (LOG_LINES, "1"));
    }

    #[test]
    fn ipv6_routes_are_opened_only_for_a_real_ipv6_address() {
        let tunnel = adapter(31, AdapterKind::Vpn, true);
        let mut internet = adapter(16, AdapterKind::Ethernet, false);
        internet.ipv6 = Some("2001:db8::20".parse().unwrap());
        internet.gateway_v6 = true;
        assert_eq!(needed_routes(&internet, &net::driver_addresses(&tunnel, &internet)), [(16, false)]);
        internet.ipv4 = None;
        assert_eq!(needed_routes(&internet, &net::driver_addresses(&tunnel, &internet)), [(16, true)]);
    }

    #[test]
    fn one_pass_answers_a_burst_and_other_requests_keep_their_turn() {
        let (requests, inbox) = mpsc::channel();
        for request in [Request::NetworkChanged, Request::Refresh, Request::Install, Request::NetworkChanged, Request::Shutdown] {
            requests.send(request).unwrap();
        }
        assert!(matches!(fold_passes(&inbox), (true, Some(Request::Install))));
        assert!(matches!(fold_passes(&inbox), (false, Some(Request::Shutdown))));
        assert!(matches!(fold_passes(&inbox), (false, None)));
    }
}
