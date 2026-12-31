// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What packages need that they do not say, learned by reading their files
//! once downloaded: a program built against a newer library than the one
//! installed can need what only the newer one has, with nothing in its package
//! to say so.

use crate::atomic;
use crate::plan::ForeignUpdate;
use crate::planner::Pending;
use alpm::{Depend, vercmp};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

/// What one build of a package needs and does not say.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LearnedNeed {
    /// The package.
    pub package: String,
    /// The build's version.
    pub version: String,
    /// What it needs, as a package would say it: `qt6-base>6.12.1-1`. With
    /// `any_of`, the library or symbol that one of those has.
    pub dependency: String,
    /// When nothing says which package has it, every one that may, as a
    /// package would say it. It needs one of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any_of: Vec<String>,
}

impl LearnedNeed {
    /// What it needs one of: all of `any_of`, or else its one dependency.
    pub(crate) fn options(&self) -> impl Iterator<Item = Depend> {
        let one = self.any_of.is_empty().then_some(&self.dependency);
        one.into_iter()
            .chain(&self.any_of)
            .map(|option| Depend::new(option.as_str()))
    }

    /// Its one dependency: none when any of several does, which a package has
    /// no way to say.
    fn dependency_alone(&self) -> Option<String> {
        self.any_of.is_empty().then(|| self.dependency.clone())
    }
}

/// Everything learned of the builds installed or that may install.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Learned {
    needs: BTreeSet<LearnedNeed>,
}

impl Learned {
    /// What is kept at `path`. When that cannot be read, which goes to
    /// standard error, nothing: what is missing is learned again.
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

    /// Adds `needs`, and says whether any of them is new.
    pub fn add(&mut self, needs: impl IntoIterator<Item = LearnedNeed>) -> bool {
        let known = self.needs.len();
        self.needs.extend(needs);
        self.needs.len() > known
    }

    pub(crate) fn of<'l>(
        &'l self,
        package: &str,
        version: &str,
    ) -> impl Iterator<Item = &'l LearnedNeed> {
        self.needs
            .iter()
            .filter(move |need| need.package == package && need.version == version)
    }

    /// Has each build in `pending` and `updates` depend on what was learned
    /// of it, but for what any of several has, and forgets what was learned of builds that are neither
    /// installed nor may install any more.
    pub(crate) fn apply(&mut self, pending: &mut Pending, updates: &mut [ForeignUpdate]) {
        self.needs.retain(|need| {
            let is_of = |name: &str, version: &str| name == need.package && version == need.version;
            let mut found = false;
            // What an update adds to the machine is among none of these.
            let mut new = true;
            for offer in &mut pending.offers {
                if offer.package.name == need.package {
                    new = false;
                    // The archive may have it, from before the one offered.
                    found |= offer.installed.as_ref().is_some_and(|installed| {
                        vercmp(need.version.as_str(), installed.version.as_str())
                            == Ordering::Greater
                            && vercmp(need.version.as_str(), offer.package.version.as_str())
                                == Ordering::Less
                    });
                }
                if is_of(&offer.package.name, &offer.package.version) {
                    offer.relations.depends.extend(need.dependency_alone());
                    found = true;
                }
                if let Some(installed) = &mut offer.installed
                    && is_of(&offer.package.name, &installed.version)
                {
                    installed.depends.extend(need.dependency_alone());
                    found = true;
                }
            }
            for kept in &mut pending.kept {
                new &= kept.name != need.package;
                if is_of(&kept.name, &kept.build.version) {
                    kept.build.depends.extend(need.dependency_alone());
                    found = true;
                }
            }
            for update in &mut *updates {
                new &= update.name != need.package;
                if is_of(&update.name, &update.version) {
                    update.depends.extend(need.dependency_alone());
                    found = true;
                }
            }
            found || new
        });
    }
}
