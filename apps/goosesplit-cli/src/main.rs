#![forbid(unsafe_code)]

//! `goosesplit-cli`: GooseSplit without a window.
//!
//! Conventions: results as JSON on stdout (pretty, or one line with `--compact`), `error: …` on
//! stderr; exit 0 on success, 1 when the command failed, 2 on a usage error. Commands that touch
//! the driver need an elevated (administrator) prompt and say so when they do not have one.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use goosesplit_engine::{Session, commands};
use goosesplit_splitdrv::agent::{Agent, DriverState, Plan, Status};
use goosesplit_splitdrv::{Adapter, TunnelSelector, service};
use serde_json::{Value, json};

#[derive(Parser)]
#[command(name = "goosesplit-cli", version, about = "Edit GooseSplit's configuration, manage the split tunnel driver and run it headlessly")]
struct Cli {
    /// Print JSON on one line.
    #[arg(long, global = true)]
    compact: bool,
    /// The configuration file. Default: the one the desktop app uses (%APPDATA%\GooseSplit\config.gsplit).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List every configuration command with its parameters.
    Commands,
    /// Print the configuration: profiles, rules, settings.
    Show,
    /// Run one configuration command (see `commands`) and save the result.
    Do {
        /// Command id, for example `rule.add`.
        id: String,
        /// Parameters as a JSON object.
        #[arg(long, default_value = "null")]
        params: String,
    },
    /// The split tunnel driver.
    Driver {
        #[command(subcommand)]
        action: DriverAction,
    },
    /// The network adapters, and which one is taken for the VPN and which for the direct connection.
    Adapters,
    /// Apply the configuration until Enter or Ctrl+C is pressed (or for --seconds), printing the status as it changes.
    /// The desktop app must not be running: the driver accepts one controller.
    /// Without an input stream (started by a service or with input from NUL) only Ctrl+C or --seconds ends it: use --seconds there.
    /// Exits with 1 when the driver was not usable at the end.
    Run {
        /// Stop after this many seconds instead of waiting for Enter.
        #[arg(long)]
        seconds: Option<u64>,
        /// Exclude this program, in addition to the configuration's rules. May be repeated.
        #[arg(long)]
        exe: Vec<PathBuf>,
        /// Use only the --exe programs and ignore the configuration's rules.
        #[arg(long)]
        only: bool,
    },
}

#[derive(Subcommand)]
enum DriverAction {
    /// Whether the driver is installed and running.
    Status,
    /// Check the shipped driver file, install it as a kernel service and start it.
    Install,
    /// Reset, unload and remove the driver.
    Remove,
}

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{path}: {source}")]
    Format { path: PathBuf, source: goosesplit_engine::FormatError },
    #[error("--params is not JSON: {0}")]
    Params(serde_json::Error),
    #[error(transparent)]
    Command(#[from] goosesplit_engine::CommandError),
    #[error("{0}")]
    Driver(String),
}

fn main() -> ExitCode {
    // clap exits with 2 on a usage error and 0 for --help and --version.
    let cli = Cli::parse();
    let config = cli.config.clone().unwrap_or_else(|| goosesplit_engine::config_file(std::env::var_os("APPDATA").map(PathBuf::from)));
    let (out, err) = (&mut std::io::stdout(), &mut std::io::stderr());
    match execute(cli.command, &config, cli.compact, out) {
        Ok(value) => {
            print(out, &value, cli.compact);
            ExitCode::SUCCESS
        }
        Err(error) => {
            let _ = writeln!(err, "error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn print(out: &mut dyn Write, value: &Value, compact: bool) {
    let text = if compact { serde_json::to_string(value) } else { serde_json::to_string_pretty(value) };
    let _ = writeln!(out, "{}", text.unwrap_or_else(|_| "null".to_owned()));
}

fn execute(command: Command, config: &Path, compact: bool, out: &mut dyn Write) -> Result<Value, CliError> {
    match command {
        Command::Commands => Ok(commands::list(&Session::default())),
        Command::Show => Ok(load(config)?.inspect()),
        Command::Do { id, params } => {
            let params: Value = serde_json::from_str(&params).map_err(CliError::Params)?;
            let mut session = load(config)?;
            let result = session.execute(&id, &params)?;
            let written = session.is_dirty();
            if written {
                save(&session, config)?;
            }
            Ok(json!({ "result": result, "written": written.then_some(config) }))
        }
        Command::Driver { action } => driver(action),
        Command::Adapters => {
            let adapters = goosesplit_splitdrv::net::adapters().map_err(|error| CliError::Driver(error.to_string()))?;
            let selector = tunnel_selector(&load(config)?);
            let tunnel = goosesplit_splitdrv::net::pick_tunnel(&adapters, &selector);
            let internet = goosesplit_splitdrv::net::pick_internet(&adapters, tunnel);
            Ok(json!({
                "adapters": adapters.iter().map(adapter_json).collect::<Vec<_>>(),
                "tunnel": tunnel.map(|adapter| &adapter.name),
                "direct": internet.map(|adapter| &adapter.name),
            }))
        }
        Command::Run { seconds, exe, only } => run(config, seconds, exe, only, compact, out),
    }
}

fn tunnel_selector(session: &Session) -> TunnelSelector {
    match &session.document().settings.tunnel {
        goosesplit_core::TunnelChoice::Auto => TunnelSelector::Auto,
        goosesplit_core::TunnelChoice::Adapter(name) => TunnelSelector::Named(name.clone()),
    }
}

fn adapter_json(adapter: &Adapter) -> Value {
    json!({
        "name": adapter.name, "description": adapter.description, "index": adapter.if_index, "kind": format!("{:?}", adapter.kind),
        "ipv4": adapter.ipv4, "ipv6": adapter.ipv6, "gatewayV4": adapter.gateway_v4, "gatewayV6": adapter.gateway_v6, "metric": adapter.metric_v4,
    })
}

fn status_json(status: &Status) -> Value {
    let (driver, detail) = match &status.driver {
        DriverState::Unknown => ("unknown", None),
        DriverState::NeedsElevation => ("needsElevation", None),
        DriverState::NotInstalled => ("notInstalled", None),
        DriverState::Conflict(owner) => ("conflict", Some(owner.clone())),
        DriverState::Ready => ("ready", None),
        DriverState::Engaged => ("engaged", None),
        DriverState::Failed(why) => ("failed", Some(why.clone())),
    };
    json!({
        "elevated": status.elevated,
        "driver": driver,
        "detail": detail,
        "tunnel": status.tunnel.as_ref().map(adapter_json),
        "direct": status.internet.as_ref().map(adapter_json),
        "configured": status.configured,
        "skipped": status.skipped.iter().map(|(path, why)| json!({ "path": path, "why": why })).collect::<Vec<_>>(),
        "excluded": status.excluded.iter().map(|process| json!({ "pid": process.pid, "image": process.image, "inherited": process.inherited })).collect::<Vec<_>>(),
    })
}

fn driver(action: DriverAction) -> Result<Value, CliError> {
    let failed = |error: service::ServiceError| CliError::Driver(error.to_string());
    let file = service::shipped_file();
    match action {
        DriverAction::Status => {
            let state = service::state().map_err(failed)?;
            Ok(json!({
                "service": service::SERVICE_NAME, "state": format!("{state:?}"), "version": service::DRIVER_VERSION,
                "shippedFile": file, "shippedFileIsTheTestedOne": service::verify(&file).is_ok(),
                "otherProductUsingTheDriver": service::foreign_owner(), "elevated": goosesplit_splitdrv::is_elevated(),
            }))
        }
        DriverAction::Install | DriverAction::Remove => {
            if !goosesplit_splitdrv::is_elevated() {
                return Err(CliError::Driver("this needs an elevated prompt (run as administrator)".to_owned()));
            }
            // The agent does the work: it knows how to let go of the driver safely before removing it.
            let agent = Agent::spawn(file, || {});
            let install = matches!(action, DriverAction::Install);
            if install {
                agent.install_driver()
            } else {
                agent.remove_driver()
            }
            let wanted = |status: &Status| {
                if install { matches!(status.driver, DriverState::Ready | DriverState::Engaged) } else { status.driver == DriverState::NotInstalled }
            };
            // The agent looks at the driver before it takes the request: only its answer counts.
            let status = wait_until(&agent, Duration::from_secs(75), |status| status.actions_done > 0);
            match &status.driver {
                DriverState::Failed(why) => Err(CliError::Driver(why.clone())),
                _ if wanted(&status) => Ok(json!({ "installed": install, "driver": status_json(&status)["driver"] })),
                other => Err(CliError::Driver(format!("the driver did not settle in time (state: {other:?})"))),
            }
        }
    }
}

/// Polls the agent's status until `done` says so or `limit` has passed, and returns the last status.
fn wait_until(agent: &Agent, limit: Duration, done: impl Fn(&Status) -> bool) -> Status {
    let started = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let status = agent.status();
        if done(&status) || started.elapsed() > limit {
            return status;
        }
    }
}

fn run(config: &Path, seconds: Option<u64>, extra: Vec<PathBuf>, only: bool, compact: bool, out: &mut dyn Write) -> Result<Value, CliError> {
    if !goosesplit_splitdrv::is_elevated() {
        return Err(CliError::Driver("this needs an elevated prompt (run as administrator)".to_owned()));
    }
    let session = load(config)?;
    let mut exes = extra;
    if !only {
        // Folder and Store-app rules are resolved by the desktop app; here only programs named directly count.
        let rules = session.document().effective_rules();
        for rule in rules.iter().filter(|rule| rule.kind == goosesplit_core::RuleKind::Exe) {
            // Only a file edited by hand holds one; it would name a program in the caller's directory.
            if Path::new(&rule.target).is_absolute() {
                exes.push(PathBuf::from(&rule.target));
            } else {
                print(out, &json!({ "log": format!("The rule \"{}\" is left out: its path is not complete.", rule.name), "level": "Warning" }), true);
            }
        }
    }
    let plan = Plan { enabled: only || session.document().enabled, tunnel: tunnel_selector(&session), exes };
    let (changed, changes) = std::sync::mpsc::channel();
    let agent = Agent::spawn(service::shipped_file(), move || {
        let _ = changed.send(());
    });
    agent.set_plan(plan);
    let (stop, stopped) = std::sync::mpsc::channel();
    // Ctrl+C, closing the console and signing out stop it like Enter does: a driver left engaged
    // would keep redirecting with addresses nobody updates any more.
    let interrupt = stop.clone();
    if !goosesplit_winsys::console::on_interrupt(move || {
        let _ = interrupt.send(());
    }) {
        return Err(CliError::Driver("Ctrl+C could not be watched for, so the driver could not be released on it".to_owned()));
    }
    if seconds.is_none() {
        std::thread::spawn(move || {
            let mut line = String::new();
            // The end of the input is not Enter: started without an input stream, the run goes on.
            if std::io::stdin().read_line(&mut line).is_ok_and(|read| read > 0) {
                let _ = stop.send(());
            } else {
                let _ = writeln!(std::io::stderr(), "note: there is no input to read Enter from; Ctrl+C ends the run");
            }
        });
    }
    // A number of seconds beyond what the clock can hold means no end.
    let deadline = seconds.and_then(|seconds| Instant::now().checked_add(Duration::from_secs(seconds)));
    let mut last = Value::Null;
    let mut logged = 0u64;
    let mut worked = false;
    loop {
        if stopped.try_recv().is_ok() || deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            break;
        }
        if changes.recv_timeout(Duration::from_millis(200)).is_err() {
            continue;
        }
        let status = agent.status();
        for line in status.log.iter().skip(unseen_from(status.log.len(), status.logged, logged)) {
            print(out, &json!({ "log": line.text, "level": format!("{:?}", line.level) }), true);
        }
        logged = status.logged;
        worked |= usable(&status.driver);
        let now = status_json(&status);
        if now != last {
            print(out, &json!({ "status": now }), compact);
            last = now;
        }
    }
    let status = agent.status();
    // Dropping the agent resets the driver: nothing stays excluded behind the CLI's back.
    drop(agent);
    match run_failure(&status.driver, worked) {
        Some(why) => Err(CliError::Driver(why)),
        None => Ok(json!({ "stopped": true, "last": status_json(&status) })),
    }
}

/// Whether the driver does its work, or would as soon as there is something to exclude.
fn usable(driver: &DriverState) -> bool {
    matches!(driver, DriverState::Ready | DriverState::Engaged)
}

/// Why a run that ended with the driver in this state was not a success. `worked`: the driver was
/// usable at some time during the run.
fn run_failure(driver: &DriverState, worked: bool) -> Option<String> {
    let why = match driver {
        DriverState::Ready | DriverState::Engaged => return None,
        DriverState::Unknown => "the driver was not ready before the run ended".to_owned(),
        DriverState::NeedsElevation => "this needs an elevated prompt (run as administrator)".to_owned(),
        DriverState::NotInstalled => "the driver is not installed (see `driver install`)".to_owned(),
        DriverState::Conflict(owner) => format!("another product uses the driver: {owner}"),
        DriverState::Failed(why) => why.clone(),
    };
    Some(if worked { format!("the driver stopped working during the run: {why}") } else { format!("nothing was excluded: {why}") })
}

/// Where the lines begin that a reader has not seen yet: `kept` lines are there of `logged` in
/// all, and the reader last saw a total of `seen`.
fn unseen_from(kept: usize, logged: u64, seen: u64) -> usize {
    kept.saturating_sub(usize::try_from(logged.saturating_sub(seen)).unwrap_or(usize::MAX))
}

fn load(path: &Path) -> Result<Session, CliError> {
    match std::fs::read(path) {
        Ok(bytes) => Session::load(&bytes).map_err(|source| CliError::Format { path: path.to_owned(), source }),
        // No configuration yet is an empty one, as for the desktop app.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Session::default()),
        Err(source) => Err(CliError::Io { path: path.to_owned(), source }),
    }
}

fn save(session: &Session, path: &Path) -> Result<(), CliError> {
    let io = |source| CliError::Io { path: path.to_owned(), source };
    let bytes = session.save().map_err(|source| CliError::Format { path: path.to_owned(), source })?;
    goosesplit_winsys::files::write_atomic(path, &bytes).map_err(io)
}

#[cfg(test)]
mod tests {
    use super::unseen_from;

    #[test]
    fn new_log_lines_are_found_also_when_old_ones_were_dropped() {
        assert_eq!(unseen_from(3, 3, 0), 0);
        assert_eq!(unseen_from(3, 3, 3), 3);
        // A full log of 500 lines: two new ones since the last look, then more than it holds.
        assert_eq!(unseen_from(500, 702, 700), 498);
        assert_eq!(unseen_from(500, 2000, 700), 0);
    }
}
