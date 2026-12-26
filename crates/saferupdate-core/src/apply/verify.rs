// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a prepared transaction must do to be the plan: install exactly the
//! packages the plan installs, at their versions from their repositories,
//! and the archived builds it chose and GateIron's releases, from their
//! files, and remove exactly what those replace and what the plan removes
//! from their way. libalpm prepares the
//! transaction on databases that may have moved since the plan was made.

use super::interrupted::{Installing, Source};
use crate::plan::{ForeignUpdate, Plan, Status};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// What the plan expects a transaction to do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Expected {
    installs: BTreeMap<String, Build>,
    removes: BTreeSet<String>,
}

/// A version of a package, and the repository it comes from: none for one
/// loaded from its file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Build {
    pub(super) version: String,
    pub(super) repository: Option<String>,
}

impl fmt::Display for Build {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.repository {
            Some(repository) => write!(f, "{} from {repository}", self.version),
            None => write!(f, "{} from its file", self.version),
        }
    }
}

impl Expected {
    /// The updates from the AUR in `updates`, from the files built.
    pub(super) fn built<'u>(updates: impl IntoIterator<Item = &'u ForeignUpdate>) -> Self {
        let installs = updates
            .into_iter()
            .map(|update| {
                let build = Build {
                    version: update.version.clone(),
                    repository: None,
                };
                (update.name.clone(), build)
            })
            .collect();
        Self {
            installs,
            removes: BTreeSet::new(),
        }
    }

    /// The packages `names`, removed.
    pub(super) fn removing(names: &[String]) -> Self {
        Self {
            installs: BTreeMap::new(),
            removes: names.iter().cloned().collect(),
        }
    }

    /// What `installing` was doing, done again: each package it adds, at
    /// its version from where it came, and each it removes that is still
    /// `installed`, by name and version.
    pub(super) fn again(installing: &Installing, installed: impl Fn(&str, &str) -> bool) -> Self {
        let installs = installing
            .adds
            .iter()
            .map(|add| {
                let repository = match &add.source {
                    Source::Repository { name } => Some(name.clone()),
                    Source::File { .. } => None,
                };
                let build = Build {
                    version: add.version.clone(),
                    repository,
                };
                (add.name.clone(), build)
            })
            .collect();
        let removes = installing
            .removes
            .iter()
            .filter(|removal| installed(&removal.name, &removal.version))
            .map(|removal| removal.name.clone())
            .collect();
        Self { installs, removes }
    }

    pub(super) fn of(plan: &Plan) -> Self {
        let mut installs = BTreeMap::new();
        let mut removes = BTreeSet::new();
        for entry in plan.packages() {
            if entry.status == Status::Install {
                let build = Build {
                    version: entry.package.version.clone(),
                    repository: Some(entry.package.repository.clone()),
                };
                installs.insert(entry.package.name.clone(), build);
                removes.extend(entry.package.replaces.iter().cloned());
            }
        }
        removes.extend(plan.removals().iter().map(|removal| removal.name.clone()));
        for archived in plan.archived() {
            let build = Build {
                version: archived.build.version.clone(),
                repository: None,
            };
            installs.insert(archived.build.name.clone(), build);
        }
        for update in plan.gateiron_installs() {
            let build = Build {
                version: update.version.clone(),
                repository: None,
            };
            installs.insert(update.name.clone(), build);
        }
        Self { installs, removes }
    }

    /// Whether it installs nothing and removes nothing.
    pub(super) fn is_empty(&self) -> bool {
        self.installs.is_empty() && self.removes.is_empty()
    }

    /// Takes out the packages named and what they replace, as a
    /// transaction of their own, leaving the rest.
    pub(super) fn split_off(&mut self, names: &[String]) -> Self {
        let installs = names
            .iter()
            .filter_map(|name| Some((name.clone(), self.installs.remove(name)?)))
            .collect();
        Self {
            installs,
            removes: BTreeSet::new(),
        }
    }

    /// How a transaction installing `installs`, by name, and removing
    /// `removes` differs from what is expected. None means it is the plan.
    pub(super) fn differences<'a>(
        &self,
        installs: impl IntoIterator<Item = (&'a str, Build)>,
        removes: impl IntoIterator<Item = &'a str>,
    ) -> Vec<Difference> {
        let installs: BTreeMap<&str, Build> = installs.into_iter().collect();
        let removes: BTreeSet<&str> = removes.into_iter().collect();
        let mut differences = Vec::new();
        for (name, build) in &self.installs {
            match installs.get(name.as_str()) {
                None => differences.push(Difference::NotInstalled {
                    name: name.clone(),
                    version: build.to_string(),
                }),
                Some(found) if found != build => differences.push(Difference::OtherVersion {
                    name: name.clone(),
                    planned: build.to_string(),
                    found: found.to_string(),
                }),
                Some(_) => {}
            }
        }
        for (name, build) in &installs {
            if !self.installs.contains_key(*name) {
                differences.push(Difference::AlsoInstalled {
                    name: (*name).to_owned(),
                    version: build.to_string(),
                });
            }
        }
        for name in &self.removes {
            if !removes.contains(name.as_str()) {
                differences.push(Difference::NotRemoved(name.clone()));
            }
        }
        for name in removes {
            if !self.removes.contains(name) {
                differences.push(Difference::AlsoRemoved(name.to_owned()));
            }
        }
        differences
    }
}

/// One way a transaction differs from the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Difference {
    /// It would not install a package the plan installs.
    NotInstalled {
        /// The package.
        name: String,
        /// The version the plan installs, and where from.
        version: String,
    },
    /// It would install a package at another version, or from elsewhere,
    /// than the plan's.
    OtherVersion {
        /// The package.
        name: String,
        /// The version the plan installs, and where from.
        planned: String,
        /// The version it would install, and where from.
        found: String,
    },
    /// It would install a package the plan does not.
    AlsoInstalled {
        /// The package.
        name: String,
        /// The version it would install, and where from.
        version: String,
    },
    /// It would not remove a package the plan removes.
    NotRemoved(String),
    /// It would remove a package the plan does not.
    AlsoRemoved(String),
    /// It would remove another version of a package than the plan's.
    OtherRemoved {
        /// The package.
        name: String,
        /// The version the plan removes.
        planned: String,
        /// The version installed.
        found: String,
    },
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled { name, version } => {
                write!(f, "{name} {version} would not install")
            }
            Self::OtherVersion {
                name,
                planned,
                found,
            } => write!(f, "{name} would install at {found}, not {planned}"),
            Self::AlsoInstalled { name, version } => {
                write!(f, "{name} {version} would install too")
            }
            Self::NotRemoved(name) => write!(f, "{name} would not be removed"),
            Self::AlsoRemoved(name) => write!(f, "{name} would be removed too"),
            Self::OtherRemoved {
                name,
                planned,
                found,
            } => write!(f, "{name} would be removed at {found}, not {planned}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Build, Difference, Expected};
    use std::collections::{BTreeMap, BTreeSet};

    fn core(version: &str) -> Build {
        Build {
            version: version.to_owned(),
            repository: Some("core".to_owned()),
        }
    }

    fn expected() -> Expected {
        Expected {
            installs: BTreeMap::from([
                ("editor".to_owned(), core("2-1")),
                ("libnew".to_owned(), core("1-1")),
            ]),
            removes: BTreeSet::from(["libold".to_owned()]),
        }
    }

    #[test]
    fn the_plan_itself_has_no_differences() {
        let differences = expected().differences(
            [("editor", core("2-1")), ("libnew", core("1-1"))],
            ["libold"],
        );
        assert_eq!(differences, []);
    }

    #[test]
    fn a_held_package_pulled_in_is_a_difference() {
        let differences = expected().differences(
            [
                ("editor", core("2-1")),
                ("libnew", core("1-1")),
                ("spellcheck", core("3-1")),
            ],
            ["libold"],
        );
        assert_eq!(
            differences,
            [Difference::AlsoInstalled {
                name: "spellcheck".to_owned(),
                version: "3-1 from core".to_owned()
            }]
        );
        assert_eq!(
            differences[0].to_string(),
            "spellcheck 3-1 from core would install too"
        );
    }

    #[test]
    fn every_kind_of_difference_is_found() {
        let elsewhere = Build {
            version: "1-1".to_owned(),
            repository: Some("testing".to_owned()),
        };
        let differences = expected().differences(
            [("editor", core("2-2")), ("libnew", elsewhere)],
            ["libold", "keeper"],
        );
        assert_eq!(
            differences,
            [
                Difference::OtherVersion {
                    name: "editor".to_owned(),
                    planned: "2-1 from core".to_owned(),
                    found: "2-2 from core".to_owned()
                },
                Difference::OtherVersion {
                    name: "libnew".to_owned(),
                    planned: "1-1 from core".to_owned(),
                    found: "1-1 from testing".to_owned()
                },
                Difference::AlsoRemoved("keeper".to_owned()),
            ]
        );
    }

    #[test]
    fn packages_split_off_leave_the_rest() {
        let mut rest = expected();
        let first = rest.split_off(&["libnew".to_owned()]);
        assert_eq!(first.differences([("libnew", core("1-1"))], []), []);
        assert_eq!(rest.differences([("editor", core("2-1"))], ["libold"]), []);
    }
}
