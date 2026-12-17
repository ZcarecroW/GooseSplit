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
use std::time::{Duration, SystemTime};

use crate::driver::{self, Addresses, Device, Event, OpenError, State, Waited};
use crate::net::{self, Adapter, TunnelSelector};
use crate::paths::{self, Volumes};
use crate::service::{self, ServiceState};
use crate::win::{self, Handle};
use crate::{is_elevated, sublayers};

/// Log lines kept for the UI.
const LOG_LINES: usize = 500;
/// The network is looked at this often even when Windows reports no change.
const POLL: Duration = Duration::from_secs(5);
/// After a failure the driver is tried again this often.
const RETRY: Duration = Duration::from_secs(10);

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
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogLine {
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
    /// Oldest first. Only the newest lines are kept; see `logged`.
    pub log: VecDeque<LogLine>,
    /// How many lines were ever logged, dropped ones included: a reader that remembers this
    /// number knows how many of the lines in `log` are new to it.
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
        change(&mut self.lock());
        self.generation.fetch_add(1, Ordering::Relaxed);
        (self.wake)();
    }

    fn log(&self, level: LogLevel, text: impl Into<String>) {
        let text = text.into();
        match level {
            LogLevel::Info => log::info!("{text}"),
            LogLevel::Warning => log::warn!("{text}"),
            LogLevel::Error => log::error!("{text}"),
        }
        self.update(|status| {
            if status.log.len() >= LOG_LINES {
                status.log.pop_front();
            }
            status.log.push_back(LogLine { time: SystemTime::now(), level, text });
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

struct Worker {
    driver_file: PathBuf,
    shared: Arc<Shared>,
    requests: Sender<Request>,
    plan: Plan,
    attached: Option<Attached>,
    /// What the driver was last told, to tell it only about changes.
    applied_paths: Vec<OsString>,
    applied_addresses: Option<Addresses>,
    excluded: BTreeMap<u32, ExcludedProcess>,
    volumes: Volumes,
    /// Adapters (index, IPv6?) on which this agent cleared "ignore default routes", to set it
    /// again when nothing is excluded any more.
    opened_routes: Vec<(u32, bool)>,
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
            attached: None,
            applied_paths: Vec::new(),
            applied_addresses: None,
            excluded: BTreeMap::new(),
            volumes: Volumes::load(),
            opened_routes: Vec::new(),
            last_failure: None,
            last_route_failure: None,
        }
    }

    fn run(mut self, inbox: &Receiver<Request>) {
        let _watch = net::Watch::start(self.requests.clone(), Request::NetworkChanged);
        self.shared.update(|status| status.elevated = is_elevated());
        self.sync();
        loop {
            let wait = if matches!(self.shared.lock().driver, DriverState::Failed(_)) { RETRY } else { POLL };
            let request = match inbox.recv_timeout(wait) {
                Ok(request) => request,
                Err(RecvTimeoutError::Timeout) => Request::Refresh,
                Err(RecvTimeoutError::Disconnected) => Request::Shutdown,
            };
            match request {
                Request::Plan(plan) => {
                    if plan != self.plan {
                        self.plan = plan;
                        self.sync();
                    }
                }
                Request::Refresh | Request::NetworkChanged => self.sync(),
                Request::Install => {
                    self.install();
                    self.shared.update(|status| status.actions_done += 1);
                }
                Request::Remove => {
                    self.remove();
                    self.shared.update(|status| status.actions_done += 1);
                }
                Request::Event(event) => self.on_event(event),
                Request::Shutdown => break,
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

    /// Lets excluded apps reach the internet through `internet`: clears "ignore default routes"
    /// where Windows set it for the VPN, and remembers where, to set it again later.
    fn open_routes(&mut self, internet: &Adapter, tunnel: &Adapter) {
        let families = [
            (false, internet.ipv4.is_some() && internet.gateway_v4, tunnel.gateway_v4),
            (true, internet.ipv6.is_some() && internet.gateway_v6, tunnel.gateway_v6),
        ];
        for (v6, usable, tunnel_is_default) in families {
            let key = (internet.if_index, v6);
            match net::default_routes_ignored(internet.if_index, v6) {
                Ok(true) if usable => match net::set_default_routes_ignored(internet.if_index, v6, false) {
                    Ok(()) => {
                        if !self.opened_routes.contains(&key) {
                            self.opened_routes.push(key);
                        }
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
                Ok(false) if usable && tunnel.windows_vpn && tunnel_is_default && !self.opened_routes.contains(&key) => self.opened_routes.push(key),
                _ => {}
            }
        }
    }

    /// Puts "ignore default routes" back where this agent cleared it, except on `keep`. Only
    /// while a tunnel is up: without one Windows has cleared the flag itself, and setting it
    /// would cut the adapter off.
    fn close_routes(&mut self, keep: Option<u32>, tunnel_up: bool) {
        let (kept, closing): (Vec<_>, Vec<_>) = self.opened_routes.drain(..).partition(|(index, _)| Some(*index) == keep);
        self.opened_routes = kept;
        for (index, v6) in closing {
            if tunnel_up && let Err(error) = net::set_default_routes_ignored(index, v6, true) {
                self.shared.log(LogLevel::Warning, format!("Could not restore \"ignore default routes\" on adapter {index}: {error}"));
            }
        }
    }

    /// Resets the driver and lets go of it. Whether it may be unloaded then is for
    /// [`driver::reset_before_unload`] to say: having nothing to let go of does not mean so.
    fn release(&mut self) {
        let adapters = net::adapters().unwrap_or_default();
        self.close_routes(None, net::pick_tunnel(&adapters, &self.plan.tunnel).is_some());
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
            service::start().map_err(|error| format!("The driver could not be started: {error}"))?;
        }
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

        let driver = self.sync_driver(tunnel.as_ref(), internet.as_ref());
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
        let excluded: Vec<ExcludedProcess> = self.excluded.values().cloned().collect();
        self.shared.update(|status| {
            status.elevated = is_elevated();
            status.adapters = adapters;
            status.tunnel = tunnel;
            status.internet = internet;
            status.driver = driver;
            status.excluded = excluded;
        });
    }

    fn sync_driver(&mut self, tunnel: Option<&Adapter>, internet: Option<&Adapter>) -> Result<DriverState, String> {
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
        let mut skipped = Vec::new();
        let mut wanted: Vec<OsString> = Vec::new();
        if self.plan.enabled {
            for exe in &self.plan.exes {
                match paths::device_path(exe) {
                    Ok(path) => wanted.push(path),
                    Err(error) => skipped.push((exe.clone(), error.to_string())),
                }
            }
        }
        wanted.sort();
        wanted.dedup();
        if wanted != self.applied_paths {
            device.set_config(&wanted).map_err(|error| format!("The driver refused the list of programs: {error}"))?;
            let programs = if wanted.len() == 1 { "program" } else { "programs" };
            self.shared.log(LogLevel::Info, format!("{} {programs} set to go around the VPN.", wanted.len()));
            self.applied_paths = wanted;
        }
        let configured = self.applied_paths.len();
        self.shared.update(|status| {
            status.configured = configured;
            status.skipped = skipped;
        });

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
                self.close_routes(Some(internet.if_index), true);
                self.open_routes(internet, tunnel);
            }
            _ => self.close_routes(None, tunnel.is_some()),
        }

        match device.state().map_err(|error| error.to_string())? {
            State::Engaged => Ok(DriverState::Engaged),
            State::Ready => Ok(DriverState::Ready),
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
            Event::Started { pid, reason, image } => {
                let image = self.dos_path(&image);
                self.shared.log(LogLevel::Info, format!("Going around the VPN: {} (pid {pid})", image.display()));
                self.excluded.insert(pid, ExcludedProcess { pid, image, inherited: reason.by_inheritance() });
            }
            Event::Stopped { pid, .. } => {
                self.excluded.remove(&pid);
            }
            Event::StartFailed { pid, image } => {
                let image = self.dos_path(&image);
                self.shared.log(LogLevel::Error, format!("The driver could not exclude {} (pid {pid}).", image.display()));
            }
            Event::StopFailed { pid, image } => {
                let image = self.dos_path(&image);
                self.shared.log(LogLevel::Error, format!("The driver could not stop excluding {} (pid {pid}).", image.display()));
            }
            Event::Message { status, text } => self.shared.log(LogLevel::Error, format!("Driver: {text} (status {status:#010x})")),
        }
        let excluded: Vec<ExcludedProcess> = self.excluded.values().cloned().collect();
        self.shared.update(|status| status.excluded = excluded);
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
