// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line of SaferUpdate for CachyOS: a client of the service on
//! the system bus, which does the work.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use saferupdate_core::bus::SaferUpdate;
use saferupdate_core::plan::{Change, ForeignChange, Notice, Origin, Plan, Status};
use saferupdate_core::record::{Held, LastRun, Outcome};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use std::env;
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::os::unix::process::CommandExt;
use std::process::{self, ExitCode};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use zbus::blocking::Connection;
use zbus::proxy::CacheProperties;

/// Installs updates, holding back what is known or likely to stop the
/// computer starting.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Work out what an update would install now, and what would wait.
    Check,
    /// Show the last plan.
    Plan {
        /// Print it as JSON, as schema/plan.schema.json describes it.
        #[arg(long)]
        json: bool,
    },
    /// Install what the plan installs.
    Update {
        /// Let new packages install without waiting their days. A build
        /// reported not to start the machine still waits, and so does what
        /// waits for your approval: approve installs that.
        #[arg(long)]
        skip_wait: bool,
    },
    /// Stop what is running. Once packages install, the update finishes.
    Cancel,
    /// Finish an update cut short while it installed, as happens at every
    /// start; nothing is said when none was.
    Finish {
        /// Give up instead on one that cannot be finished, once the system
        /// is set right by other means, so that updates run again.
        #[arg(long)]
        discard: bool,
    },
    /// Show or change the scheduled update.
    Schedule {
        #[command(subcommand)]
        action: Option<ScheduleAction>,
    },
    /// Rank or test the mirrors.
    Mirrors {
        #[command(subcommand)]
        action: MirrorsAction,
    },
    /// Download the kernels and graphics drivers that wait, so that each can
    /// install as its own wait ends.
    Keep,
    /// Acknowledge the news the plan shows, having taken its steps, so
    /// that it holds the update no more, and check again.
    Acknowledge,
    /// Install now what waits for your approval: what the AUR has that waits
    /// until it can be trusted, and what would remove an installed package
    /// that you may have a use for.
    Approve {
        /// Only these of them.
        names: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ScheduleAction {
    /// Update every night, at the time given or the one set before.
    On {
        /// The time, local, as HH:MM.
        time: Option<String>,
    },
    /// Stop updating every night.
    Off,
    /// Skip the scheduled update, while it counts down.
    Postpone,
    /// Run the scheduled update now, as its timer does.
    Run,
}

#[derive(Subcommand)]
enum MirrorsAction {
    /// Rank the mirrors for the updates to come.
    Rank,
    /// Test the mirrors with packages an update would download.
    Test,
}

/// The signal that stopped the operation, or 0.
static STOPPED_BY: AtomicI32 = AtomicI32::new(0);

/// Whether a question waits for its answer, and no operation runs.
static ASKING: AtomicBool = AtomicBool::new(false);

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("saferupdate: {}", describe(&error));
            match STOPPED_BY.load(Ordering::SeqCst) {
                // As a shell reports a program a signal stopped.
                signal
                    if signal != 0
                        && (error.is::<Stopped>()
                            || name(&error).as_deref() == Some(CANCELLED)) =>
                {
                    ExitCode::from(u8::try_from(128 + signal).unwrap_or(u8::MAX))
                }
                _ => ExitCode::FAILURE,
            }
        }
    }
}

const CANCELLED: &str = "com.gateiron.SaferUpdate1.Error.Cancelled";
const IDLE: &str = "com.gateiron.SaferUpdate1.Error.Idle";

/// A signal came between two operations.
#[derive(Debug)]
struct Stopped;

impl fmt::Display for Stopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("it was stopped")
    }
}

impl std::error::Error for Stopped {}

/// Fails once a signal has asked to stop.
fn go_on() -> Result<(), Stopped> {
    match STOPPED_BY.load(Ordering::SeqCst) {
        0 => Ok(()),
        _ => Err(Stopped),
    }
}

fn run(command: Command) -> Result<()> {
    let connection = Connection::system().context("cannot reach the system bus")?;
    let service = SaferUpdate::builder(&connection)
        .cache_properties(CacheProperties::No)
        .build()?;
    match command {
        Command::Check => {
            operating(&service)?;
            service.check()?;
            print(&plan_text(&read_plan(&service)?))
        }
        Command::Plan { json: true } => print(&kept_plan(&service)?),
        Command::Plan { json: false } => print(&plan_text(&read_plan(&service)?)),
        Command::Update { skip_wait } => {
            operating(&service)?;
            match service.update_itself().map_err(anyhow::Error::from) {
                Ok(true) => return start_again(),
                Err(error) if name(&error).as_deref() == Some(CANCELLED) => return Err(error),
                // Refused or failed, it costs the update nothing.
                Ok(false) | Err(_) => go_on()?,
            }
            service.update(skip_wait)?;
            let record = read_record(&service)?;
            print(&record_text(&record))?;
            offer(&service, &record.set_aside())
        }
        Command::Cancel => Ok(service.cancel()?),
        Command::Finish { discard: true } => print(if service.discard()? {
            "Discarded the update cut short: updates run again.\n"
        } else {
            "No update was cut short.\n"
        }),
        Command::Finish { discard: false } => {
            operating(&service)?;
            match service.finish()?.as_str() {
                "nothing" => Ok(()),
                _ => print(&record_text(&read_record(&service)?)),
            }
        }
        Command::Schedule { action } => schedule(&service, action),
        Command::Acknowledge => {
            let plan = read_plan(&service)?;
            let ids: Vec<&str> = plan
                .news()
                .iter()
                .map(|notice| notice.item.id.as_str())
                .collect();
            if ids.is_empty() {
                return print("No news holds the update.\n");
            }
            service.acknowledge_news(&ids)?;
            operating(&service)?;
            service.check()?;
            print(&plan_text(&read_plan(&service)?))
        }
        Command::Approve { names } => {
            let set_aside = shown_set_aside(&service)?;
            let unknown: Vec<&str> = names
                .iter()
                .map(String::as_str)
                .filter(|name| !set_aside.iter().any(|held| held.name == *name))
                .collect();
            if !unknown.is_empty() {
                bail!("not waiting for your approval: {}", unknown.join(", "));
            }
            let chosen: Vec<Held> = set_aside
                .into_iter()
                .filter(|held| names.is_empty() || names.contains(&held.name))
                .collect();
            if chosen.is_empty() {
                return print("Nothing waits for your approval.\n");
            }
            approve(&service, &chosen)
        }
        Command::Keep => {
            operating(&service)?;
            Ok(service.keep_waiting()?)
        }
        Command::Mirrors { action } => {
            operating(&service)?;
            match action {
                MirrorsAction::Rank => service.rank_mirrors()?,
                MirrorsAction::Test => service.test_mirrors()?,
            }
            Ok(())
        }
    }
}

fn schedule(service: &SaferUpdate<'static>, action: Option<ScheduleAction>) -> Result<()> {
    match action {
        None => {
            let time = service.schedule_time()?;
            print(&if service.schedule_enabled()? {
                format!("The update runs every night at {time}.\n")
            } else {
                format!("The scheduled update is off; on, it runs at {time}.\n")
            })
        }
        Some(ScheduleAction::On { time }) => {
            let time = match time {
                Some(time) => time,
                None => service.schedule_time()?,
            };
            service.set_schedule(true, &time)?;
            print(&format!("The update runs every night at {time}.\n"))
        }
        Some(ScheduleAction::Off) => {
            service.set_schedule(false, "")?;
            print("The scheduled update is off.\n")
        }
        Some(ScheduleAction::Postpone) => Ok(service.postpone()?),
        Some(ScheduleAction::Run) => {
            operating(service)?;
            print(match service.run_schedule()?.as_str() {
                "updated" => "Updated.\n",
                "updated_itself" => return start_again(),
                "finished" | "interrupted" => {
                    return print(&record_text(&read_record(service)?));
                }
                "nothing_to_install" => "Nothing to install.\n",
                "postponed" => "Postponed until tomorrow night.\n",
                "not_due" => "Not due: the last update was too recent to make up a night missed.\n",
                _ => "Done.\n",
            })
        }
    }
}

/// Runs this command again as the build of SaferUpdate just installed.
fn start_again() -> Result<()> {
    go_on()?;
    let mut args = env::args_os();
    let program = args.next().context("the command has no name")?;
    eprintln!("SaferUpdate updated itself first.");
    Err(process::Command::new(program).args(args).exec())
        .context("SaferUpdate updated itself, but its new build does not start")
}

/// The last run's record.
fn read_record(service: &SaferUpdate<'_>) -> Result<LastRun> {
    serde_json::from_str(&service.last_run()?).context("the service's record cannot be read")
}

/// What waits for a person's approval, as the service takes it: from the plan while
/// one is kept, or else from the last run's record, if there is one.
fn shown_set_aside(service: &SaferUpdate<'_>) -> Result<Vec<Held>> {
    let plan = service.plan()?;
    if !plan.is_empty() {
        let plan: Plan =
            serde_json::from_str(&plan).context("the service's plan cannot be read")?;
        return Ok(plan.set_aside());
    }
    if service.last_run()?.is_empty() {
        return Ok(Vec::new());
    }
    Ok(read_record(service)?.set_aside())
}

/// Offers to install what was `set_aside`, asking on a terminal.
fn offer(service: &SaferUpdate<'static>, set_aside: &[Held]) -> Result<()> {
    if set_aside.is_empty() {
        return Ok(());
    }
    let mut lines = vec![match set_aside.len() {
        1 => "1 update waits for your approval:".to_owned(),
        waiting => format!("{waiting} updates wait for your approval:"),
    }];
    lines.extend(
        set_aside
            .iter()
            .map(|held| format!("  {}: {}", held.name, held.reason)),
    );
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        lines.push("To install them now: saferupdate approve".to_owned());
        return print(&(lines.join("\n") + "\n"));
    }
    ASKING.store(true, Ordering::SeqCst);
    go_on()?;
    lines.push("Install them now? An administrator's password is asked. [y/N] ".to_owned());
    print(&lines.join("\n"))?;
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    ASKING.store(false, Ordering::SeqCst);
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        return print("Not now.\n");
    }
    approve(service, set_aside)
}

/// Installs now what waits for a person's approval, as `shown`.
fn approve(service: &SaferUpdate<'static>, shown: &[Held]) -> Result<()> {
    operating(service)?;
    service.install_set_aside(&serde_json::to_string(shown)?)?;
    print(&record_text(&read_record(service)?))
}

/// The last plan, or why there is none.
fn read_plan(service: &SaferUpdate<'_>) -> Result<Plan> {
    serde_json::from_str(&kept_plan(service)?).context("the service's plan cannot be read")
}

/// The last plan as the service keeps it, or why there is none.
fn kept_plan(service: &SaferUpdate<'_>) -> Result<String> {
    let json = service.plan()?;
    if json.is_empty() {
        bail!("there is no plan yet: run  saferupdate check");
    }
    Ok(json)
}

/// Follows the operation about to start: prints its progress on standard
/// error, and stops it for the first SIGINT, SIGTERM or SIGHUP, leaving
/// for the second.
fn operating(service: &SaferUpdate<'static>) -> Result<()> {
    let mut steps = service.receive_step_started()?;
    thread::spawn(move || {
        for signal in &mut steps {
            if let Ok(args) = signal.args() {
                eprintln!("{}", step_text(args.step));
            }
        }
    });
    let mut downloads = service.receive_download_progress()?;
    thread::spawn(move || {
        const EVERY: Duration = Duration::from_secs(3);
        let mut last: Option<Instant> = None;
        for signal in &mut downloads {
            let Ok(args) = signal.args() else { continue };
            if last.is_some_and(|last| last.elapsed() < EVERY) {
                continue;
            }
            last = Some(Instant::now());
            eprintln!(
                "  {} of {} MiB, {} of {} files, {} KiB/s",
                args.bytes / (1024 * 1024),
                args.total_bytes.div_ceil(1024 * 1024),
                args.files,
                args.total_files,
                args.bytes_per_second / 1024
            );
        }
    });
    let mut packages = service.receive_package_progress()?;
    thread::spawn(move || {
        for signal in &mut packages {
            if let Ok(args) = signal.args() {
                eprintln!("  ({}/{}) {}", args.done, args.total, args.name);
            }
        }
    });
    let mut tests = service.receive_mirrors_tested()?;
    thread::spawn(move || {
        for signal in &mut tests {
            if let Ok(args) = signal.args() {
                if args.chosen.is_empty() {
                    eprintln!("  no mirror was faster");
                } else {
                    eprintln!("  downloads now come from {}", args.chosen);
                }
            }
        }
    });
    let mut warnings = service.receive_warning()?;
    thread::spawn(move || {
        for signal in &mut warnings {
            if let Ok(args) = signal.args() {
                eprintln!("warning: {}", args.message);
            }
        }
    });
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP]).context("cannot handle signals")?;
    let service = service.clone();
    thread::spawn(move || {
        let mut signals = signals.forever();
        if let Some(signal) = signals.next() {
            STOPPED_BY.store(signal, Ordering::SeqCst);
            if ASKING.load(Ordering::SeqCst) {
                eprintln!();
                process::exit(128 + signal);
            }
            eprintln!("Stopping; once packages install, the update finishes.");
            // An operation about to begin is stopped as it does.
            thread::spawn(move || {
                while let Err(error) = service.cancel()
                    && name(&error.into()).as_deref() == Some(IDLE)
                {
                    thread::sleep(Duration::from_millis(100));
                }
            });
        }
        if let Some(signal) = signals.next() {
            process::exit(128 + signal);
        }
    });
    Ok(())
}

fn step_text(step: &str) -> &str {
    match step {
        "planning" => "Planning",
        "downloading" => "Downloading",
        "testing_mirrors" => "Testing the mirrors",
        "ranking_mirrors" => "Ranking the mirrors",
        "checking" => "Checking what was downloaded",
        "installing" => "Installing",
        "building" => "Building the updates from the AUR",
        other => other,
    }
}

/// The name of the D-Bus error a call failed with, if it was one.
fn name(error: &anyhow::Error) -> Option<String> {
    match error.downcast_ref::<zbus::Error>()? {
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        zbus::Error::FDO(error) => Some(zbus::DBusError::name(&**error).to_string()),
        _ => None,
    }
}

/// A failure, for a person to read.
fn describe(error: &anyhow::Error) -> String {
    let description = match error.downcast_ref::<zbus::Error>() {
        Some(zbus::Error::MethodError(_, description, _)) => description.clone(),
        Some(zbus::Error::FDO(error)) => zbus::DBusError::description(&**error).map(str::to_owned),
        _ => return format!("{error:#}"),
    };
    let name = name(error).unwrap_or_default();
    match name.as_str() {
        "org.freedesktop.DBus.Error.AccessDenied"
        | "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired" => {
            "not allowed: run it with sudo, or in a desktop session that can ask for \
             the password"
                .to_owned()
        }
        "com.gateiron.SaferUpdate1.Error.Failed" => format!(
            "{}; journalctl -u saferupdated says why",
            description.unwrap_or_default()
        ),
        _ => description.unwrap_or(name),
    }
}

/// Writes `text` to standard output.
fn print(text: &str) -> Result<()> {
    match io::stdout().lock().write_all(text.as_bytes()) {
        // A reader that stops early, such as head, is not an error.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result.context("cannot write to standard output"),
    }
}

fn updates(count: usize) -> String {
    match count {
        1 => "1 update".to_owned(),
        _ => format!("{count} updates"),
    }
}

/// How a run ended, for a person to read.
fn record_text(record: &LastRun) -> String {
    let mut lines = vec![match record.outcome {
        Outcome::Installed => format!("Installed {}.", updates(record.installed.len())),
        Outcome::NothingToInstall => "Nothing to install.".to_owned(),
        Outcome::Cancelled if record.installed.is_empty() => {
            "Stopped; nothing was installed.".to_owned()
        }
        Outcome::Cancelled => format!(
            "Stopped while building, after installing {}.",
            updates(record.installed.len())
        ),
        Outcome::Refused => "Refused; nothing was installed.".to_owned(),
        Outcome::Failed => format!(
            "The update failed after installing {}.",
            updates(record.installed.len())
        ),
        Outcome::Finished => format!(
            "Finished an update cut short: {} installed again.",
            match record.installed.len() {
                1 => "1 package".to_owned(),
                packages => format!("{packages} packages"),
            }
        ),
        Outcome::Interrupted => {
            "An update was cut short before it changed anything; nothing was installed.".to_owned()
        }
    }];
    match record.held.len() {
        0 => {}
        1 => lines.push("1 update waits.".to_owned()),
        held => lines.push(format!("{held} updates wait.")),
    }
    for removed in &record.removed {
        if let Some(because) = &removed.because {
            lines.push(format!(
                "Removed {} {}: {because}.",
                removed.name, removed.version
            ));
        }
    }
    lines.extend(record.errors.iter().cloned());
    for review in &record.reviews {
        lines.push(format!(
            "What changed in the build of {} {}: {}",
            review.name,
            review.version,
            review.changes.display()
        ));
    }
    if record.restart {
        lines.push("Restart to finish.".to_owned());
    }
    lines.into_iter().map(|line| line + "\n").collect()
}

/// The plan for a person to read: a line for each package, then what could
/// not be checked.
fn plan_text(plan: &Plan) -> String {
    let mut lines = Vec::new();
    for entry in plan.packages() {
        let package = &entry.package;
        let change = match &package.change {
            Change::Upgrade { from } => format!("{from} -> {}", package.version),
            Change::Dependency(need) => {
                format!("{}, needed by {}", package.version, need.needed_by)
            }
            _ => package.version.clone(),
        };
        let change = if package.replaces.is_empty() {
            change
        } else {
            format!("{change}, replacing {}", package.replaces.join(", "))
        };
        lines.push(line(&package.name, &change, &entry.status));
    }
    for entry in plan.archived() {
        let build = &entry.build;
        let mut line = format!(
            "{} {}: installs from CachyOS's archive in its place",
            build.name, build.version
        );
        if !entry.fits.is_empty() {
            line = format!("{line}, fitting {}", entry.fits.join(", "));
        }
        lines.push(line);
    }
    for entry in plan.upcoming().iter().flat_map(|group| &group.builds) {
        lines.push(format!(
            "{} {}: an older build that waits; {}",
            entry.build.name, entry.build.version, entry.reason
        ));
    }
    for removal in plan.removals() {
        lines.push(format!(
            "{} {}: to be removed; {}",
            removal.name, removal.version, removal.because
        ));
    }
    for entry in plan.foreign() {
        let update = &entry.update;
        let change = match (update.installed(), &update.rebuild) {
            (Some(from), Some(rebuild)) if from == update.version => {
                format!("{}, built again: {rebuild}", update.version)
            }
            (Some(from), Some(rebuild)) => {
                format!("{from} -> {}, built again: {rebuild}", update.version)
            }
            (Some(from), None) => format!("{from} -> {}", update.version),
            (None, _) => match &update.change {
                ForeignChange::Dependency(need) => {
                    format!("{}, needed by {}", update.version, need.needed_by)
                }
                ForeignChange::Upgrade { .. } => update.version.clone(),
            },
        };
        let change = match update.origin {
            Origin::GateIron => format!("{change}, from GateIron's release"),
            _ => change,
        };
        lines.push(line(&update.name, &change, &entry.status));
    }
    for Notice {
        item,
        holds_everything,
        packages,
    } in plan.news()
    {
        let names: Vec<&str> = packages.iter().map(String::as_str).collect();
        let waits = match names.as_slice() {
            _ if *holds_everything => "everything waits until it is acknowledged".to_owned(),
            [] => "no update waits for it".to_owned(),
            [name] => format!("{name} waits until it is acknowledged"),
            names => format!("{} wait until it is acknowledged", names.join(", ")),
        };
        lines.push(format!(
            "news: {} ({}); {waits} (saferupdate acknowledge)",
            item.title, item.link
        ));
    }
    if lines.is_empty() {
        lines.push("Nothing to update.".to_owned());
    }
    lines.extend(
        plan.warnings()
            .iter()
            .map(|warning| format!("warning: {warning}")),
    );
    lines.into_iter().map(|line| line + "\n").collect()
}

fn line(name: &str, change: &str, status: &Status) -> String {
    match status {
        Status::Install => format!("{name} {change}"),
        Status::Hold { reason } => format!("{name} {change}: waits; {reason}"),
    }
}
