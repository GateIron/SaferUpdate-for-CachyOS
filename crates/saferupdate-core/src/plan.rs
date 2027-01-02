// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The plan: what a full upgrade would install now, and what it holds back and
//! why. It is written as JSON, which `schema/plan.schema.json` describes.

use crate::atomic;
use crate::pacman::Ignored;
use crate::record::Held;
use crate::sources::NewsItem;
use alpm::{Dep, Depend};
use alpm_utils::depends::{satisfies_dep, satisfies_provide};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Not;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{fmt, io};

/// The version of the plan's format. It goes up only for a change that breaks
/// readers, such as a new `status`. These do not: a new field, which readers
/// ignore, and which needs a default here so that older plans still read; and
/// a new `change` or hold reason `kind`, which readers take as one they cannot
/// name.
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
    /// install in their place.
    #[serde(default)]
    archived: Vec<ArchivedEntry>,
    /// Older builds of boot packages that wait, as the builds offered do, that
    /// would install in their place as their own waits end, the soonest first.
    #[serde(default)]
    upcoming: Vec<Upcoming>,
    /// The installed packages it removes because they are in its way, by name,
    /// besides those that what installs replaces.
    #[serde(default)]
    removals: Vec<Removal>,
    /// The packages of which only one can stay, for a person to choose.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    conflicts: Vec<PackageConflict>,
    /// Updates to packages that no repository offers, by name.
    #[serde(default)]
    foreign: Vec<ForeignEntry>,
    /// The updates that install together or not at all, or are released
    /// together, in order of their first package's name.
    #[serde(default)]
    sets: Vec<Set>,
    /// The news items that ask for manual steps and have not been
    /// acknowledged, the oldest first.
    #[serde(default)]
    news: Vec<Notice>,
    /// Whether the boot menu will offer a snapshot taken as an update starts.
    #[serde(default)]
    snapshots: bool,
    /// What could not be checked or honoured while planning, for a person to
    /// read.
    #[serde(default)]
    warnings: Vec<String>,
    /// What installs only with programs built here for it.
    #[serde(skip)]
    dependents: Vec<Dependents>,
    #[serde(skip)]
    dropped: BTreeSet<DroppedSoname>,
    /// What pacman's configuration ignores still, when a person unlocked some
    /// of it.
    #[serde(skip)]
    left_ignored: Option<Ignored>,
}

/// A soname that a foreign package declares and a library's new build drops.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DroppedSoname {
    pub library: String,
    pub soname: String,
    /// The foreign package.
    pub program: String,
}

/// Updates that install together or not at all, as some of them are built
/// here for the others: a library, a language or a kernel, all that needs its
/// new build, and the programs from the AUR that do not work with it until
/// they are built again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Dependents {
    /// The packages from the repositories, by name.
    pub packages: BTreeSet<String>,
    /// What is built here, by name.
    pub programs: BTreeSet<String>,
    /// Whether the packages install though a program cannot be built, as one
    /// of them fixes a flaw under attack.
    pub urgent: bool,
}

fn format_version_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "const": FORMAT_VERSION })
}

impl Plan {
    /// Sorts `packages`, which `package` searches by name, and `foreign`.
    pub(crate) fn new(
        mut packages: Vec<PlanEntry>,
        archived: Vec<ArchivedEntry>,
        removals: Vec<Removal>,
        mut foreign: Vec<ForeignEntry>,
        news: Vec<Notice>,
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
            upcoming: Vec::new(),
            removals,
            conflicts: Vec::new(),
            foreign,
            sets: Vec::new(),
            news,
            snapshots: false,
            warnings: Vec::new(),
            dependents: Vec::new(),
            dropped: BTreeSet::new(),
            left_ignored: None,
        }
    }

    pub(crate) fn with_dependents(
        mut self,
        dependents: Vec<Dependents>,
        dropped: BTreeSet<DroppedSoname>,
    ) -> Self {
        self.dependents = dependents;
        self.dropped = dropped;
        self
    }

    pub(crate) fn dependents(&self) -> &[Dependents] {
        &self.dependents
    }

    /// The part of this plan that installs only the packages it `installs`, by
    /// name. Of the others, those in `waiting` wait in it for the reason there.
    pub(crate) fn part(
        &self,
        installs: impl Fn(&str) -> bool,
        waiting: &BTreeMap<String, HoldReason>,
    ) -> Self {
        let mut part = self.clone();
        part.packages.retain_mut(|entry| {
            let name = &entry.package.name;
            if entry.status != Status::Install || installs(name) {
                return true;
            }
            let Some(reason) = waiting.get(name) else {
                return false;
            };
            entry.status = Status::Hold {
                reason: reason.clone(),
            };
            true
        });
        // Those from the AUR are built for it, and install apart.
        part.foreign
            .retain_mut(|ForeignEntry { update, status, .. }| {
                let is_release = update.origin == Origin::GateIron && *status == Status::Install;
                if !is_release || installs(&update.name) {
                    return true;
                }
                let Some(reason) = waiting.get(&update.name) else {
                    return false;
                };
                *status = Status::Hold {
                    reason: reason.clone(),
                };
                true
            });
        part.archived.retain(|entry| installs(&entry.build.name));
        part.removals.retain(|removal| match &removal.because {
            InTheWay::Conflict { with } | InTheWay::Chosen { with } => installs(with),
            InTheWay::Obsolete { .. } => installs(&removal.name),
        });
        part
    }

    /// This plan where the new builds of `updates` install with the rest, so
    /// that nothing those drop is needed for them.
    pub(crate) fn with_built(mut self, updates: &[&ForeignUpdate]) -> Self {
        let is_built = |program: &str| updates.iter().any(|update| update.name == program);
        self.dropped.retain(|dropped| !is_built(&dropped.program));
        self
    }

    pub(crate) fn with_upcoming(mut self, upcoming: Vec<Upcoming>) -> Self {
        self.upcoming = upcoming;
        self
    }

    pub(crate) fn with_conflicts(mut self, conflicts: Vec<PackageConflict>) -> Self {
        self.conflicts = conflicts;
        self
    }

    pub(crate) fn with_picking(
        mut self,
        mut picking: BTreeMap<String, Picking>,
        sets: Vec<Set>,
    ) -> Self {
        let packages = self
            .packages
            .iter_mut()
            .map(|entry| (&entry.package.name, &mut entry.picking));
        let foreign = self
            .foreign
            .iter_mut()
            .map(|entry| (&entry.update.name, &mut entry.picking));
        for (name, entry) in packages.chain(foreign) {
            if let Some(picking) = picking.remove(name) {
                *entry = picking;
            }
        }
        self.sets = sets;
        self
    }

    /// Every package the upgrade would change, by name.
    #[must_use]
    pub fn packages(&self) -> &[PlanEntry] {
        &self.packages
    }

    /// The names of the packages that wait because the package manager cannot
    /// install them, or one that they wait for.
    pub(crate) fn refused(&self) -> BTreeSet<&str> {
        let reason = |name: &str| match &self.package(name)?.status {
            Status::Hold { reason } => Some(reason),
            Status::Install => None,
        };
        let names = self
            .packages
            .iter()
            .map(|entry| entry.package.name.as_str());
        names
            .filter(|name| HoldReason::comes_of_refusal(name, reason))
            .collect()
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

    /// The older builds that would install as their own waits end, the soonest
    /// first.
    #[must_use]
    pub fn upcoming(&self) -> &[Upcoming] {
        &self.upcoming
    }

    /// The installed packages it removes because they are in its way, by name.
    #[must_use]
    pub fn removals(&self) -> &[Removal] {
        &self.removals
    }

    /// The packages of which only one can stay, for a person to choose.
    #[must_use]
    pub fn conflicts(&self) -> &[PackageConflict] {
        &self.conflicts
    }

    /// The conflict a person may end as `is_shown` tells, and how.
    pub fn offered_choice(
        &self,
        is_shown: impl Fn(&PackageConflict, &ConflictChoice) -> bool,
    ) -> Option<(&PackageConflict, &ConflictChoice)> {
        self.conflicts.iter().find_map(|conflict| {
            let mut choices = conflict.choices.iter();
            let choice = choices.find(|choice| choice.may_be_made && is_shown(conflict, choice))?;
            Some((conflict, choice))
        })
    }

    /// Every update to a package that no repository offers, by name.
    #[must_use]
    pub fn foreign(&self) -> &[ForeignEntry] {
        &self.foreign
    }

    /// The foreign updates that install.
    pub fn foreign_installs(&self) -> impl Iterator<Item = &ForeignUpdate> {
        self.foreign
            .iter()
            .filter(|entry| entry.status == Status::Install)
            .map(|entry| &entry.update)
    }

    /// The foreign updates that install and are built here, from the AUR.
    pub fn builds(&self) -> impl Iterator<Item = &ForeignUpdate> {
        self.foreign_installs()
            .filter(|update| update.origin == Origin::Aur)
    }

    /// The foreign updates that install from GateIron's releases, with the
    /// rest of the update. Temporary.
    pub fn gateiron_installs(&self) -> impl Iterator<Item = &ForeignUpdate> {
        self.foreign_installs()
            .filter(|update| update.origin == Origin::GateIron)
    }

    /// The updates that install or are released together.
    #[must_use]
    pub fn sets(&self) -> &[Set] {
        &self.sets
    }

    /// The news items that ask for manual steps and have not been
    /// acknowledged.
    #[must_use]
    pub fn news(&self) -> &[Notice] {
        &self.news
    }

    /// The dependencies libalpm takes as installed while the plan installs:
    /// the sonames that foreign packages declare, which the libraries it
    /// upgrades no longer provide.
    #[must_use]
    pub fn assumed(&self) -> Vec<String> {
        let installs = |library: &str| {
            self.package(library)
                .is_some_and(|entry| entry.status == Status::Install)
        };
        let dropped = self.dropped.iter();
        let sonames: BTreeSet<&String> = dropped
            .filter(|dropped| installs(&dropped.library))
            .map(|dropped| &dropped.soname)
            .collect();
        sonames.into_iter().cloned().collect()
    }

    /// What could not be checked or honoured while planning.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub(crate) fn left_ignored(&self) -> Option<&Ignored> {
        self.left_ignored.as_ref()
    }

    /// Has it install what a person unlocked, with the rest still `left`.
    pub(crate) fn ignore_only(&mut self, left: Option<&Ignored>) {
        self.left_ignored = left.cloned();
    }

    /// Notes whether snapshots `are_offered` in the boot menu.
    pub(crate) fn note_snapshots(&mut self, are_offered: bool) {
        self.snapshots = are_offered;
    }

    /// Notes what `changes` says each update from the AUR that waits changes in
    /// how it is built.
    pub(crate) fn note_build_changes(
        &mut self,
        changes: impl Fn(&ForeignUpdate) -> Vec<BuildChange>,
    ) {
        for entry in &mut self.foreign {
            if entry.update.origin == Origin::Aur && entry.status != Status::Install {
                entry.update.build_changes = changes(&entry.update);
            }
        }
    }

    /// Notes which archived builds `downloaded` says are, by address, and how
    /// much `size` says each update from the AUR downloads.
    pub(crate) fn note_downloads(
        &mut self,
        downloaded: impl Fn(&str) -> bool,
        size: impl Fn(&ForeignUpdate) -> Option<u64>,
    ) {
        for entry in &mut self.archived {
            entry.downloaded = downloaded(&entry.build.url);
        }
        for entry in self.upcoming.iter_mut().flat_map(|group| &mut group.builds) {
            entry.downloaded = downloaded(&entry.build.url);
        }
        for entry in &mut self.foreign {
            if entry.update.origin == Origin::Aur {
                entry.update.size = size(&entry.update);
            }
        }
    }

    /// Adds to the `warnings`.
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
            || self
                .foreign
                .iter()
                .any(|entry| entry.status == Status::Install)
    }

    /// The plan kept at `path`.
    ///
    /// # Errors
    ///
    /// When it cannot be read, or is not a plan.
    pub fn read(path: &Path) -> io::Result<Self> {
        serde_json::from_slice(&std::fs::read(path)?).map_err(io::Error::other)
    }

    /// When it was made, in seconds since the Unix epoch.
    #[must_use]
    pub const fn created(&self) -> u64 {
        self.created
    }

    /// Everything that waits, and why: the packages, then the foreign
    /// updates.
    pub fn held(&self) -> impl Iterator<Item = Held> {
        let packages = self
            .packages
            .iter()
            .map(|entry| (&entry.package.name, &entry.package.version, &entry.status));
        let foreign = self
            .foreign
            .iter()
            .map(|entry| (&entry.update.name, &entry.update.version, &entry.status));
        packages
            .chain(foreign)
            .filter_map(|(name, version, status)| match status {
                Status::Hold { reason } => Some(Held {
                    name: name.clone(),
                    version: version.clone(),
                    reason: reason.clone(),
                }),
                Status::Install => None,
            })
    }

    /// What a person may install though it waits, as it would be shown to
    /// them.
    #[must_use]
    pub fn set_aside(&self) -> Vec<Held> {
        self.held()
            .filter(|held| held.reason.may_be_approved())
            .collect()
    }

    /// Whether `provider` is one a person may choose for the update `name` to
    /// `version`.
    #[must_use]
    pub fn offers_provider(&self, name: &str, version: &str, provider: &str) -> bool {
        let packages = self.packages.iter().map(|entry| {
            let package = &entry.package;
            (&package.name, &package.version, &entry.picking)
        });
        let foreign = self.foreign.iter().map(|entry| {
            let update = &entry.update;
            (&update.name, &update.version, &entry.picking)
        });
        packages
            .chain(foreign)
            .filter(|(offered, to, _)| *offered == name && *to == version)
            .flat_map(|(_, _, picking)| &picking.providers)
            .any(|offered| offered.name == provider)
    }

    /// Every reason only a person's word lifts, with the update it holds:
    /// also of those that wait for something else first.
    #[must_use]
    pub fn approvable(&self) -> Vec<Held> {
        let packages = self.packages.iter().map(|entry| {
            let package = &entry.package;
            (
                &package.name,
                &package.version,
                &entry.status,
                &entry.picking,
            )
        });
        let foreign = self.foreign.iter().map(|entry| {
            let update = &entry.update;
            (&update.name, &update.version, &entry.status, &entry.picking)
        });
        packages
            .chain(foreign)
            .flat_map(|(name, version, status, picking)| {
                let main = match status {
                    Status::Hold { reason } => Some(reason),
                    Status::Install => None,
                };
                main.into_iter()
                    .chain(&picking.also)
                    .filter(|reason| reason.may_be_approved() || reason.is_lock())
                    .map(|reason| Held {
                        name: name.clone(),
                        version: version.clone(),
                        reason: reason.clone(),
                    })
            })
            .collect()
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

/// A news item that asks for manual steps, and what waits until it is
/// acknowledged. What is built on that waits too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Notice {
    /// The item.
    #[serde(flatten)]
    pub item: NewsItem,
    /// What changes with its title, link or text, and acknowledges it as it
    /// is here: empty in a plan from 0.9.3 or before, which does not say what
    /// it holds either.
    #[serde(default)]
    pub digest: String,
    /// Whether every update waits, as it does not say which packages it is
    /// about.
    #[serde(default)]
    pub holds_everything: bool,
    /// The updates it is about, by name: none when it holds everything, or
    /// when no package it is about has an update.
    #[serde(default)]
    pub packages: BTreeSet<String>,
}

impl Notice {
    /// What the service's `AcknowledgeNews` takes for it.
    #[must_use]
    pub fn key(&self) -> &str {
        if self.digest.is_empty() {
            &self.item.id
        } else {
            &self.digest
        }
    }

    /// Whether the update of `package` waits for this.
    pub(crate) fn holds(&self, package: &str) -> bool {
        self.holds_everything || self.packages.contains(package)
    }

    /// Why what waits for this does.
    pub(crate) fn reason(&self) -> HoldReason {
        HoldReason::UnreadNews {
            title: self.item.title.clone(),
            link: self.item.link.clone(),
        }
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
    /// What picking it by hand comes with.
    #[serde(flatten)]
    pub picking: Picking,
}

/// What picking an update by hand comes with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Picking {
    /// Whether a person may pick it, even if it waits.
    #[serde(default)]
    pub may_be_picked: bool,
    /// Whether, though they may not, a person may install it by itself with
    /// what it needs, once warned of what locks any of those.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub may_be_unlocked: bool,
    /// The other updates it needs, by name, which install with it.
    #[serde(default)]
    pub needs: BTreeSet<String>,
    /// Why else it waits, besides its `reason`.
    #[serde(default)]
    pub also: Vec<HoldReason>,
    /// What else unlocking it changes.
    #[serde(default, skip_serializing_if = "Consequences::is_empty")]
    pub unlocking: Consequences,
    /// The packages to choose from, when it waits only because several
    /// provide what it needs: it installs with any of these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<Provider>,
}

/// What installing a locked update changes, besides the updates it needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Consequences {
    /// The packages new to the computer that install with it, by name.
    pub adds: BTreeSet<String>,
    /// The installed packages that it removes, by name.
    pub removes: BTreeSet<String>,
}

impl Consequences {
    fn is_empty(&self) -> bool {
        self.adds.is_empty() && self.removes.is_empty()
    }
}

/// One of several packages that provide what an update needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Provider {
    /// The package's name.
    pub name: String,
    /// What it is, as its repository says.
    pub description: Option<String>,
    /// Whether it is the usual choice.
    pub usual: bool,
    /// The other updates that install with it, by name.
    pub needs: BTreeSet<String>,
}

/// Updates that install together or not at all, or are released together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Set {
    /// What they are all built from, or the group they are released in, when
    /// that is one.
    pub name: Option<String>,
    /// Their names, in order: two at least.
    pub packages: Vec<String>,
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
    /// Bytes still to download: none once it is in the package cache.
    pub download_size: u64,
    /// Bytes its file has, downloaded or not. 0 in a plan from before this was
    /// listed.
    #[serde(default)]
    pub size: u64,
    /// What installing it changes.
    #[serde(flatten)]
    pub change: Change,
    /// The installed packages it replaces, which are removed when it
    /// installs.
    pub replaces: Vec<String>,
}

/// Two packages that have the same file, so that only one can stay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageConflict {
    /// The package whose update found it.
    pub package: String,
    /// The version that would be installed of it.
    pub version: String,
    /// The other.
    pub with: String,
    /// The version that would be installed of that, or is.
    pub with_version: String,
    /// What a person may do about it: remove the first, then the second.
    pub choices: [ConflictChoice; 2],
}

impl PackageConflict {
    /// The one that stays when `removes` goes.
    #[must_use]
    pub fn keeps(&self, removes: &str) -> &str {
        if removes == self.package {
            &self.with
        } else {
            &self.package
        }
    }
}

/// Removing one of two packages that conflict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConflictChoice {
    /// The package it removes.
    pub removes: String,
    /// The version installed of that.
    pub version: String,
    /// Whether it can be done.
    pub may_be_made: bool,
    /// The updates that then install, by name: the other's, if it has one,
    /// and those that needs.
    pub installs: BTreeSet<String>,
    /// The packages new to the machine that come with those: the version of
    /// each, by name.
    #[serde(default)]
    pub brings: BTreeMap<String, String>,
    /// The installed packages that need the one it removes, which are why it
    /// cannot be done.
    pub needed_by: BTreeSet<String>,
    /// Whether it cannot be done because the computer runs on the package it
    /// removes.
    #[serde(default)]
    pub computer_needs: bool,
    /// The other packages that the update of the one it keeps conflicts with,
    /// which are why it cannot be done.
    #[serde(default)]
    pub blocked_by: BTreeSet<String>,
}

impl ConflictChoice {
    /// Whether a person can be told why it cannot be done.
    pub(crate) fn says_why_not(&self) -> bool {
        self.computer_needs || !self.needed_by.is_empty() || !self.blocked_by.is_empty()
    }
}

/// An installed package the update removes because it is in its way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Removal {
    /// Its name.
    pub name: String,
    /// The version installed now.
    pub version: String,
    /// How it is in the way.
    pub because: InTheWay,
}

/// How an installed package that no other needs is in the way of an
/// upgrade.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum InTheWay {
    /// It conflicts with a package that installs.
    Conflict {
        /// The package that installs.
        with: String,
    },
    /// It has the same file as another package, and a person chose to remove
    /// it.
    Chosen {
        /// The package that stays.
        with: String,
    },
    /// Neither the repositories nor the AUR have it any more, and what it
    /// needs goes with the upgrade.
    Obsolete {
        /// The dependency that nothing satisfies any more.
        dependency: String,
    },
}

/// An installed package that an upgrade would remove.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WouldRemove {
    /// Its name.
    pub name: String,
    /// Why that is for a person to approve, unless it could go unasked.
    pub kept_for: Option<KeptFor>,
}

/// Why the machine may have a use for a package that no other needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum KeptFor {
    /// It was installed for itself, not as a dependency.
    Itself,
    /// pacman's configuration keeps it (`HoldPkg`, `IgnorePkg` or
    /// `IgnoreGroup`).
    Configured,
    /// It has a file that may be used though no package says so, as a
    /// program, a plugin or a font is.
    File {
        /// The file, relative to the root.
        path: String,
    },
    /// Another package can use it.
    Optional {
        /// That package.
        package: String,
    },
    /// A package built elsewhere links to a library of it, or has a program
    /// whose libraries cannot be told.
    Linked {
        /// That package.
        package: String,
    },
}

impl fmt::Display for InTheWay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict { with } => write!(f, "Unused and incompatible with {with}."),
            Self::Chosen { with } => write!(f, "Incompatible with {with}."),
            Self::Obsolete { dependency } => write!(
                f,
                "Unused, no longer offered anywhere, and dependent on {dependency}, which the \
                 update replaces."
            ),
        }
    }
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

/// What installing a foreign package changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum ForeignChange {
    /// Another build of an installed package: newer, or the same version
    /// built again.
    Upgrade {
        /// The version installed now.
        from: String,
    },
    /// A package new to the machine, which another update needs.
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
    /// It conflicts with another package, which stays.
    Conflict {
        /// The package that conflicts: this one, or one it brings in.
        package: String,
        /// The package it conflicts with.
        with: String,
    },
    /// It conflicts with an installed package that the computer runs on, which
    /// stays.
    ComputerNeeds {
        /// The package that conflicts: this one, or one it brings in.
        package: String,
        /// The package the computer runs on.
        with: String,
    },
    /// It would remove installed packages in its way that no other package
    /// needs, but that the machine may still have a use for. A person has to
    /// approve that.
    InTheWay {
        /// Every package it would remove, by name.
        removes: Vec<WouldRemove>,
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
    /// A serious problem is reported with it, or with an earlier version that
    /// may not be fixed yet.
    ReportedProblem {
        /// The reports.
        problems: Vec<Problem>,
        /// When it may install, in seconds since the Unix epoch, if they are
        /// all about earlier versions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        qualifies: Option<i64>,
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
    /// It is a kernel, and an installed package that no repository has gives
    /// it a module, of which there is no build for the new kernel yet.
    NeedsModule {
        /// The package with the module.
        waits_for: String,
    },
    /// It could not be built for the kernel it has a module for, or for the
    /// new build of a library or a language.
    BuildFailed {
        /// When it is tried again, in seconds since the Unix epoch.
        again: i64,
        /// The library's or language's package, the library's file without
        /// its version when its package is not known, or none for a kernel.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        built_for: Option<String>,
    },
    /// Its new version could not be built.
    UpdateBuildFailed {
        /// When it is tried again, in seconds since the Unix epoch.
        again: i64,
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
    /// A news item asks for manual steps with this update, and has not been
    /// acknowledged.
    UnreadNews {
        /// The item's title.
        title: String,
        /// Where it is read.
        link: String,
    },
    /// This driver series no longer supports a graphics card in the
    /// machine.
    UnsupportedGpu {
        /// The series, such as `590`.
        series: String,
        /// The card, as `vendor:device` in hexadecimal.
        device: String,
        /// chwd's profile for the last driver that supports it, to install
        /// in its place.
        instead: String,
    },
    /// Its maintainer in the AUR is not the one seen when the version
    /// installed was: the new one's build waits, as AUR malware has come
    /// by adoption.
    MaintainerChanged {
        /// The one seen before, or none when it was orphaned.
        from: Option<String>,
        /// The one now.
        to: String,
        /// Since when the one now has made changes to it, in seconds since the
        /// Unix epoch, when that is known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_since: Option<i64>,
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// It has co-maintainers in the AUR not seen when the version installed
    /// was, who can change its build as much as its maintainer can.
    CoMaintainersAdded {
        /// Those not seen before.
        names: Vec<String>,
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// No one maintains it in the AUR, so anyone may adopt it and change its
    /// build.
    Orphaned {
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// It is new to the machine, from the AUR, for an update that needs
    /// it.
    NewFromAur {
        /// The dependency it meets, and the update that needs it first.
        #[serde(flatten)]
        need: Need,
        /// The other packages the AUR has that provide the dependency, when
        /// it was chosen among several.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        alternatives: Vec<String>,
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// SaferUpdate's record of who maintained it was lost, so it waits as
    /// after a change of hands.
    RecordLost {
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// Those who maintain it in the AUR took it over, it was first needed, or
    /// SaferUpdate first saw it, not long ago, so each new build of it waits
    /// as the first did.
    OnProbation {
        /// Since when, in seconds since the Unix epoch.
        since: i64,
        /// Whether that is since it changed hands, and not since it was first
        /// seen, if known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changed_hands: Option<bool>,
        /// When it may install, in seconds since the Unix epoch.
        qualifies: i64,
    },
    /// It waited for one of the reasons above, and is flagged in the AUR,
    /// as someone who found it harmful may flag it: it waits until the flag
    /// is cleared.
    Flagged {
        /// Since when, in seconds since the Unix epoch.
        since: i64,
    },
    /// What an update from the AUR needs that no repository has could not
    /// be looked for in the AUR, which could not be read.
    AurUnread {
        /// The dependency, as it is stated.
        dependency: String,
    },
    /// Its build in the AUR is not the one planned, as the run found just
    /// before building it: it waits until the next plan.
    ChangedInAur {
        /// What changed.
        now: String,
    },
    /// Its .SRCINFO, which says what it builds and with which keys, does
    /// not agree with its PKGBUILD.
    SrcinfoDiffers,
    /// It is built with something this machine lacks.
    NoBuilder {
        /// What is missing.
        missing: Missing,
    },
    /// Its release is not signed with GateIron's key. Temporary, with
    /// [`Origin::GateIron`].
    UnsignedRelease {
        /// What is wrong.
        problem: Unsigned,
    },
    /// A person picked what installs, and not this, which waits for nothing
    /// else.
    NotPicked,
}

/// A problem someone reported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Problem {
    /// The report's title.
    pub title: String,
    /// Where it is read.
    pub link: String,
}

impl HoldReason {
    /// When a wait for time alone ends, in seconds since the Unix epoch.
    #[must_use]
    pub fn waited_out(&self) -> Option<i64> {
        match self {
            Self::NewBootBuild { qualifies }
            | Self::NewSeries { qualifies, .. }
            | Self::NewBuild { qualifies } => Some(*qualifies),
            _ => None,
        }
    }

    /// Whether it waits only because another package does.
    #[must_use]
    pub fn follows(&self) -> bool {
        self.waits_for().is_some() || matches!(self, Self::HeldDependency { .. })
    }

    /// The package it waits for, when it waits only because that one does.
    #[must_use]
    pub fn waits_for(&self) -> Option<&str> {
        match self {
            Self::SameSource { waits_for }
            | Self::SameGroup { waits_for, .. }
            | Self::DependsOnHeld { waits_for, .. }
            | Self::NeededByHeld { waits_for, .. }
            | Self::NeedsModule { waits_for }
            | Self::EverythingWaits { waits_for }
            | Self::BuildNeedsHeld { waits_for, .. } => Some(waits_for),
            _ => None,
        }
    }

    /// Whether the package manager cannot install it, or not without what a
    /// person has to approve.
    fn is_refusal(&self) -> bool {
        matches!(
            self,
            Self::MissingDependency(_)
                | Self::AmbiguousDependency { .. }
                | Self::HeldDependency { .. }
                | Self::Conflict { .. }
                | Self::ComputerNeeds { .. }
                | Self::InTheWay { .. }
        )
    }

    /// Whether `package` waits because the package manager cannot install it,
    /// or one that it waits for in turn. `reason` gives why each waits.
    pub(crate) fn comes_of_refusal<'r>(
        package: &str,
        reason: impl Fn(&str) -> Option<&'r Self>,
    ) -> bool {
        let mut seen = BTreeSet::new();
        let mut next = reason(package);
        while let Some(why) = next {
            let Some(other) = why.waits_for() else {
                return why.is_refusal();
            };
            next = seen.insert(other).then(|| reason(other)).flatten();
        }
        false
    }

    /// Whether a person may install it though it waits: what the AUR has
    /// that waits until it can be trusted, and what would remove a package
    /// the machine may have a use for.
    #[must_use]
    pub fn may_be_approved(&self) -> bool {
        matches!(
            self,
            Self::InTheWay { .. }
                | Self::MaintainerChanged { .. }
                | Self::CoMaintainersAdded { .. }
                | Self::Orphaned { .. }
                | Self::NewFromAur { .. }
                | Self::RecordLost { .. }
                | Self::OnProbation { .. }
                | Self::Flagged { .. }
        )
    }

    /// Whether only a person may install it, with a warning of its own: a build
    /// reported not to boot, and what pacman's configuration ignores.
    #[must_use]
    pub fn is_lock(&self) -> bool {
        matches!(self, Self::Ignored | Self::ReportedBootBuild { .. })
    }

    /// Whether it waits because its build failed, which a person may have
    /// tried again at once by picking it.
    pub(crate) fn is_failed_build(&self) -> bool {
        matches!(
            self,
            Self::BuildFailed { .. } | Self::UpdateBuildFailed { .. }
        )
    }
}

/// Why a release of one of GateIron's packages counts as unsigned.
/// Temporary, with [`Origin::GateIron`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Unsigned {
    /// The rules give no key to check it with.
    NoKey,
    /// The release has no signature beside the package.
    NoSignature,
    /// The signature is not a good one by one of the keys.
    BadSignature,
    /// pacman's `LocalFileSigLevel` accepts a package file only signed by
    /// a key in pacman's keyring, which GateIron's key is not.
    KeyringRequired,
}

impl fmt::Display for Unsigned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoKey => "the rules give no key to check GateIron's releases with",
            Self::NoSignature => "its release is not signed",
            Self::BadSignature => "its release is not signed with GateIron's key",
            Self::KeyringRequired => {
                "pacman's LocalFileSigLevel accepts only a package signed by a key in \
                 pacman's keyring, which GateIron's is not"
            }
        })
    }
}

/// What building the updates from the AUR needs that a machine can lack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    /// The system account builds run as, which the package's sysusers file
    /// makes.
    Account,
    /// git, which fetches the build from the AUR.
    Git,
    /// base-devel, which makepkg builds with.
    BaseDevel,
}

/// Says it as the window does, in tray/holds.cpp.
impl fmt::Display for HoldReason {
    #[expect(clippy::too_many_lines, reason = "one arm per reason")]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ignored => write!(
                f,
                "Blocked from install by your custom pacman 'IgnorePkg' or 'IgnoreGroup' config \
                 settings."
            ),
            Self::MissingDependency(need) => write!(
                f,
                "Held as dependent on {}, which is not available yet. This usually resolves \
                 itself within days.",
                need.dependency
            ),
            Self::AmbiguousDependency { providers, .. } => write!(
                f,
                "Held as dependent on one of: {}. Install any one of them and this can proceed.",
                listed(providers)
            ),
            Self::HeldDependency { held, .. } => {
                write!(f, "Held as dependent on {}.", listed(held))
            }
            Self::Conflict { package, with } => write!(
                f,
                "Blocked as incompatible with '{with}'. If {package} is needed, you must remove \
                 '{with}' to install it."
            ),
            Self::ComputerNeeds { package, with } => write!(
                f,
                "Blocked because {package} is incompatible with '{with}', which the computer \
                 needs."
            ),
            Self::InTheWay { removes } => would_remove(f, removes),
            Self::NewBootBuild { qualifies } | Self::NewBuild { qualifies } => {
                write!(f, "{}", Validation(*qualifies))
            }
            Self::NewSeries { series, qualifies } => {
                write!(f, "{series} is a new series. {}", Validation(*qualifies))
            }
            Self::ReportedBootBuild { reports } => {
                let links: Vec<String> = reports
                    .iter()
                    .map(|number| {
                        format!(
                            "#{number} (https://github.com/CachyOS/linux-cachyos/issues/{number})"
                        )
                    })
                    .collect();
                let (reports, issues) = match reports.len() {
                    1 => ("report", "issue"),
                    _ => ("reports", "issues"),
                };
                write!(
                    f,
                    "Skipped due to {reports} of system-breaking failure, {issues} {}.",
                    listed(&links)
                )
            }
            Self::UncheckedBootBuild { readable_from } => {
                write!(
                    f,
                    "Held because we could not check it for problem reports. Trying again "
                )?;
                match readable_from {
                    Some(moment) if *moment > Timestamp::now().as_second() => {
                        write!(f, "{}.", Moment(*moment))
                    }
                    _ => write!(f, "at the next check."),
                }
            }
            Self::ReportedProblem {
                problems,
                qualifies,
            } => {
                let links: Vec<String> = problems
                    .iter()
                    .map(|problem| format!("{} ({})", problem.title, problem.link))
                    .collect();
                let links = listed(&links);
                let until = qualifies.filter(|&qualifies| !is_over(qualifies));
                match (until.map(Moment), problems.len()) {
                    (Some(end), 1) => write!(
                        f,
                        "Held until {end} due to a problem reported in the version before it: \
                         {links}."
                    ),
                    (Some(end), _) => write!(
                        f,
                        "Held until {end} due to problems reported in the version before it: \
                         {links}."
                    ),
                    (None, 1) => write!(f, "Held due to a reported problem: {links}."),
                    (None, _) => write!(f, "Held due to reported problems: {links}."),
                }
            }
            Self::SameSource { waits_for }
            | Self::SameGroup { waits_for, .. }
            | Self::DependsOnHeld { waits_for, .. }
            | Self::EverythingWaits { waits_for }
            | Self::BuildNeedsHeld { waits_for, .. } => {
                write!(f, "Held as dependent on {waits_for}.")
            }
            Self::NeededByHeld { waits_for, .. } => {
                write!(f, "Held as a dependency of {waits_for}.")
            }
            Self::NeedsModule { waits_for } => {
                write!(f, "Held until {waits_for} can be built for this kernel.")
            }
            Self::BuildFailed { again, built_for } => {
                let built_for = built_for.as_deref().unwrap_or("kernel");
                write!(
                    f,
                    "Held because it could not be built for the new {built_for}. {}",
                    TryingAgain(*again)
                )
            }
            Self::UpdateBuildFailed { again } => write!(
                f,
                "Held because it could not be built. {}",
                TryingAgain(*again)
            ),
            Self::UnreadNews { title, link } => write!(
                f,
                "Held pending handling of manual steps from {title} ({link})."
            ),
            Self::UnsupportedGpu { instead, .. } => write!(
                f,
                "Blocked because this driver no longer supports your graphics card, which needs \
                 the {instead} driver instead."
            ),
            Self::MaintainerChanged {
                from,
                to,
                active_since,
                qualifies,
            } => {
                write!(f, "Its maintainer has changed ")?;
                if let Some(from) = from {
                    write!(f, "from {from} ")?;
                }
                write!(f, "to {to}, which is a recurring malware risk factor. ")?;
                if let Some(since) = active_since {
                    write!(f, "{to} has made changes to it since {}. ", Day(*since))?;
                }
                write!(f, "{}", Validating(*qualifies))
            }
            Self::CoMaintainersAdded { names, qualifies } => write!(
                f,
                "It has new co-maintainers ({}), which is a recurring malware risk factor. {}",
                listed(names),
                Validating(*qualifies)
            ),
            Self::Orphaned { qualifies } => write!(
                f,
                "It has no maintainer, which is a recurring malware risk factor. {}",
                Validating(*qualifies)
            ),
            Self::NewFromAur {
                need,
                alternatives,
                qualifies,
            } => {
                write!(f, "A dependency of {}", need.needed_by)?;
                if !alternatives.is_empty() {
                    write!(f, " ({} would also work)", listed(alternatives))?;
                }
                if is_over(*qualifies) {
                    write!(f, ". To be installed automatically with the next update.")
                } else {
                    write!(
                        f,
                        ". Holding it until {} to validate it.",
                        Moment(*qualifies)
                    )
                }
            }
            Self::RecordLost { qualifies } => write!(
                f,
                "Its maintainer history could not be read, so we cannot rule out a recurring \
                 malware risk factor. {}",
                Validating(*qualifies)
            ),
            Self::OnProbation {
                changed_hands: None,
                qualifies,
                ..
            } => write!(
                f,
                "It is new here or its maintainer changed recently, which are recurring malware \
                 risk factors. {}",
                Validating(*qualifies)
            ),
            Self::OnProbation {
                changed_hands: Some(true),
                qualifies,
                ..
            } => write!(
                f,
                "Its maintainers changed recently, which is a recurring malware risk factor. {}",
                Validating(*qualifies)
            ),
            Self::OnProbation {
                since, qualifies, ..
            } => write!(
                f,
                "SaferUpdate first saw it on {}. {}",
                Day(*since),
                Validating(*qualifies)
            ),
            Self::Flagged { .. } => write!(
                f,
                "It is new here or its maintainer changed recently, and users have flagged it. \
                 Both are recurring malware risk factors. Held until the flag is cleared."
            ),
            Self::AurUnread { .. } => write!(
                f,
                "Not installed because the source became unreachable. We will try again next time."
            ),
            Self::ChangedInAur { .. } => write!(
                f,
                "Changed while we were preparing it. Held until the next check."
            ),
            Self::SrcinfoDiffers => write!(
                f,
                "Held due to potential signs of tampering. SaferUpdate will not install this \
                 until it is fixed."
            ),
            Self::NoBuilder {
                missing: Missing::Account,
            } => write!(
                f,
                "SaferUpdate cannot proceed due to one or more missing components. Reinstall \
                 SaferUpdate to resume."
            ),
            Self::NoBuilder {
                missing: Missing::Git,
            } => write!(f, "Held due to a missing build dependency: git."),
            Self::NoBuilder {
                missing: Missing::BaseDevel,
            } => write!(f, "Held due to a missing build dependency: base-devel."),
            Self::UnsignedRelease {
                problem: Unsigned::KeyringRequired,
            } => write!(
                f,
                "Blocked from install by your custom pacman 'LocalFileSigLevel' config setting."
            ),
            Self::UnsignedRelease { .. } => write!(
                f,
                "Blocked because we could not verify the publisher. This may resolve itself if \
                 it is due to an expired certificate."
            ),
            Self::NotPicked => write!(f, "It was not selected."),
        }
    }
}

fn would_remove(f: &mut fmt::Formatter<'_>, removes: &[WouldRemove]) -> fmt::Result {
    let names: Vec<&str> = removes.iter().map(|package| &*package.name).collect();
    let users: BTreeSet<&str> = removes
        .iter()
        .filter_map(|package| match &package.kept_for {
            Some(KeptFor::Optional { package } | KeptFor::Linked { package }) => Some(&**package),
            _ => None,
        })
        .collect();
    let names_listed = listed(&names);
    let (are, they_look, they) = match names.as_slice() {
        [name] => ("is", format!("{name} looks"), "It"),
        _ => ("are", "They look".to_owned(), "They"),
    };
    write!(
        f,
        "Held until {names_listed} {are} removed. {they_look} unused, but that can't be \
         confirmed, and something you use could stop working."
    )?;
    if users.is_empty() {
        return Ok(());
    }
    let users: Vec<&str> = users.into_iter().collect();
    write!(f, " {they} may be used by {}.", listed(&users))
}

/// `items` as a sentence lists them.
#[must_use]
pub fn listed(items: &[impl AsRef<str>]) -> String {
    let items: Vec<&str> = items.iter().map(AsRef::as_ref).collect();
    match items.as_slice() {
        [first, last] => format!("{first} and {last}"),
        [rest @ .., last] if !rest.is_empty() => format!("{}, and {last}", rest.join(", ")),
        _ => items.concat(),
    }
}

/// What is done about a package from the AUR that is yet to be trusted, until
/// that moment.
struct Validating(i64);

impl fmt::Display for Validating {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if is_over(self.0) {
            write!(f, "{VALIDATED}")
        } else {
            write!(f, "Holding update until {} to validate it.", Moment(self.0))
        }
    }
}

/// What is done about a build that is new, until that moment.
struct Validation(i64);

impl fmt::Display for Validation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if is_over(self.0) {
            write!(f, "{VALIDATED}")
        } else {
            write!(f, "Held for safety validation until {}.", Moment(self.0))
        }
    }
}

/// Of a plan made before the wait was over.
const VALIDATED: &str = "It has been validated, and installs automatically with the next update.";

/// Whether a wait until `qualifies` is over by now.
fn is_over(qualifies: i64) -> bool {
    qualifies <= Timestamp::now().as_second()
}

/// When a build is tried again, in seconds since the Unix epoch.
struct TryingAgain(i64);

impl fmt::Display for TryingAgain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if is_over(self.0) {
            f.write_str("Trying again at the next check.")
        } else {
            write!(f, "Trying again {}.", Moment(self.0))
        }
    }
}

/// A moment in seconds since the Unix epoch, shown in local time as the
/// minute by which it has come.
struct Moment(i64);

impl fmt::Display for Moment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        local(f, self.0.saturating_add(59), "%Y-%m-%d %H:%M")
    }
}

/// The day of a moment in seconds since the Unix epoch, in local time.
struct Day(i64);

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        local(f, self.0, "%Y-%m-%d")
    }
}

fn local(f: &mut fmt::Formatter<'_>, seconds: i64, format: &str) -> fmt::Result {
    match Timestamp::from_second(seconds) {
        Ok(moment) => write!(
            f,
            "{}",
            moment
                .to_zoned_datetime(TimeZone::system())
                .strftime(format)
        ),
        Err(_) => write!(f, "{seconds} seconds since the Unix epoch"),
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
    /// Bytes its file has, as closely as the archive's listing says.
    #[serde(default)]
    pub size: Option<u64>,
}

/// An update to a package that no repository in pacman's configuration
/// offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ForeignUpdate {
    /// The package's name.
    pub name: String,
    /// The source package it is built from, which names its repository in
    /// the AUR.
    #[serde(default)]
    pub base: String,
    /// The version that would be installed.
    pub version: String,
    /// What installing it changes.
    #[serde(flatten)]
    pub change: ForeignChange,
    /// Where the update comes from.
    pub origin: Origin,
    /// Whether it is built from source here, or packages a build made
    /// elsewhere.
    pub built: Built,
    /// What it depends on.
    #[serde(skip)]
    pub depends: Vec<String>,
    /// What building it needs besides: its build and check dependencies.
    #[serde(skip)]
    pub make_depends: Vec<String>,
    /// What else it provides, besides its own name.
    #[serde(skip)]
    pub provides: Vec<String>,
    /// Why it is built again, when it is.
    #[serde(default)]
    pub rebuild: Option<Rebuild>,
    /// Why else it is: one build is for everything that installs.
    #[serde(skip)]
    pub also_for: Vec<Rebuild>,
    /// The packages it is built against, which may cure a build of it that
    /// failed, each with what would change when they do: those it names, as
    /// they are before the update, and those it is built again for, as the
    /// update brings them.
    #[serde(skip)]
    pub against: BTreeMap<String, String>,
    /// Its maintainer in the AUR, or none when it is orphaned.
    #[serde(default)]
    pub maintainer: Option<String>,
    /// Its co-maintainers in the AUR.
    #[serde(default)]
    pub comaintainers: BTreeSet<String>,
    /// When it last changed in the AUR, in seconds since the Unix epoch.
    #[serde(default)]
    pub last_modified: i64,
    /// Since when it is flagged out of date in the AUR, if it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_date: Option<i64>,
    /// Bytes it downloads, where that is known: its sources, for one built
    /// here.
    #[serde(default)]
    pub size: Option<u64>,
    /// Whether that is downloaded already.
    #[serde(default)]
    pub downloaded: bool,
    /// What it changes in how it is built, besides its version, when it waits
    /// and that is known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub build_changes: Vec<BuildChange>,
    /// Its package, downloaded and its signature checked, for one from
    /// GateIron's releases. Temporary, with [`Origin::GateIron`].
    #[serde(skip)]
    pub file: Option<PathBuf>,
}

/// What an update from the AUR changes in how it is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BuildChange {
    /// Where it downloads from, beyond the version in the address.
    DownloadAddress,
    /// Its build script, or a file that comes with it, beyond the version and
    /// the checksums.
    Script,
}

impl fmt::Display for BuildChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DownloadAddress => "This update changes where it downloads from.",
            Self::Script => "This update changes its build script.",
        })
    }
}

/// Where a foreign update comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Origin {
    /// The AUR.
    Aur,
    /// GateIron's newest release on GitHub, until its packages are on the
    /// AUR. Temporary: it goes with the rules' `[gateiron]`.
    #[serde(rename = "gateiron")]
    GateIron,
}

impl ForeignUpdate {
    /// What building it needs: its dependencies and build dependencies.
    pub fn needs(&self) -> impl Iterator<Item = &String> {
        self.depends.iter().chain(&self.make_depends)
    }

    /// The first thing it needs that `other` goes by.
    pub(crate) fn need_of(&self, other: &Self) -> Option<&String> {
        self.needs()
            .find(|need| other.goes_by(Depend::new(need.as_str()).name()))
    }

    /// Everything it is built again for.
    pub fn rebuilds(&self) -> impl Iterator<Item = &Rebuild> {
        self.rebuild.iter().chain(&self.also_for)
    }

    /// The version installed now, unless it is new to the machine.
    #[must_use]
    pub fn installed(&self) -> Option<&str> {
        match &self.change {
            ForeignChange::Upgrade { from } => Some(from),
            ForeignChange::Dependency(_) => None,
        }
    }

    /// Whether it goes by `name`, as its own or as what else it provides,
    /// whatever the version.
    #[must_use]
    pub fn goes_by(&self, name: &str) -> bool {
        self.name == name
            || self
                .provides
                .iter()
                .any(|provide| Depend::new(provide.as_str()).name() == name)
    }

    /// Whether installing it meets `dependency`, by its own name and
    /// version or by what else it provides.
    #[must_use]
    pub fn answers(&self, dependency: &Dep) -> bool {
        satisfies_dep(dependency, &self.name, alpm::Version::new(&*self.version))
            || self
                .provides
                .iter()
                .any(|provide| satisfies_provide(dependency, Depend::new(provide.as_str())))
    }
}

/// Why a foreign package is built again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Rebuild {
    /// A library that installs drops a soname it links.
    Dropped {
        /// The library's package.
        library: String,
        /// The soname, as the library's installed build provides it, such
        /// as `libicuuc.so=76-64`.
        soname: String,
        /// Whether the package declares it as a dependency, which libalpm
        /// then takes as installed while the library installs.
        declared: bool,
    },
    /// It links a library that nothing installed provides, as when that
    /// library was replaced before, or a rebuild failed.
    Unresolved {
        /// The library's file name, such as `libicuuc.so.76`.
        soname: String,
    },
    /// Its files are in the directory of a version of a language other than
    /// the one installed, or installing.
    Language {
        /// The language's package, such as `python`.
        package: String,
        /// The version its files are for, such as `3.13`.
        from: String,
        /// The version installed, or installing.
        to: String,
        /// Whether they are not for the version installed either, so that
        /// nothing waits for this.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        left: bool,
    },
    /// It has modules built for the installed build of a kernel that is
    /// replaced.
    Kernel {
        /// The kernel's package, such as `linux`.
        package: String,
        /// The version that installs.
        version: String,
    },
    /// It has no modules for the installed build of a kernel, only for one
    /// replaced before, as when the kernel was updated by hand.
    MissingModule {
        /// The kernel's package, such as `linux`.
        package: String,
        /// The version installed, or installing.
        version: String,
    },
}

impl Rebuild {
    /// The package whose new build it is built again for, when one is: the
    /// library that drops what it links, the language's new version, or the
    /// kernel.
    #[must_use]
    pub fn built_for(&self) -> Option<&str> {
        match self {
            Self::Dropped { library, .. } => Some(library),
            Self::Language {
                package,
                left: false,
                ..
            }
            | Self::Kernel { package, .. } => Some(package),
            Self::Language { .. } | Self::Unresolved { .. } | Self::MissingModule { .. } => None,
        }
    }

    /// The package whose new build leaves `program` broken unless it is
    /// built again, and why that waits while it cannot be.
    pub(crate) fn held_for(&self, program: &str) -> Option<(&str, HoldReason)> {
        let waits_for = program.to_owned();
        let dependency = match self {
            Self::Dropped { soname, .. } => soname.clone(),
            Self::Language { package, from, .. } => format!("{package}={from}"),
            Self::Kernel { package, .. } => {
                return Some((package, HoldReason::NeedsModule { waits_for }));
            }
            Self::Unresolved { .. } | Self::MissingModule { .. } => return None,
        };
        let reason = HoldReason::NeededByHeld {
            waits_for,
            dependency,
        };
        Some((self.built_for()?, reason))
    }

    /// What it is built again to cure, as a key: the soname, the language's
    /// directory, or the kernel.
    #[must_use]
    pub fn cause(&self) -> String {
        match self {
            Self::Dropped { soname, .. } | Self::Unresolved { soname } => soname.clone(),
            Self::Language { package, from, .. } => format!("{package} {from}"),
            Self::Kernel { package, version } | Self::MissingModule { package, version } => {
                format!("{package} {version}")
            }
        }
    }

    /// The kernel it has modules for, when it is built again for that.
    #[must_use]
    pub fn kernel(&self) -> Option<&str> {
        match self {
            Self::Kernel { package, .. } => Some(package),
            _ => None,
        }
    }

    /// The kernel installed that it has no modules for, when it is built
    /// again for that.
    #[must_use]
    pub fn missing_for(&self) -> Option<&str> {
        match self {
            Self::MissingModule { package, .. } => Some(package),
            _ => None,
        }
    }

    /// The soname that `program`, built again for this, declares and the
    /// library drops.
    pub(crate) fn declared_by(&self, program: &str) -> Option<DroppedSoname> {
        match self {
            Self::Dropped {
                library,
                soname,
                declared: true,
            } => Some(DroppedSoname {
                library: library.clone(),
                soname: soname.clone(),
                program: program.to_owned(),
            }),
            _ => None,
        }
    }

    /// Why a program waits whose build for this failed, until it is built
    /// `again`.
    pub(crate) fn failed(&self, again: i64) -> HoldReason {
        let built_for = match self {
            Self::Dropped { library, .. } => Some(library.as_str()),
            Self::Language { package, .. } => Some(package.as_str()),
            // Its package is not known, as that no longer has it.
            Self::Unresolved { soname } => Some(match soname.find(".so.") {
                Some(at) => &soname[..at + 3],
                None => soname,
            }),
            Self::Kernel { .. } | Self::MissingModule { .. } => None,
        };
        HoldReason::BuildFailed {
            again,
            built_for: built_for.map(str::to_owned),
        }
    }
}

impl fmt::Display for Rebuild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dropped {
                library, soname, ..
            } => write!(f, "the new {library} drops {soname}"),
            Self::Unresolved { soname } => write!(f, "nothing installed provides {soname}"),
            Self::Language {
                package, from, to, ..
            } => write!(f, "{package} {to} replaces {from}"),
            Self::Kernel { package, version } => {
                write!(f, "it has a module for {package}, and {version} installs")
            }
            Self::MissingModule { package, .. } => {
                write!(f, "it has no module for the {package} installed")
            }
        }
    }
}

/// How a foreign package is built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Built {
    /// Built here from source.
    Here,
    /// Built elsewhere, such as a `-bin` package or a release download, and
    /// only packaged here.
    Prebuilt,
}

/// An older build from CachyOS's archive that installs in place of the build
/// offered, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArchivedEntry {
    /// The build.
    #[serde(flatten)]
    pub build: ArchivedBuild,
    /// Why the build offered waits. None in a plan from before this was
    /// listed.
    #[serde(default)]
    pub offered_waits: Option<HoldReason>,
    /// What it and the builds from the same source need of the packages the
    /// rules name as starting the machine, as they state it, such as
    /// `nvidia-utils=625.10.02`: the driver a kernel's module fits.
    #[serde(default)]
    pub fits: Vec<String>,
    /// The other packages it installs only with, by name: older builds, or
    /// updates in the build offered.
    #[serde(default)]
    pub with: Vec<String>,
    /// Whether it is in the package cache.
    #[serde(default)]
    pub downloaded: bool,
}

/// Older builds, kept here or in CachyOS's archive, that install together as
/// their waits end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Upcoming {
    /// When they may install, in seconds since the Unix epoch.
    pub qualifies: i64,
    /// The builds.
    pub builds: Vec<UpcomingBuild>,
    /// The updates in the build offered that they install only with, by name.
    pub with: Vec<String>,
}

/// An older build that waits, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UpcomingBuild {
    /// The build.
    #[serde(flatten)]
    pub build: ArchivedBuild,
    /// Why it waits.
    pub reason: HoldReason,
    /// What it and the builds from the same source need of the packages the
    /// rules name as starting the machine, as for [`ArchivedEntry::fits`].
    pub fits: Vec<String>,
    /// Whether it is downloaded.
    #[serde(default)]
    pub downloaded: bool,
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
    /// What picking it by hand comes with.
    #[serde(flatten)]
    pub picking: Picking,
}
