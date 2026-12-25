// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the rules learn from outside the machine: CachyOS's kernel tracker,
//! CachyOS's archive of older builds, and Arch's archive of every release.
//! Each is a trait, so that planning runs the same on recorded answers as on
//! live ones, which [`crate::web`] reads.

use crate::plan::ArchivedBuild;
use crate::planner::Relations;
use serde::{Deserialize, Serialize};
use std::error::Error as StdError;
use std::sync::Arc;

/// An open issue in CachyOS's kernel tracker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// The issue's number.
    pub number: u64,
    /// Its title. Bodies are not read: every build is named in many of them.
    pub title: String,
    /// When it was opened, in seconds since the Unix epoch.
    pub opened: i64,
}

/// A version of a package as it was first published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The version.
    pub version: String,
    /// When it was published, in seconds since the Unix epoch.
    pub date: i64,
}

/// CachyOS's kernel tracker.
pub trait Tracker {
    /// The issues open now.
    ///
    /// # Errors
    ///
    /// When the tracker cannot be read.
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable>;
}

/// CachyOS's archive of the last few builds of its packages.
pub trait Archive {
    /// The builds of `package` that the archive keeps for `repository`.
    ///
    /// # Errors
    ///
    /// When the archive cannot be read.
    fn builds(
        &mut self,
        repository: &str,
        package: &str,
    ) -> Result<Vec<ArchivedBuild>, Unavailable>;

    /// How an archived build relates to other packages.
    ///
    /// # Errors
    ///
    /// When the build cannot be read.
    fn relations(&mut self, build: &ArchivedBuild) -> Result<Relations, Unavailable>;
}

/// Arch's archive of every version it has published.
pub trait History {
    /// Every version of `package` Arch has published, each with when it
    /// first was. None when Arch has never carried the package.
    ///
    /// # Errors
    ///
    /// When the archive cannot be read.
    fn published(&mut self, package: &str) -> Result<Vec<Published>, Unavailable>;
}

/// The sources the rules read.
pub struct Sources<'a> {
    /// CachyOS's kernel tracker.
    pub tracker: &'a mut dyn Tracker,
    /// CachyOS's archive.
    pub archive: &'a mut dyn Archive,
    /// Arch's archive.
    pub history: &'a mut dyn History,
}

/// A source that could not answer.
#[derive(Clone, Debug, thiserror::Error)]
#[error("cannot read {location}")]
pub struct Unavailable {
    /// Where it was read from.
    pub location: String,
    /// Why it could not be.
    #[source]
    pub source: Arc<dyn StdError + Send + Sync>,
    /// When it may be read again, in seconds since the Unix epoch, when it
    /// limits how often it is read and said so.
    pub readable_from: Option<i64>,
}

impl Unavailable {
    /// A source at `location` that could not answer because of `source`.
    pub fn new(
        location: impl Into<String>,
        source: impl Into<Box<dyn StdError + Send + Sync>>,
    ) -> Self {
        Self {
            location: location.into(),
            source: Arc::from(source.into()),
            readable_from: None,
        }
    }

    /// The same, from a source that may be read again at `moment`, in
    /// seconds since the Unix epoch.
    #[must_use]
    pub fn readable_from(self, moment: i64) -> Self {
        Self {
            readable_from: Some(moment),
            ..self
        }
    }
}
