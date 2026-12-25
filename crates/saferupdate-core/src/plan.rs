// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The plan: what a full upgrade would install now, and what it holds back
//! and why. It is written as JSON, which `schema/plan.schema.json`
//! describes, and every view reads it rather than working it out again.

use crate::atomic;
use jiff::Timestamp;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fmt, io};

/// The version of the plan's format. It goes up only for a change that
/// breaks readers. These do not: a new field, which readers ignore; a new
/// `change`, which readers take as a package changing in a way they cannot
/// describe; and a new hold reason `kind`, which readers take as a package
/// waiting for a reason they cannot name. A new `status` would.
pub const FORMAT_VERSION: u32 = 1;

/// What a full upgrade would do now: every package it would change, and
/// whether that package installs or is held back, with what installs in
/// place of what is held back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(title = "SaferUpdate plan")]
pub struct Plan {
    /// The version of this format, which changes only when a reader would
    /// misread it.
    #[schemars(schema_with = "format_version_schema")]
    format_version: u32,
    /// When the plan was made, in seconds since the Unix epoch.
    created: u64,
    /// Bytes still to download for the packages that install.
    download_size: u64,
    /// Every package the upgrade would change, by name.
    packages: Vec<PlanEntry>,
    /// Older builds of boot packages that wait, from CachyOS's archive, that
    /// install in their place. A plan from before these were listed has
    /// none.
    #[serde(default)]
    archived: Vec<ArchivedEntry>,
    /// Updates to packages that no repository offers, by name. A plan from
    /// before these were listed has none.
    #[serde(default)]
    foreign: Vec<ForeignEntry>,
    /// What could not be checked or honoured while planning, for a person
    /// to read. A plan from before these were listed has none.
    #[serde(default)]
    warnings: Vec<String>,
}

fn format_version_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "const": FORMAT_VERSION })
}

impl Plan {
    /// A plan made at `created` from these entries, which it keeps in order
    /// of name.
    pub(crate) fn new(
        mut packages: Vec<PlanEntry>,
        archived: Vec<ArchivedEntry>,
        mut foreign: Vec<ForeignEntry>,
        created: SystemTime,
    ) -> Self {
        packages.sort_by(|a, b| a.package.name.cmp(&b.package.name));
        foreign.sort_by(|a, b| a.update.name.cmp(&b.update.name));
        let download_size = packages
            .iter()
            .filter(|entry| entry.status == Status::Install)
            .map(|entry| entry.package.download_size)
            .sum();
        Self {
            format_version: FORMAT_VERSION,
            created: created
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
            download_size,
            packages,
            archived,
            foreign,
            warnings: Vec::new(),
        }
    }

    /// Every package the upgrade would change, by name.
    #[must_use]
    pub fn packages(&self) -> &[PlanEntry] {
        &self.packages
    }

    /// The entry for a package, if the upgrade would change it.
    #[must_use]
    pub fn package(&self, name: &str) -> Option<&PlanEntry> {
        self.packages
            .binary_search_by(|entry| entry.package.name.as_str().cmp(name))
            .ok()
            .map(|index| &self.packages[index])
    }

    /// The archived builds that install in place of boot packages that wait.
    #[must_use]
    pub fn archived(&self) -> &[ArchivedEntry] {
        &self.archived
    }

    /// Every update to a package that no repository offers, by name.
    #[must_use]
    pub fn foreign(&self) -> &[ForeignEntry] {
        &self.foreign
    }

    /// What could not be checked or honoured while planning.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Notes something that could not be checked or honoured while
    /// planning.
    pub fn warn(&mut self, warning: String) {
        self.warnings.push(warning);
    }

    /// Whether anything installs with this plan.
    #[must_use]
    pub fn installs_anything(&self) -> bool {
        !self.archived.is_empty()
            || self
                .packages
                .iter()
                .any(|entry| entry.status == Status::Install)
    }

    /// Writes the plan to `path`, whole or not at all.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        let mut json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        json.push(b'\n');
        atomic::write(path, &json, 0o644)
    }
}

/// One package the upgrade would change, and what is decided for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlanEntry {
    /// The package.
    #[serde(flatten)]
    pub package: PendingUpgrade,
    /// Whether it installs.
    #[serde(flatten)]
    pub status: Status,
}

/// One package that a full upgrade would install.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PendingUpgrade {
    /// The package's name.
    pub name: String,
    /// The version that would be installed.
    pub version: String,
    /// The repository it would come from.
    pub repository: String,
    /// When that version was built, in seconds since the Unix epoch.
    pub build_date: i64,
    /// Bytes still to download, which is none once it is in the package
    /// cache.
    pub download_size: u64,
    /// What installing it changes.
    #[serde(flatten)]
    pub change: Change,
    /// The installed packages it replaces, which are removed when it
    /// installs.
    pub replaces: Vec<String>,
}

/// What installing a package changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "change", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Change {
    /// A newer version of an installed package.
    Upgrade {
        /// The version installed now.
        from: String,
    },
    /// A package new to the machine, installed in place of the ones it
    /// replaces.
    Replacement,
    /// A package new to the machine, which another one needs.
    Dependency(Need),
}

/// A dependency, and the package that has it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct Need {
    /// The dependency as the package states it, such as `libffi=3.8.2`.
    pub dependency: String,
    /// The package that has it.
    pub needed_by: String,
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} needs {}", self.needed_by, self.dependency)
    }
}

/// Whether a package installs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    /// It installs with this update.
    Install,
    /// It waits.
    Hold {
        /// Why it waits.
        reason: HoldReason,
    },
}

/// Why a package waits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum HoldReason {
    /// pacman's own configuration ignores it, or a package it replaces
    /// (`IgnorePkg` or `IgnoreGroup`).
    Ignored,
    /// No repository offers something it needs.
    MissingDependency(Need),
    /// More than one package could satisfy something it needs, and none of
    /// them has the dependency's exact name.
    AmbiguousDependency {
        /// The dependency.
        #[serde(flatten)]
        need: Need,
        /// The packages that could satisfy it.
        providers: Vec<String>,
    },
    /// Only packages that wait themselves could satisfy something it needs.
    HeldDependency {
        /// The dependency.
        #[serde(flatten)]
        need: Need,
        /// The waiting packages that could satisfy it.
        held: Vec<String>,
    },
    /// It conflicts with another package, which pacman would not remove.
    Conflict {
        /// The package that conflicts: this one, or one it brings in.
        package: String,
        /// The package it conflicts with.
        with: String,
    },
    /// It starts the machine, and this build has not been out long enough
    /// for reports of it failing to boot to come in.
    NewBootBuild {
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// It starts the machine, and CachyOS's kernel tracker has open reports
    /// that this build does not boot.
    ReportedBootBuild {
        /// The tracker's numbers for those reports.
        reports: Vec<u64>,
    },
    /// It starts the machine, and CachyOS's kernel tracker could not be read
    /// to check this build for reports of failing to boot.
    UncheckedBootBuild {
        /// When the tracker may be read again, in seconds since the Unix
        /// epoch, when it limits how often it is read and said so.
        #[serde(default)]
        readable_from: Option<i64>,
    },
    /// It begins a new series of a release, which has not been out long
    /// enough.
    NewSeries {
        /// The series, such as `6.33`.
        series: String,
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// This build of a release has not been out long enough.
    NewBuild {
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// It is built from the same source as a package that waits.
    SameSource {
        /// The package it waits for.
        waits_for: String,
    },
    /// It is released together with a package that waits.
    SameGroup {
        /// The package it waits for.
        waits_for: String,
        /// The group they are released in.
        group: String,
    },
    /// Its new build depends on a package that waits, and was built against
    /// that package's new build.
    DependsOnHeld {
        /// The package it waits for.
        waits_for: String,
        /// The dependency, as its new build states it.
        dependency: String,
    },
    /// A package that waits keeps a build, its installed one or an older one
    /// from CachyOS's archive, which needs a version of this one that the
    /// upgrade would replace.
    NeededByHeld {
        /// The package it waits for.
        waits_for: String,
        /// The dependency, as the build it keeps states it.
        dependency: String,
    },
    /// Every other package is built on one that waits.
    EverythingWaits {
        /// The package it waits for.
        waits_for: String,
    },
    /// Building it here needs the new version of a package that waits.
    BuildNeedsHeld {
        /// The package it waits for.
        waits_for: String,
        /// The build dependency.
        dependency: String,
    },
}

impl fmt::Display for HoldReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ignored => write!(f, "pacman's configuration ignores it or what it replaces"),
            Self::MissingDependency(need) => write!(f, "{need}, which no repository offers"),
            Self::AmbiguousDependency { need, providers } => {
                write!(
                    f,
                    "{need}, which {} could each satisfy",
                    providers.join(", ")
                )
            }
            Self::HeldDependency { need, held } => {
                write!(f, "{need}, which waits too ({})", held.join(", "))
            }
            Self::Conflict { package, with } => write!(f, "{package} conflicts with {with}"),
            Self::NewBootBuild { qualifies } => write!(
                f,
                "it starts the machine, and this build is new; it may install from {}",
                Moment(*qualifies)
            ),
            Self::ReportedBootBuild { reports } => {
                let reports: Vec<String> =
                    reports.iter().map(|number| format!("#{number}")).collect();
                write!(
                    f,
                    "CachyOS's kernel tracker has open reports that this build does not boot ({})",
                    reports.join(", ")
                )
            }
            Self::UncheckedBootBuild { readable_from } => {
                write!(
                    f,
                    "it starts the machine, and CachyOS's kernel tracker could not be checked for reports that it does not boot"
                )?;
                match readable_from {
                    Some(moment) => write!(f, "; it can be read again from {}", Moment(*moment)),
                    None => Ok(()),
                }
            }
            Self::NewSeries { series, qualifies } => write!(
                f,
                "{series} is a new series; it may install from {}",
                Moment(*qualifies)
            ),
            Self::NewBuild { qualifies } => {
                write!(
                    f,
                    "this build is new; it may install from {}",
                    Moment(*qualifies)
                )
            }
            Self::SameSource { waits_for } => {
                write!(
                    f,
                    "it is built from the same source as {waits_for}, which waits"
                )
            }
            Self::SameGroup { waits_for, group } => {
                write!(f, "it is released in {group} with {waits_for}, which waits")
            }
            Self::DependsOnHeld {
                waits_for,
                dependency,
            } => write!(f, "it needs {dependency}, and {waits_for} waits"),
            Self::NeededByHeld {
                waits_for,
                dependency,
            } => write!(
                f,
                "{waits_for} waits, and the build it keeps needs {dependency}"
            ),
            Self::EverythingWaits { waits_for } => {
                write!(f, "everything is built on {waits_for}, which waits")
            }
            Self::BuildNeedsHeld {
                waits_for,
                dependency,
            } => write!(f, "building it needs {dependency}, and {waits_for} waits"),
        }
    }
}

/// A moment in seconds since the Unix epoch, shown in UTC to the minute.
struct Moment(i64);

impl fmt::Display for Moment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match Timestamp::from_second(self.0) {
            Ok(moment) => write!(f, "{}", moment.strftime("%Y-%m-%d %H:%M UTC")),
            Err(_) => write!(f, "{} seconds since the Unix epoch", self.0),
        }
    }
}

/// An older build of a package, kept in CachyOS's archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArchivedBuild {
    /// The package's name.
    pub name: String,
    /// The build's version.
    pub version: String,
    /// The repository it was built for.
    pub repository: String,
    /// Where the archive keeps it.
    pub url: String,
    /// When the archive received it, in seconds since the Unix epoch.
    pub published: i64,
}

/// An update to a package that no repository in pacman's configuration
/// offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForeignUpdate {
    /// The package's name.
    pub name: String,
    /// The version that would be installed.
    pub version: String,
    /// The version installed now.
    pub from: String,
    /// Where the update comes from, such as `aur`.
    pub origin: String,
    /// How it is built.
    #[serde(flatten)]
    pub build: ForeignBuild,
}

/// How a foreign package is built.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "built", rename_all = "snake_case")]
pub enum ForeignBuild {
    /// Built here from source.
    Here {
        /// What building it needs: its dependencies and build dependencies.
        #[serde(skip)]
        needs: Vec<String>,
    },
    /// Built elsewhere, such as a `-bin` package or a release download.
    Prebuilt {
        /// What it depends on.
        #[serde(skip)]
        depends: Vec<String>,
    },
}

/// An older build from CachyOS's archive that installs in place of the build
/// offered, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArchivedEntry {
    /// The build.
    #[serde(flatten)]
    pub build: ArchivedBuild,
    /// Why the build offered waits. A plan from before this was listed has
    /// none.
    #[serde(default)]
    pub offered_waits: Option<HoldReason>,
    /// What it and the builds from the same source need of the packages the
    /// rules name as starting the machine, as they state it, such as
    /// `nvidia-utils=625.10.02`: the driver a kernel's module fits. A plan
    /// from before these were listed has none.
    #[serde(default)]
    pub fits: Vec<String>,
}

/// An update to a foreign package, and what is decided for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForeignEntry {
    /// The update.
    #[serde(flatten)]
    pub update: ForeignUpdate,
    /// Whether it installs.
    #[serde(flatten)]
    pub status: Status,
}
