// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Builds that cannot be installed together, as both have the same file and
//! neither says that it conflicts with the other: found by comparing their
//! files once downloaded.

use crate::atomic;
use crate::plan::HoldReason;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

/// Two builds with a file in common.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileConflict {
    /// The package that was to install.
    pub package: String,
    /// Its version.
    pub version: String,
    /// The package it conflicts with.
    pub with: String,
    /// The version of that.
    pub with_version: String,
}

impl FileConflict {
    /// Each of the two, and why an update that would bring it waits.
    pub(crate) fn sides(&self) -> [(&str, HoldReason); 2] {
        [(&self.package, &self.with), (&self.with, &self.package)].map(|(package, with)| {
            let reason = HoldReason::Conflict {
                package: package.clone(),
                with: with.clone(),
            };
            (package.as_str(), reason)
        })
    }
}

/// Every such conflict found between builds that may still install.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FileConflicts {
    found: BTreeSet<FileConflict>,
}

impl FileConflicts {
    /// What is kept at `path`. When that cannot be read, which goes to
    /// standard error, nothing: what is missing is found again.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let read = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        };
        read.unwrap_or_else(|error| {
            eprintln!("{}: {error}", path.display());
            Self::default()
        })
    }

    /// Keeps it at `path`.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        atomic::write(path, &json, 0o644)
    }

    /// Adds `found`, and says whether any of it is new.
    pub fn add(&mut self, found: impl IntoIterator<Item = FileConflict>) -> bool {
        let known = self.found.len();
        self.found.extend(found);
        self.found.len() > known
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &FileConflict> {
        self.found.iter()
    }

    /// Those between two of `builds`, each a package's name and version.
    pub(crate) fn among<'c>(
        &'c self,
        builds: &BTreeMap<&str, &str>,
    ) -> impl Iterator<Item = &'c FileConflict> {
        let has = |name: &str, version: &str| builds.get(name) == Some(&version);
        self.found.iter().filter(move |conflict| {
            has(&conflict.package, &conflict.version) && has(&conflict.with, &conflict.with_version)
        })
    }

    /// The one of `conflict` with a file that was the other's, and that other,
    /// if the build `offered` of it has that no more.
    pub(crate) fn moved<'c>(
        &self,
        conflict: &'c FileConflict,
        offered: &BTreeMap<&str, &str>,
    ) -> Option<(&'c str, &'c str)> {
        let FileConflict {
            package,
            version,
            with,
            with_version,
        } = conflict;
        let (one, other) = ((package, version), (with, with_version));
        let mut sides = [(one, other), (other, one)].into_iter();
        let ((new, _), (old, _)) = sides.find(|((new, version), (old, old_version))| {
            offered.get(old.as_str()).is_some_and(|&next| {
                let both = BTreeMap::from([(new.as_str(), version.as_str()), (old, next)]);
                next != *old_version
                    && offered.get(new.as_str()) == Some(&version.as_str())
                    && self.among(&both).next().is_none()
            })
        })?;
        Some((new, old))
    }

    /// Forgets those with a build that `may_be_installed`, asked by name and
    /// version, says never will be again.
    pub(crate) fn keep(&mut self, may_be_installed: impl Fn(&str, &str) -> bool) {
        self.found.retain(|conflict| {
            may_be_installed(&conflict.package, &conflict.version)
                && may_be_installed(&conflict.with, &conflict.with_version)
        });
    }
}
