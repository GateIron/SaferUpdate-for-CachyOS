// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::planner::Problem;
use std::io;
use std::path::PathBuf;

/// What can go wrong while working out an update.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// pacman's configuration could not be read.
    #[error("cannot read pacman's configuration")]
    Config(#[source] pacmanconf::Error),
    /// libalpm could not open pacman's databases as configured.
    #[error("cannot open pacman's databases")]
    Open(#[source] alpm::Error),
    /// The private copy of the sync databases could not be set up.
    #[error("cannot set up the private copy of the sync databases in {}", path.display())]
    PrivateCopy {
        /// Where the copy is kept.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// The sync databases could not be brought up to date from the mirrors.
    #[error("cannot refresh the sync databases")]
    Refresh(#[source] alpm::Error),
    /// A libalpm transaction failed for a reason other than refusing the
    /// upgrade.
    #[error("libalpm cannot work out the upgrade")]
    Transaction(#[source] alpm::Error),
    /// The upgrade is still refused for reasons nothing here can resolve.
    #[error("the upgrade cannot be planned: {}", list(.0))]
    Unresolved(Vec<Problem>),
    /// Planning still held more back after this many attempts.
    #[error("the upgrade cannot be planned: what waits did not settle in {0} attempts")]
    Unsettled(usize),
    /// An archived build was to replace a package that is not installed.
    #[error("{0} is not installed, so no archived build can replace it")]
    NotInstalled(String),
    /// libalpm put a package in the upgrade or left it out without saying
    /// why.
    #[error("libalpm does not account for {0} in the upgrade")]
    Unaccounted(String),
    /// A check refused the update before anything changed.
    #[error("the update is refused: {0}")]
    Refused(crate::apply::Refusal),
    /// The update was asked to stop, and stopped before anything installed.
    #[error("the update was stopped")]
    Cancelled,
    /// libalpm could not download the update.
    #[error("cannot download the update")]
    Download(#[source] alpm::Error),
    /// libalpm could not install the update.
    #[error("cannot install the update")]
    Install(#[source] alpm::Error),
    /// Files already on the system are where an update's would go.
    #[error("{0}")]
    FileConflict(String),
    /// An update from the AUR could not be built or installed.
    #[error("cannot build the updates from the AUR (the whole account of it is in {})", log.display())]
    Build {
        /// The builds' log.
        log: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// A module the kernel that starts next has not could not be built or
    /// installed.
    #[error("{name}")]
    Module {
        /// The package that has the module.
        name: String,
        /// What failed.
        #[source]
        source: Box<Error>,
    },
    /// SaferUpdate's own release has to wait, or could not be checked.
    /// Temporary, with the rules' `[gateiron]`.
    #[error("{why}")]
    Itself {
        /// Why.
        why: String,
    },
    /// CachyOS's ranking of the mirrors failed.
    #[error("cannot rank the mirrors")]
    Ranking {
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// A file could not be read.
    #[error("cannot read {}", path.display())]
    Unreadable {
        /// The file.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// What SaferUpdate keeps, or what it changes, could not be written.
    #[error("cannot write {}", path.display())]
    State {
        /// Where.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// A file of rules could not be read.
    #[error("cannot read the rules in {}", path.display())]
    RulesUnreadable {
        /// The file.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// A file of rules does not describe the rules.
    #[error("the rules in {} are not valid: {why}", path.display())]
    RulesInvalid {
        /// The file.
        path: PathBuf,
        /// What is wrong with it, and where: the line, or the key.
        why: String,
    },
}

fn list(problems: &[Problem]) -> String {
    let problems: Vec<String> = problems.iter().map(ToString::to_string).collect();
    problems.join("; ")
}
