// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line of SaferUpdate for CachyOS.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use saferupdate_core::pacman::Pacman;
use saferupdate_core::plan::{Change, Plan, Status};
use saferupdate_core::planner;
use saferupdate_core::rules::Rules;
use saferupdate_core::web::Web;
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::SystemTime;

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
}

fn main() -> Result<()> {
    let output = match Cli::parse().command {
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
        result => result.context("cannot write the plan"),
    }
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
