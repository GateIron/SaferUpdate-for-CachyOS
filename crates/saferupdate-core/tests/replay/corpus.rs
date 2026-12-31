// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The year of releases that the replay runs on, written by
//! `examples/replay-corpus.rs` to `corpus.json` beside this file. It holds
//! only what the rules read.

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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kernel: bool,
    /// Each version uploaded to Arch's archive; none for CachyOS's packages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uploaded: Vec<Uploaded>,
    /// Those that reached the repositories, oldest first.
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
    /// Only those on packages in the corpus.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends: Vec<String>,
    /// Only what a package in the corpus depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provides: Vec<String>,
}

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
