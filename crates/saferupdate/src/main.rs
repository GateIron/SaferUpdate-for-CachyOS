// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command line of SaferUpdate for CachyOS.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use saferupdate_core::pacman::Pacman;
use saferupdate_core::plan::{Change, Plan, Status};
use saferupdate_core::planner;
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

/// Plans on this user's own copy of the sync databases, refreshed first.
fn make_plan() -> Result<Plan> {
    let mut pacman = Pacman::from_system(&sync_copy_dir()?)?;
    Ok(planner::plan(&mut pacman, SystemTime::now())?)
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
    let mut text = String::new();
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
        let line = match &entry.status {
            Status::Install => format!("{} {change}\n", package.name),
            Status::Hold { reason } => format!("{} {change}: waits; {reason}\n", package.name),
        };
        text.push_str(&line);
    }
    text
}
