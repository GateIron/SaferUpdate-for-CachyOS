// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The record of a year of releases that the replay runs on, written by
//! `examples/replay-corpus.rs` to `corpus.json` beside this file. It holds
//! only what the rules read: for each package of one desktop, its builds and
//! the relations between them, and the kernel tracker's issues.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Corpus {
    pub packages: Vec<Package>,
    pub tracker: Tracker,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub name: String,
    pub repository: String,
    /// Whether it installs a kernel.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kernel: bool,
    /// Each version in Arch's archive, as Arch's archive dates it: what the
    /// release rule's history answers. None for CachyOS's own packages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uploaded: Vec<Uploaded>,
    /// Each build that reached the repositories, oldest first.
    pub builds: Vec<Build>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Uploaded {
    pub version: String,
    pub at: Timestamp,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub version: String,
    pub built: Timestamp,
    /// When it reached the repositories a machine updates from.
    pub offered: Timestamp,
    pub base: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// Its dependencies on packages in the corpus.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends: Vec<String>,
    /// What it provides that a package in the corpus depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<String>,
}

/// CachyOS's kernel tracker.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tracker {
    /// Where it is on GitHub.
    pub repository: String,
    /// Its issues that were open at some time the corpus covers.
    pub issues: Vec<Issue>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Issue {
    pub number: u64,
    /// Its title now: earlier titles are not kept.
    pub title: String,
    pub opened: Timestamp,
    /// When it was last closed, if it is closed now.
    pub closed: Option<Timestamp>,
}
