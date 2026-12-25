// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line of SaferUpdate for CachyOS.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use saferupdate_core::apply::{Cancel, Progress, Step, Target, Update};
use saferupdate_core::pacman::Pacman;
use saferupdate_core::plan::{Change, Plan, Status};
use saferupdate_core::planner;
use saferupdate_core::record::{LastRun, Outcome};
use saferupdate_core::rules::Rules;
use saferupdate_core::web::Web;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Shows the updates CachyOS offers, and which of them wait because they are
/// known or likely to stop the machine starting.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what an update would install now, and what would wait.
    Plan {
        /// Print the plan as JSON, as schema/plan.schema.json describes it.
        #[arg(long)]
        json: bool,
    },
    /// Install what the plan installs, and keep the record of the run.
    /// Root only.
    Update {
        /// Plan and check, but download and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

fn main() -> Result<ExitCode> {
    let mut status = ExitCode::SUCCESS;
    let output = match Cli::parse().command {
        Command::Update { dry_run } => {
            let (text, succeeded) = update(dry_run)?;
            if !succeeded {
                status = ExitCode::FAILURE;
            }
            text
        }
        Command::Plan { json } => {
            let plan = make_plan()?;
            if json {
                serde_json::to_string_pretty(&plan)? + "\n"
            } else {
                plan_text(&plan)
            }
        }
    };
    match io::stdout().lock().write_all(output.as_bytes()) {
        // A reader that stops early, such as head, is not an error.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result.context("cannot write to standard output"),
    }?;
    Ok(status)
}

/// Plans by the machine's rules on this user's own copy of the sync
/// databases, refreshed first, saying what could not be checked.
fn make_plan() -> Result<Plan> {
    let rules = Rules::load()?;
    let mut pacman = Pacman::from_system(&sync_copy_dir()?)?;
    let mut web = Web::new(&rules);
    let plan = planner::plan(
        &mut pacman,
        &rules,
        web.sources(),
        Vec::new(),
        SystemTime::now(),
    )?;
    for unavailable in web.unavailable() {
        eprintln!("warning: {:#}", anyhow::Error::new(unavailable.clone()));
    }
    Ok(plan)
}

/// Updates this machine, reporting progress on standard error, and returns
/// what to print when it is done, and whether it succeeded.
fn update(dry_run: bool) -> Result<(String, bool)> {
    if !rustix::process::geteuid().is_root() {
        bail!("only root can update: run  sudo saferupdate update");
    }
    let rules = Rules::load()?;
    let mut web = Web::new(&rules);
    let (sender, progress) = mpsc::channel();
    let update = Update::new(Target::default(), &rules).with_progress(sender);
    stop_on_signals(update.cancel()).context("cannot handle signals")?;
    let reporter = thread::spawn(move || report(&progress));
    let result = if dry_run {
        update
            .check(web.sources())
            .map(|plan| (plan_text(&plan), true))
    } else {
        let record = update.run(web.sources());
        let succeeded = matches!(
            record.outcome,
            Outcome::Installed | Outcome::NothingToInstall
        );
        Ok((record_text(&record), succeeded))
    };
    drop(update);
    let _ = reporter.join();
    for unavailable in web.unavailable() {
        eprintln!("warning: {:#}", anyhow::Error::new(unavailable.clone()));
    }
    Ok(result?)
}

/// Passes SIGINT, SIGTERM and SIGHUP to the update, which stops for them
/// before anything installs, for the rest of the process's life. libalpm
/// raises SIGINT in this process when the download it runs is interrupted,
/// so SIGINT never takes its default action again.
fn stop_on_signals(cancel: Cancel) -> io::Result<()> {
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    thread::Builder::new()
        .name("signals".to_owned())
        .spawn(move || {
            for signal in signals.forever() {
                if signal == SIGINT {
                    cancel.interrupted();
                } else {
                    cancel.request();
                }
            }
        })?;
    Ok(())
}

/// Prints progress as it comes: each step, warnings, and the download every
/// few seconds.
fn report(progress: &mpsc::Receiver<Progress>) {
    const EVERY: Duration = Duration::from_secs(3);
    let mut last = Instant::now()
        .checked_sub(EVERY)
        .unwrap_or_else(Instant::now);
    for event in progress {
        match event {
            Progress::Step(step) => eprintln!("{}", step_text(step)),
            Progress::Download(downloaded) if last.elapsed() >= EVERY => {
                last = Instant::now();
                eprintln!(
                    "  {} of {} MiB, {} of {} files, {} KiB/s",
                    downloaded.bytes / (1024 * 1024),
                    downloaded.total.div_ceil(1024 * 1024),
                    downloaded.files,
                    downloaded.total_files,
                    downloaded.speed / 1024
                );
            }
            Progress::MirrorsTested(report) => match report.chosen {
                Some(server) => eprintln!("  the rest downloads from {server}"),
                None => eprintln!("  no mirror was faster"),
            },
            Progress::Package { name, done, total } => eprintln!("  ({done}/{total}) {name}"),
            Progress::Warning(warning) => eprintln!("warning: {warning}"),
            _ => {}
        }
    }
}

fn step_text(step: Step) -> &'static str {
    match step {
        Step::Planning => "Planning",
        Step::Downloading => "Downloading",
        Step::TestingMirrors => "Testing the mirrors: the download is slower than usual",
        Step::Checking => "Checking what was downloaded",
        Step::Installing => "Installing",
        _ => "Working",
    }
}

/// How a run ended, for a person to read.
fn record_text(record: &LastRun) -> String {
    let mut lines = vec![match record.outcome {
        Outcome::Installed => format!("Installed {} updates.", record.installed.len()),
        Outcome::NothingToInstall => "Nothing to install.".to_owned(),
        Outcome::Cancelled => "Stopped; nothing was installed.".to_owned(),
        Outcome::Refused => "Refused; nothing was installed.".to_owned(),
        Outcome::Failed => format!(
            "The update failed after installing {} updates.",
            record.installed.len()
        ),
    }];
    if !record.held.is_empty() {
        lines.push(format!("{} updates wait.", record.held.len()));
    }
    lines.extend(record.errors.iter().cloned());
    if record.restart {
        lines.push("Restart to finish.".to_owned());
    }
    lines.into_iter().map(|line| line + "\n").collect()
}

/// Where this user's copy of the sync databases is kept: under
/// `$XDG_CACHE_HOME`, or `~/.cache` when that is unset or not absolute.
fn sync_copy_dir() -> Result<PathBuf> {
    let cache = env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .context("cannot find a cache directory: HOME is not set")?;
    Ok(cache.join("saferupdate").join("sync-databases"))
}

/// The plan for a person to read: a line for each package.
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
    for entry in plan.foreign() {
        let update = &entry.update;
        let change = format!("{} -> {}", update.from, update.version);
        lines.push(line(&update.name, &change, &entry.status));
    }
    lines.into_iter().map(|line| line + "\n").collect()
}

fn line(name: &str, change: &str, status: &Status) -> String {
    match status {
        Status::Install => format!("{name} {change}"),
        Status::Hold { reason } => format!("{name} {change}: waits; {reason}"),
    }
}
