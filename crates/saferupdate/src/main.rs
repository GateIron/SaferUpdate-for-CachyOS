// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line of SaferUpdate for CachyOS: a client of the service on
//! the system bus, which does the work.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use saferupdate_core::bus::SaferUpdate;
use saferupdate_core::plan::{
    Change, ForeignChange, HoldReason, Notice, Origin, PackageConflict, Plan, Status, listed,
};
use saferupdate_core::record::{Held, LastRun, Outcome};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use std::collections::BTreeSet;
use std::env;
use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::iter;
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
    /// Check for updates, and show what would install now and what is held.
    Check,
    /// Show the last plan.
    Plan {
        /// Print it as JSON, as schema/plan.schema.json describes it.
        #[arg(long)]
        json: bool,
    },
    /// Install the validated updates.
    Update {
        /// Skip the safety validation wait. A build with a report of
        /// system-breaking failure is still held, and so is what is held for
        /// your approval: approve installs that.
        #[arg(long)]
        skip_wait: bool,
    },
    /// Stop what is running. If packages are installing, the update will
    /// finish.
    Cancel,
    /// Finish an interrupted update, as happens at every start. Says nothing
    /// when there is none.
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
    /// Download the kernels and graphics drivers held for safety validation,
    /// so that each can install once it is validated.
    Keep,
    /// Show the news that holds updates and, on a terminal, ask what to do
    /// about it.
    Acknowledge {
        /// Allow the updates on the next automatic update, without asking.
        #[arg(long, conflicts_with = "update")]
        allow: bool,
        /// Allow the updates and update now, without asking.
        #[arg(long)]
        update: bool,
    },
    /// Install now what is held for your approval: AUR updates held for
    /// malware risk, and updates that remove a package.
    Approve {
        /// Only these of them.
        names: Vec<String>,
    },
}

#[derive(Subcommand)]
enum ScheduleAction {
    /// Update automatically every night, at the time given or the one set
    /// before.
    On {
        /// The time, local, as HH:MM.
        time: Option<String>,
    },
    /// Stop updating automatically.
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
        f.write_str("Cancelled.")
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
    let connection = Connection::system().context("SaferUpdate's service could not be reached")?;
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
            update(&service, skip_wait)
        }
        Command::Cancel => Ok(service.cancel()?),
        Command::Finish { discard: true } => {
            let (discarded, unfinished) = service.discard()?;
            print(&discarded_text(discarded, &unfinished))
        }
        Command::Finish { discard: false } => {
            operating(&service)?;
            match service.finish()?.as_str() {
                "nothing" => Ok(()),
                _ => print(&record_text(&read_record(&service)?)),
            }
        }
        Command::Schedule { action } => schedule(&service, action),
        Command::Acknowledge { allow, update } => {
            let answer = match (allow, update) {
                (_, true) => Some(NewsAnswer::Update),
                (true, _) => Some(NewsAnswer::Allow),
                _ => None,
            };
            acknowledge(&service, answer)
        }
        Command::Approve { names } => {
            let set_aside = shown_set_aside(&service)?;
            let unknown: Vec<&str> = names
                .iter()
                .map(String::as_str)
                .filter(|name| !set_aside.iter().any(|held| held.name == *name))
                .collect();
            if !unknown.is_empty() {
                bail!("Not held for your approval: {}", unknown.join(", "));
            }
            let chosen: Vec<Held> = set_aside
                .into_iter()
                .filter(|held| names.is_empty() || names.contains(&held.name))
                .collect();
            if chosen.is_empty() {
                return print("Nothing is held for your approval.\n");
            }
            if let Some(removal) = removal_text(&chosen) {
                print(&(removal + "\n"))?;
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
                format!("Updating automatically every night at {time}.\n")
            } else {
                format!("Automatic updates are off. When on, they run every night at {time}.\n")
            })
        }
        Some(ScheduleAction::On { time }) => {
            let time = match time {
                Some(time) => time,
                None => service.schedule_time()?,
            };
            service.set_schedule(true, &time)?;
            print(&format!("Updating automatically every night at {time}.\n"))
        }
        Some(ScheduleAction::Off) => {
            service.set_schedule(false, "")?;
            print("Automatic updates are off.\n")
        }
        Some(ScheduleAction::Postpone) => Ok(service.postpone()?),
        Some(ScheduleAction::Run) => {
            operating(service)?;
            print(match service.run_schedule()?.as_str() {
                "updated" => "Update installed.\n",
                "updated_itself" => return start_again(&["schedule", "run"]),
                "finished" | "interrupted" => {
                    return print(&record_text(&read_record(service)?));
                }
                "nothing_to_install" => "Nothing to install.\n",
                "postponed" => "Update postponed. The next starts at the scheduled time.\n",
                "not_due" => {
                    "Not due. The last update was too recent to make up for a missed night.\n"
                }
                _ => "Done.\n",
            })
        }
    }
}

fn update(service: &SaferUpdate<'static>, skip_wait: bool) -> Result<()> {
    match service.update_itself().map_err(anyhow::Error::from) {
        Ok(true) if skip_wait => return start_again(&["update", "--skip-wait"]),
        Ok(true) => return start_again(&["update"]),
        Err(error) if name(&error).as_deref() == Some(CANCELLED) => return Err(error),
        // Refused or failed, it costs the update nothing.
        Ok(false) | Err(_) => go_on()?,
    }
    service.update(skip_wait)?;
    let record = read_record(service)?;
    print(&record_text(&record))?;
    offer(service, &record.set_aside())
}

/// What a person wants done about the news that holds updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NewsAnswer {
    Cancel,
    Allow,
    Update,
}

impl NewsAnswer {
    /// Anything but the letter of a choice changes nothing.
    fn read(answer: &str) -> Self {
        match answer.trim() {
            "a" | "A" => Self::Allow,
            "u" | "U" => Self::Update,
            _ => Self::Cancel,
        }
    }
}

/// Does what `answer` says about the news, or asks when there is none.
fn acknowledge(service: &SaferUpdate<'static>, answer: Option<NewsAnswer>) -> Result<()> {
    let plan = read_plan(service)?;
    let shown: Vec<&str> = plan.news().iter().map(Notice::key).collect();
    if shown.is_empty() && answer != Some(NewsAnswer::Update) {
        return print("No news holds the update.\n");
    }
    let answer = if let Some(answer) = answer {
        answer
    } else if io::stdin().is_terminal() && io::stdout().is_terminal() {
        let choices = "[c] Cancel  [a] Allow on Next Automatic Update  [u] Update Now: ";
        NewsAnswer::read(&ask(&(news_text(&plan) + choices))?)
    } else {
        print(&news_text(&plan))?;
        bail!("Nothing was allowed. To allow these updates: saferupdate acknowledge --allow");
    };
    if answer == NewsAnswer::Cancel {
        return print("Not now.\n");
    }
    if !shown.is_empty() {
        service.acknowledge_news(&shown)?;
    }
    operating(service)?;
    if answer == NewsAnswer::Update {
        return update(service, false);
    }
    service.check()?;
    print(&plan_text(&read_plan(service)?))
}

/// The news that holds updates, for a person to read.
fn news_text(plan: &Plan) -> String {
    let asks = match plan.news().len() {
        1 => "A notice was published that may need manual steps before some updates can install. \
              Please read it before going on."
            .to_owned(),
        count => format!(
            "{count} notices were published that may need manual steps before some updates can \
             install. Please read them before going on."
        ),
    };
    let notices = plan.news().iter().map(|notice| {
        let item = &notice.item;
        let day = item.day().unwrap_or_default();
        let holds = holds(notice).map_or_else(String::new, |holds| format!("\n  {holds}"));
        format!("{}\n  {day} {}{holds}", item.title, item.link)
    });
    let parts: Vec<String> = iter::once(asks).chain(notices).collect();
    parts.join("\n\n") + "\n\n"
}

/// What waits until `notice` is acknowledged, when its plan says.
fn holds(notice: &Notice) -> Option<String> {
    let names: Vec<&str> = notice.packages.iter().map(String::as_str).collect();
    (!notice.digest.is_empty()).then(|| match names.as_slice() {
        _ if notice.holds_everything => "Holds every update.".to_owned(),
        [] => "Holds no update.".to_owned(),
        names => format!("Holds {}.", names.join(", ")),
    })
}

/// A person's answer to `question`, on a terminal.
fn ask(question: &str) -> Result<String> {
    ASKING.store(true, Ordering::SeqCst);
    go_on()?;
    print(question)?;
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    ASKING.store(false, Ordering::SeqCst);
    Ok(answer)
}

/// Runs SaferUpdate's command again, with `args`, as the build just installed.
fn start_again(args: &[&str]) -> Result<()> {
    go_on()?;
    let program = env::args_os().next().context("the command has no name")?;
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
        1 => "1 update is held for your approval:".to_owned(),
        held => format!("{held} updates are held for your approval:"),
    }];
    lines.extend(
        set_aside
            .iter()
            .map(|held| format!("  {}: {}", held.name, held.reason)),
    );
    lines.extend(removal_text(set_aside));
    if !(io::stdin().is_terminal() && io::stdout().is_terminal()) {
        lines.push("To install now: saferupdate approve".to_owned());
        return print(&(lines.join("\n") + "\n"));
    }
    lines.push("Install now? This needs an administrator's password. [y/N] ".to_owned());
    let answer = ask(&lines.join("\n"))?;
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        return print("Not now.\n");
    }
    approve(service, set_aside)
}

/// What approving `held` removes, if anything.
fn removal_text(held: &[Held]) -> Option<String> {
    let names: BTreeSet<&str> = held
        .iter()
        .filter_map(|held| match &held.reason {
            HoldReason::InTheWay { removes } => Some(removes),
            _ => None,
        })
        .flatten()
        .map(|package| package.name.as_str())
        .collect();
    let names: Vec<&str> = names.into_iter().collect();
    (!names.is_empty()).then(|| format!("Approving removes {}.", listed(&names)))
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
        bail!("Not checked for updates yet. Run  saferupdate check");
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
    let mut remarks = service.receive_noted()?;
    thread::spawn(move || {
        for signal in &mut remarks {
            if let Ok(args) = signal.args() {
                eprintln!("{}", args.message);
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
            eprintln!("Stopping. If packages are installing, the update will finish.");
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
        "planning" => "Analyzing updates...",
        "downloading" => "Downloading",
        "testing_mirrors" => "Testing the mirrors",
        "ranking_mirrors" => "Ranking the mirrors",
        "checking" => "Checking the downloads",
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
            "This needs an administrator's password. Run it with sudo, or in a desktop session \
             that can ask for the password."
                .to_owned()
        }
        "org.freedesktop.DBus.Error.InvalidArgs" => {
            format!("Not done: {}.", description.unwrap_or_default())
        }
        "com.gateiron.SaferUpdate1.Error.Busy" => {
            "Another check or update is running. Try again once it ends.".to_owned()
        }
        CANCELLED => Stopped.to_string(),
        "com.gateiron.SaferUpdate1.Error.Failed" => format!(
            "{}. The system journal says why: journalctl -u saferupdated",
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

fn discarded_text(discarded: bool, unfinished: &[String]) -> String {
    if !discarded {
        return "No update was interrupted.\n".to_owned();
    }
    let discarded = "Discarded the interrupted update. Updates can run again.\n";
    if unfinished.is_empty() {
        return discarded.to_owned();
    }
    format!(
        "{discarded}What follows an install, such as rebuilding the boot images, may not have run \
         for:\n  {}\n",
        unfinished.join("\n  ")
    )
}

/// How a run ended, for a person to read.
fn record_text(record: &LastRun) -> String {
    let ended = match record.outcome {
        Outcome::Installed => None,
        Outcome::NothingToInstall if record.held.is_empty() => Some("Up to date."),
        Outcome::NothingToInstall => Some("Nothing installed."),
        Outcome::Cancelled => Some("Update cancelled."),
        Outcome::Refused => Some("Update refused."),
        Outcome::Failed => Some("Update failed."),
        Outcome::Finished => Some("Interrupted update finished."),
        Outcome::Interrupted => Some("Interrupted update, nothing changed."),
    };
    let mut lines: Vec<String> = ended.map(str::to_owned).into_iter().collect();
    let installed = !record.installed.is_empty();
    if installed || (record.outcome == Outcome::Installed && record.removed.is_empty()) {
        lines.push(format!("Installed {}.", updates(record.installed.len())));
    }
    if !record.held.is_empty() {
        lines.push(format!("Held {}.", updates(record.held.len())));
    }
    for removed in &record.removed {
        if let Some(because) = &removed.because {
            lines.push(format!(
                "Removed {} {}. {because}",
                removed.name, removed.version
            ));
        }
    }
    lines.extend(record.errors.iter().cloned());
    lines.extend(record.stopped.iter().map(|unit| {
        format!("{unit} stopped while its files were replaced, and could not be started again.")
    }));
    for review in &record.reviews {
        lines.push(format!(
            "What changed in the build of {} {} is kept for you to review: {}",
            review.name,
            review.version,
            review.changes.display()
        ));
    }
    // Not over what the next start may need, as in the window.
    if record.restart && record.faults.as_ref().is_none_or(Vec::is_empty) {
        lines.push("Restart the computer to finish installing the updates.".to_owned());
    }
    lines.into_iter().map(|line| line + "\n").collect()
}

/// The plan for a person to read: a line for each package, then what could
/// not be checked.
fn plan_text(plan: &Plan) -> String {
    let mut lines = Vec::new();
    for entry in plan.packages() {
        let package = &entry.package;
        let from = match &package.change {
            Change::Upgrade { from } => Some(from.as_str()),
            _ => None,
        };
        let detail = match &package.change {
            Change::Dependency(need) => format!("New, needed by {}.", need.needed_by),
            _ => match package.replaces.as_slice() {
                [] => String::new(),
                [replaced] => {
                    format!("Replaces {replaced}, which has been renamed or retired.")
                }
                replaced => format!(
                    "Replaces {}, which have been renamed or retired.",
                    replaced.join(", ")
                ),
            },
        };
        let change = versions(from, &package.version);
        lines.push(line(&package.name, &change, &detail, &entry.status));
    }
    for entry in plan.archived() {
        let build = &entry.build;
        let mut line = format!(
            "{} {}: A prior build that has passed the validation period.",
            build.name, build.version
        );
        if !entry.fits.is_empty() {
            line = format!("{line} It fits {}.", entry.fits.join(", "));
        }
        lines.push(line);
    }
    for entry in plan.upcoming().iter().flat_map(|group| &group.builds) {
        lines.push(format!(
            "{} {}: A prior build. {}",
            entry.build.name, entry.build.version, entry.reason
        ));
    }
    for removal in plan.removals() {
        lines.push(format!(
            "{} {}: To be removed. {}",
            removal.name, removal.version, removal.because
        ));
    }
    for entry in plan.foreign() {
        let update = &entry.update;
        let detail = match (&update.change, update.origin) {
            (ForeignChange::Dependency(need), _) => {
                format!("New, needed by {}.", need.needed_by)
            }
            (_, Origin::GateIron) => "From GateIron.".to_owned(),
            (_, Origin::Aur) => "From the AUR.".to_owned(),
            _ => String::new(),
        };
        let mut change = versions(update.installed(), &update.version);
        let rebuild = update.rebuild.as_ref();
        if let Some(rebuild) = rebuild.filter(|_| update.origin == Origin::Aur) {
            change = format!("{change} (rebuilt: {rebuild})");
        }
        let told = line(&update.name, &change, &detail, &entry.status);
        let changes = update
            .build_changes
            .iter()
            .map(|change| format!(" {change}"));
        lines.push(told + &changes.collect::<String>());
    }
    lines.extend(plan.conflicts().iter().map(conflict_text));
    for notice in plan.news() {
        let holds = holds(notice).map_or_else(String::new, |holds| format!(" {holds}"));
        lines.push(format!(
            "news: {} ({}).{holds}",
            notice.item.title, notice.item.link
        ));
    }
    if !plan.news().is_empty() {
        lines.push("To answer the news: saferupdate acknowledge".to_owned());
    }
    if lines.is_empty() {
        lines.push("Up to date.".to_owned());
    }
    lines.extend(
        plan.warnings()
            .iter()
            .map(|warning| format!("warning: {warning}")),
    );
    lines.into_iter().map(|line| line + "\n").collect()
}

/// Two packages of which only one can stay. The window asks which.
fn conflict_text(conflict: &PackageConflict) -> String {
    let mut sentences = vec![format!(
        "{} could not be updated because it conflicts with {}. Both cannot be updated.",
        conflict.package, conflict.with
    )];
    let can_choose = conflict.choices.iter().any(|choice| choice.may_be_made);
    for choice in &conflict.choices {
        let needed_by: Vec<&String> = choice.needed_by.iter().collect();
        let why = if choice.computer_needs && !can_choose {
            "the computer needs it".to_owned()
        } else if needed_by.is_empty() {
            continue;
        } else {
            format!("it is needed by {}", listed(&needed_by))
        };
        sentences.push(format!(
            "{} cannot be removed, because {why}.",
            choice.removes
        ));
    }
    for choice in &conflict.choices {
        sentences.extend(choice.blocked_by.iter().map(|other| {
            let blocked = HoldReason::Conflict {
                package: conflict.keeps(&choice.removes).to_owned(),
                with: other.clone(),
            };
            blocked.to_string()
        }));
    }
    if can_choose {
        sentences.push("To choose which to remove, open SaferUpdate.".to_owned());
    }
    sentences.join(" ")
}

/// A change of version, or the version alone when it does not change.
fn versions(from: Option<&str>, version: &str) -> String {
    match from {
        Some(from) if from != version => format!("{from} -> {version}"),
        _ => version.to_owned(),
    }
}

/// An update, with its `detail` when it installs and why when it is held.
fn line(name: &str, change: &str, detail: &str, status: &Status) -> String {
    match status {
        Status::Install if detail.is_empty() => format!("{name} {change}"),
        Status::Install => format!("{name} {change}: {detail}"),
        Status::Hold { reason } => format!("{name} {change}: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn news_is_acknowledged_only_by_the_letter_of_a_choice() {
        for (answer, meant) in [
            ("\n", NewsAnswer::Cancel),
            ("y\n", NewsAnswer::Cancel),
            ("a\n", NewsAnswer::Allow),
            ("U\n", NewsAnswer::Update),
        ] {
            assert_eq!(NewsAnswer::read(answer), meant, "{answer:?}");
        }
    }
}
