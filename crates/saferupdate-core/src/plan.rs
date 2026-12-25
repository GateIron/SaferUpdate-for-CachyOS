// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The plan: what a full upgrade would install now, and what it holds back
//! and why. It is written as JSON, which `schema/plan.schema.json`
//! describes, and every view reads it rather than working it out again.

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::Serialize;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// The version of the plan's format. It goes up only for a change that
/// breaks readers. These do not: a new field, which readers ignore; a new
/// `change`, which readers take as a package changing in a way they cannot
/// describe; and a new hold reason `kind`, which readers take as a package
/// waiting for a reason they cannot name. A new `status` would.
pub const FORMAT_VERSION: u32 = 1;

/// What a full upgrade would do now: every package it would change, and
/// whether that package installs or is held back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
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
}

fn format_version_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "const": FORMAT_VERSION })
}

impl Plan {
    /// A plan made at `created` from these entries, which it keeps in order
    /// of name.
    pub(crate) fn new(mut packages: Vec<PlanEntry>, created: SystemTime) -> Self {
        packages.sort_by(|a, b| a.package.name.cmp(&b.package.name));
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
}

/// One package the upgrade would change, and what is decided for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PlanEntry {
    /// The package.
    #[serde(flatten)]
    pub package: PendingUpgrade,
    /// Whether it installs.
    #[serde(flatten)]
    pub status: Status,
}

/// One package that a full upgrade would install.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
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
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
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
        }
    }
}
