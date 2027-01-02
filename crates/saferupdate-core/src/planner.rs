// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Working out the plan. The rules decide first what waits. The package
//! manager then tries the full upgrade without it, and says why when it
//! refuses. A dependency left unmet is met by adding the package of that name,
//! or the only one that provides it; when there is neither, the upgrade that
//! brought the problem in waits. That repeats until the package manager
//! accepts what is left.
//!
//! An installed package in the way of an upgrade is removed when no package
//! needs it. When the machine may still have a use for it, the upgrade waits
//! for a person to approve that.
//!
//! What foreign updates need from the repositories is added the same way. A
//! library that drops a soname a foreign package needs installs only with that
//! package built again; while the build waits, so does the library.

mod locks;

use crate::Error;
use crate::conflicts::{FileConflict, FileConflicts};
use crate::foreign;
use crate::gateiron;
use crate::kept::{Kept as KeptBuilds, KeptBuild};
use crate::learned::{Learned, LearnedNeed};
use crate::offered::FirstOffered;
use crate::plan::{
    ArchivedBuild, ArchivedEntry, Change, ConflictChoice, Dependents, DroppedSoname, ForeignEntry,
    ForeignUpdate, HoldReason, InTheWay, KeptFor, Need, Notice, Origin, PackageConflict,
    PendingUpgrade, Picking, Plan, PlanEntry, Provider, Rebuild, Removal, Set, Status, Upcoming,
    WouldRemove,
};
use crate::record::Held;
use crate::rules::{self, Deciding, Decisions, Graph, Needs, Rules, Ties};
use crate::sources::{Acknowledged, Maintainers, Sources};
use alpm::{Dep, Depend, Version, vercmp};
use alpm_utils::depends::satisfies_dep;
use locks::Reach;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::iter;
use std::time::{SystemTime, UNIX_EPOCH};

/// What the planner asks of the package manager: the machine's databases, or
/// recorded ones.
pub trait PackageManager {
    /// Every package a full upgrade would install as its own target, with
    /// nothing held back, and every installed package it leaves as it is.
    ///
    /// # Errors
    ///
    /// When the package manager cannot start a transaction.
    fn pending(&mut self) -> Result<Pending, Error>;

    /// Whether the package manager's own configuration holds this package
    /// back.
    fn ignores(&self, package: &str) -> bool;

    /// Has the configuration hold back none of `packages`, and all others that
    /// it names, from now on.
    ///
    /// # Errors
    ///
    /// When the package manager cannot be told.
    fn unlock(&mut self, packages: &BTreeSet<String>) -> Result<(), Error>;

    /// Tries a full upgrade that holds back `held`, removes `removed`, and
    /// installs `added`, each for the dependency it satisfies, and `archived`
    /// in place of the builds installed, taking `assumed` as installed.
    ///
    /// # Errors
    ///
    /// When the package manager fails for any reason other than refusing
    /// the upgrade.
    fn attempt(
        &mut self,
        held: &BTreeSet<String>,
        added: &BTreeMap<String, Need>,
        archived: &[Replacement],
        assumed: &BTreeSet<String>,
        removed: &BTreeSet<String>,
    ) -> Result<Attempt, Error>;

    /// What says whether an installed package may be removed, or none when
    /// it is not installed.
    fn standing(&self, package: &str) -> Option<Standing>;

    /// Whether the package manager itself needs this package: its
    /// configuration includes a file of it.
    fn relies_on(&self, package: &str) -> bool;

    /// Whether the package manager's configuration asks before this package is
    /// removed.
    fn asks_first(&self, package: &str) -> bool;

    /// The installed packages that may need a library of this one and do not
    /// say so.
    fn linking(&self, package: &str) -> BTreeSet<String>;

    /// The repository packages that satisfy a dependency.
    fn satisfiers(&self, dependency: &str) -> Satisfiers;

    /// What a repository package is, as its repository says.
    fn description(&self, package: &str) -> Option<String>;

    /// The version of a repository package, and how it relates to others.
    fn relations(&self, package: &str) -> Option<(String, Relations)>;

    /// The sonames the programs and libraries an installed package has
    /// need, as they name them: `libicuuc.so.76`.
    fn links(&self, package: &str) -> BTreeSet<String>;

    /// The files an installed package has, relative to the root.
    fn files(&self, package: &str) -> Vec<String>;

    /// The kernels installed: each one's package, by its release.
    fn kernels(&self) -> BTreeMap<String, String>;

    /// The file names of the libraries installed packages have.
    fn libraries(&self) -> BTreeSet<String>;

    /// Whether the package manager refuses a package file it is handed
    /// unless signed by a key it trusts itself: pacman's
    /// `LocalFileSigLevel`.
    fn requires_signed_files(&self) -> bool;
}

/// What a full upgrade would change, and what it would leave as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pending {
    /// The packages it would install as its own targets.
    pub offers: Vec<Offer>,
    /// The installed packages the upgrade does not offer.
    pub kept: Vec<Kept>,
}

/// A package a full upgrade would install as its own target, with what the
/// rules need to know of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// What the plan shows of it.
    pub package: PendingUpgrade,
    /// When its repository got this build, in seconds since the Unix epoch,
    /// if the repository says.
    pub published: Option<i64>,
    /// How its new build relates to other packages.
    pub relations: Relations,
    /// The build installed now, unless it is new to the machine.
    pub installed: Option<InstalledBuild>,
    /// Whether the build installed now installs a kernel, or that of a package
    /// it replaces does.
    pub kernel: bool,
    /// Whether the build installed now installs modules of a kernel installed
    /// now.
    pub modules: bool,
    /// The files the build installed now has, as paths under
    /// `/usr/lib/firmware`, if it installs nothing but firmware.
    pub firmware: Vec<String>,
}

/// An installed package that an upgrade leaves as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    /// Its name.
    pub name: String,
    /// Its build installed now.
    pub build: InstalledBuild,
    /// Whether no repository has it.
    pub foreign: bool,
    /// The packages of the kernels installed now that it has modules for,
    /// which is itself when it is a kernel.
    pub modules: BTreeSet<String>,
}

/// How a package's new build relates to other packages, as its database
/// entry states it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Relations {
    /// The source package it is built from, which is its own name when it
    /// is the only one.
    pub base: String,
    /// The groups it is in.
    pub groups: Vec<String>,
    /// What it depends on.
    pub depends: Vec<String>,
    /// What it provides.
    pub provides: Vec<String>,
    /// What it conflicts with.
    pub conflicts: Vec<String>,
}

/// An older build from CachyOS's archive that an upgrade installs in place
/// of the build installed, which no repository offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    /// The build.
    pub build: ArchivedBuild,
    /// What it depends on.
    pub depends: Vec<String>,
    /// What it provides.
    pub provides: Vec<String>,
    /// What it and the builds from the same source need of the packages
    /// the rules name as starting the machine.
    pub fits: Vec<String>,
    /// The other packages it installs only with, by name.
    pub with: Vec<String>,
}

/// The build of a package installed now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstalledBuild {
    /// Its version.
    pub version: String,
    /// What it depends on.
    pub depends: Vec<String>,
    /// What it provides.
    pub provides: Vec<String>,
    /// What it conflicts with.
    pub conflicts: Vec<String>,
    /// What it has of kernels.
    pub kernels: KernelFiles,
}

/// What a build has of kernels, by their releases, as its files tell.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelFiles {
    /// The release of the kernel it installs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    /// The releases of the kernels it has modules for, if it installs none.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub modules: BTreeSet<String>,
}

impl KernelFiles {
    /// Whether it has modules that load with the kernel `other` installs: a
    /// module loads only with the release it was built for.
    #[must_use]
    pub fn fit(&self, other: &Self) -> bool {
        let release = other.kernel.as_ref();
        release.is_some_and(|release| self.modules.contains(release))
    }

    /// Whether nothing is known of them, or there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.kernel.is_none() && self.modules.is_empty()
    }
}

/// What says whether an installed package may be removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The version installed.
    pub version: String,
    /// Why the machine may have a use for it though no package needs it,
    /// if it may.
    pub kept_for: Option<KeptFor>,
}

/// What came of trying an upgrade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// The package manager accepted it, and this is everything it would
    /// install.
    Accepted(Vec<PendingUpgrade>),
    /// The package manager refused it, for these reasons.
    Refused(Vec<Problem>),
}

/// A reason the package manager refused an upgrade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Nothing the upgrade leaves installed satisfies a dependency, or only
    /// one of several packages that the package manager would choose from.
    Unmet {
        /// The dependency.
        need: Need,
        /// The targets of the attempt that brought the problem in.
        responsible: BTreeSet<String>,
    },
    /// Two packages conflict, and the package manager would remove neither.
    Conflict {
        /// The package being installed.
        package: String,
        /// The package it conflicts with: the one installed, if one is.
        with: String,
        /// The targets of the attempt that brought the problem in.
        responsible: BTreeSet<String>,
    },
    /// Something needs a package the attempt removes.
    Needed {
        /// The package removed.
        removed: String,
        /// What needs it.
        need: Need,
    },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unmet { need, .. } | Self::Needed { need, .. } => write!(f, "{need}"),
            Self::Conflict { package, with, .. } => write!(f, "{package} conflicts with {with}"),
        }
    }
}

/// The repository packages that satisfy a dependency, each named once, from
/// the first repository that has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Satisfiers {
    /// The package with the dependency's own name, if one satisfies it.
    pub exact: Option<String>,
    /// The other packages that satisfy it through what they provide.
    pub providers: Vec<String>,
}

/// What the machine and the person settle that the rules do not.
#[derive(Clone, Debug, Default)]
pub struct Local {
    /// The news items acknowledged, which hold nothing until they change.
    pub acknowledged: Acknowledged,
    /// The kernels this run found it cannot install, by name, and why: they
    /// wait whatever a person picked.
    pub stopped: BTreeMap<String, HoldReason>,
    /// Why foreign updates cannot be built here, when they cannot.
    pub unbuildable: Option<HoldReason>,
    /// Who maintains each foreign package, which planning brings up to date.
    pub maintainers: Maintainers,
    /// Since when each release that may have to wait has been out, which
    /// planning brings up to date.
    pub first_offered: FirstOffered,
    /// The builds kept while they wait.
    pub kept: KeptBuilds,
    /// Set by [`plan`]: the builds offered that wait and are worth keeping,
    /// with no address yet.
    pub worth_keeping: Vec<KeptBuild>,
    /// What packages need and do not say, of which planning keeps what is
    /// about the builds there are now.
    pub learned: Learned,
    /// The builds found to conflict, of which planning keeps what may still
    /// matter.
    pub conflicts: FileConflicts,
    /// What a person approved of what waited for that, as it was
    /// shown to them.
    pub approved: Vec<Held>,
    /// What a person picked to install, and nothing else, if one did.
    pub picks: Option<Vec<Pick>>,
    /// What a person chose to remove with those, if they did.
    pub remove: Option<ChosenRemoval>,
    /// Set by [`plan`]: for each of the `picks` that does not install, and
    /// for what was to be removed and is not, a sentence that says why.
    pub left_out: Vec<String>,
}

/// An update a person picked, as it was shown to them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pick {
    /// The package's name.
    pub name: String,
    /// The version that would be installed.
    pub version: String,
    /// Every reason the person was given for it to wait.
    pub reasons: Vec<HoldReason>,
    /// The package they chose, when several provide what it needs.
    pub provider: Option<String>,
}

impl Pick {
    /// Whether it has `update` built again at once though its build failed.
    /// The plan gave a person one reason it waits, which may be another.
    pub(crate) fn tries_again(&self, update: &ForeignUpdate) -> bool {
        self.name == update.name && self.version == update.version && !self.reasons.is_empty()
    }
}

/// One of two packages that conflict, which a person chose to remove.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenRemoval {
    /// The package's name.
    pub removes: String,
    /// The conflict, as it was shown to them.
    pub conflict: PackageConflict,
}

impl Local {
    /// Whether a person approved `name` at `version` while it waited for
    /// `reason`. An approval holds only for the reason shown, such as one
    /// change of hands and not the next, or for removing no more than was
    /// shown.
    #[must_use]
    pub fn approves(&self, name: &str, version: &str, reason: &HoldReason) -> bool {
        self.approved
            .iter()
            .filter(|held| held.name == name && held.version == version)
            .any(|held| match (&held.reason, reason) {
                (
                    HoldReason::InTheWay { removes: shown },
                    HoldReason::InTheWay { removes: removed },
                ) => removed.iter().all(|package| shown.contains(package)),
                // What the new one did before may be told of it only later.
                (
                    HoldReason::MaintainerChanged {
                        from: shown_from,
                        to: shown_to,
                        qualifies: shown_until,
                        ..
                    },
                    HoldReason::MaintainerChanged {
                        from,
                        to,
                        qualifies,
                        ..
                    },
                ) => (shown_from, shown_to, shown_until) == (from, to, qualifies),
                (shown, reason) => shown == reason,
            })
    }
}

/// The most attempts before planning gives up. Every refused attempt holds
/// or adds at least one package, so this is reached only if the package
/// manager contradicts itself.
const MAX_ATTEMPTS: usize = 100;

/// Works out what a full upgrade would install, and what waits, as of
/// `created`. When a person picked what installs, that installs and nothing
/// else, but for what cannot.
///
/// # Errors
///
/// When the package manager fails, or keeps refusing the upgrade for a
/// reason that nothing here can resolve.
pub fn plan(
    manager: &mut impl PackageManager,
    rules: &Rules,
    mut sources: Sources<'_>,
    local: &mut Local,
    created: SystemTime,
) -> Result<Plan, Error> {
    let mut pending = manager.pending()?;
    let now = created
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs().try_into().unwrap_or(i64::MAX));
    let mut found = foreign::updates(&pending, manager, rules, sources.aur, local, now);
    // Temporary, with the rules' [gateiron].
    let released = gateiron::updates(&pending, manager, rules, sources.releases);
    found.updates.extend(released.updates);
    found.barred.extend(released.barred);
    foreign::tie_releases(&mut found, &pending, manager, rules, &local.learned);
    let mut warnings = std::mem::take(&mut found.warnings);
    warnings.extend(released.warnings);
    let (news, unread) = unread_news(
        rules,
        &mut sources,
        now,
        &mut local.acknowledged,
        &pending,
        &found.updates,
    );
    warnings.extend(unread);
    local.learned.apply(&mut pending, &mut found.updates);
    local.conflicts.keep(|name, version| {
        let installed = manager.standing(name);
        installed.is_none_or(|now| vercmp(version, now.version.as_str()) != Ordering::Less)
    });
    let Pending { offers, kept } = pending;
    let graph = Graph::new(&offers, &kept, &local.kept);
    rules.note_offers(&graph, &mut local.first_offered, now);
    let mut planning = Planning {
        manager,
        rules,
        at_once: rules.for_a_person(),
        sources,
        local,
        offers: &offers,
        kept: &kept,
        graph: &graph,
        found: &found,
        news: &news,
        now,
        fixes: BTreeMap::new(),
        at_most: None,
        unlocked: None,
        once_unlocked: BTreeMap::new(),
    };
    planning.fixes = planning.fixes(&mut warnings);
    let mut settled = planning.settle(&Choice::Recommended)?;
    let ready = planning.ready(&settled);
    let everything = |ready, locked| Choice::Everything { ready, locked };
    planning.at_most = planning.settle(&everything(ready.clone(), false)).ok();
    if local.picks.is_none() && settled.held().values().any(HoldReason::is_lock) {
        planning.unlocked = planning.settle(&everything(ready, true)).ok();
        planning.once_unlocked = planning.once_unlocked(&settled);
    }
    let worth_keeping = rules.worth_keeping(&graph, &settled.resolution.holds);
    let mut left_out = Vec::new();
    let (picking, sets) = planning.picking(&settled);
    let picking = if let Some(picks) = &local.picks {
        (settled, left_out) = planning.as_chosen(picks, &picking, &settled)?;
        None
    } else {
        let conflicts = planning.conflicts(&picking, &settled);
        Some((picking, sets, conflicts))
    };
    let dependents = planning.dependents(&settled);
    let dropped = std::mem::take(&mut settled.dropped);
    let installs = |library: &String| settled.installs.iter().any(|i| i.name == *library);
    let left = found.left.iter().filter(|(library, _)| installs(library));
    warnings.extend(left.map(|(_, warning)| warning.clone()));
    planning.unlock(&Choice::Recommended)?;
    local.left_out = left_out;
    local.worth_keeping = worth_keeping;
    let (mut plan, more) = settled.into_plan(&offers, &news, created)?;
    plan = plan.with_dependents(dependents, dropped);
    if let Some((picking, sets, conflicts)) = picking {
        plan = plan.with_picking(picking, sets).with_conflicts(conflicts);
    }
    for warning in warnings.into_iter().chain(more) {
        plan.warn(warning);
    }
    Ok(plan)
}

enum Choice {
    /// What the rules let in.
    Recommended,
    /// What the rules let in with these packages where several provide what an
    /// update needs.
    Trying(BTreeSet<String>),
    /// What the rules let in with nothing locked.
    Unlocked,
    /// All that a person could pick, to find what no choice of theirs would
    /// install.
    Everything {
        /// What installs when nobody picks.
        ready: BTreeSet<String>,
        /// Whether with what is locked.
        locked: bool,
    },
    Picked {
        /// What they left out, by name, and why it waits.
        rest: BTreeMap<String, HoldReason>,
        /// By name and version.
        archived: BTreeSet<(String, String)>,
        /// What installs when nobody picks.
        ready: BTreeSet<String>,
        /// What they chose where several packages provide what an update
        /// needs.
        providers: BTreeSet<String>,
        /// What they chose to do without, as another conflicts with it.
        remove: Option<Removal>,
    },
}

impl Choice {
    fn deciding(&self) -> Deciding<'_> {
        static NO_BUILDS: BTreeSet<(String, String)> = BTreeSet::new();
        match self {
            Self::Recommended | Self::Trying(_) | Self::Unlocked => Deciding::Rules,
            Self::Everything { ready, .. } => Deciding::Person {
                archived: &NO_BUILDS,
                ready,
            },
            Self::Picked {
                archived, ready, ..
            } => Deciding::Person { archived, ready },
        }
    }

    fn is_a_persons(&self) -> bool {
        matches!(self, Self::Everything { .. } | Self::Picked { .. })
    }

    fn providers(&self) -> BTreeSet<String> {
        match self {
            Self::Recommended | Self::Unlocked | Self::Everything { .. } => BTreeSet::new(),
            Self::Trying(providers) | Self::Picked { providers, .. } => providers.clone(),
        }
    }

    /// Whether a library, a language or a kernel installs without the build of
    /// `package` for it. Only a person has one do so, by picking it while the
    /// package waits: nobody may ever build that again.
    fn leaves(&self, package: &str) -> bool {
        match self {
            Self::Recommended | Self::Trying(_) | Self::Unlocked => false,
            Self::Everything { .. } => true,
            Self::Picked { rest, .. } => rest
                .get(package)
                .is_some_and(|reason| *reason != HoldReason::NotPicked),
        }
    }
}

/// What every way of settling an upgrade starts from.
struct Planning<'p, 's, M> {
    manager: &'p mut M,
    rules: &'p Rules,
    /// The rules for what a person picks.
    at_once: Rules,
    sources: Sources<'s>,
    local: &'p Local,
    offers: &'p [Offer],
    kept: &'p [Kept],
    graph: &'p Graph<'p>,
    found: &'p foreign::Found,
    news: &'p [Notice],
    now: i64,
    /// The libraries and languages that foreign packages are built again for,
    /// each with the fixes for a flaw under attack that install only with it.
    fixes: BTreeMap<String, BTreeSet<String>>,
    /// What installs when a person picks all they can. Should it not settle,
    /// what waits stays as it is recommended.
    at_most: Option<Settled>,
    /// The same with what is locked, if anything is.
    unlocked: Option<Settled>,
    /// Why each locked update would still wait, by its name.
    once_unlocked: BTreeMap<String, HoldReason>,
}

/// An upgrade the package manager accepts, and what waits.
struct Settled {
    resolution: Resolution,
    installs: Vec<PendingUpgrade>,
    archived: Vec<ArchivedEntry>,
    upcoming: Vec<Upcoming>,
    foreign: Vec<ForeignEntry>,
    dropped: BTreeSet<DroppedSoname>,
    warnings: Vec<String>,
}

impl Settled {
    /// Every older build it has, installing or waiting.
    fn older(&self) -> impl Iterator<Item = &ArchivedBuild> {
        let waiting = self.upcoming.iter().flat_map(|group| &group.builds);
        self.archived
            .iter()
            .map(|entry| &entry.build)
            .chain(waiting.map(|entry| &entry.build))
    }

    /// The packages new to the machine that come with `installs`, by name and
    /// version, if all it changes is to install those and remove `removes`, in
    /// one transaction: what no repository offers installs after it.
    fn brings(
        &self,
        removes: &str,
        installs: &BTreeSet<String>,
    ) -> Option<BTreeMap<String, String>> {
        let mut brings = BTreeMap::new();
        let mut missing = installs.clone();
        for install in &self.installs {
            if matches!(install.change, Change::Dependency(_)) {
                brings.insert(install.name.clone(), install.version.clone());
            } else if !missing.remove(&install.name) {
                return None;
            }
        }
        let replaces = self.installs.iter().any(|i| !i.replaces.is_empty());
        let removes_it_alone = !replaces && self.resolution.removals.keys().eq([removes]);
        let in_one = self.archived.is_empty() && self.foreign().all(|(_, held)| held.is_some());
        (missing.is_empty() && removes_it_alone && in_one).then_some(brings)
    }

    fn into_plan(
        self,
        offers: &[Offer],
        news: &[Notice],
        created: SystemTime,
    ) -> Result<(Plan, Vec<String>), Error> {
        let removals = self.resolution.removals();
        let packages = self.resolution.into_entries(offers, self.installs)?;
        let news = news.to_vec();
        let plan = Plan::new(
            packages,
            self.archived,
            removals,
            self.foreign,
            news,
            created,
        )
        .with_upcoming(self.upcoming);
        Ok((plan, self.warnings))
    }

    /// The packages new to the machine that install, with what needs each.
    fn added(&self) -> impl Iterator<Item = (&str, &Need)> {
        self.installs
            .iter()
            .filter_map(|install| match &install.change {
                Change::Dependency(need) => Some((install.name.as_str(), need)),
                _ => None,
            })
    }

    /// Each foreign update by name, with why it waits, if it does.
    fn foreign(&self) -> impl Iterator<Item = (&str, Option<&HoldReason>)> {
        self.foreign.iter().map(|entry| {
            let reason = match &entry.status {
                Status::Hold { reason } => Some(reason),
                Status::Install => None,
            };
            (entry.update.name.as_str(), reason)
        })
    }

    /// Why each package and foreign update that waits does, by name.
    fn held(&self) -> BTreeMap<String, HoldReason> {
        let mut held = self.resolution.holds.clone();
        held.extend(
            self.foreign()
                .filter_map(|(name, reason)| Some((name.to_owned(), reason?.clone()))),
        );
        held
    }
}

impl<M: PackageManager> Planning<'_, '_, M> {
    fn settle(&mut self, choice: &Choice) -> Result<Settled, Error> {
        self.unlock(choice)?;
        let updates = &self.found.updates;
        let names = self.offers.iter().map(|offer| &offer.package.name);
        let mut held = self.local.stopped.clone();
        held.extend(ignored(names, self.manager));
        held.extend(self.held_for_programs(choice, &held));
        if let Choice::Picked { rest, .. } = choice {
            for (name, reason) in rest {
                held.entry(name.clone()).or_insert_with(|| reason.clone());
            }
        }
        // A soname a foreign package declares is taken as installed while the
        // library that drops it installs: that waits if the package cannot be
        // built again, and installs without it only when it is meant to.
        let dropped = &self.found.dropped;
        let assumed: BTreeSet<String> = dropped.iter().map(|d| d.soname.clone()).collect();
        let mut decisions = self.decide(choice, &held);
        let mut resolution = self.resolution(choice, &decisions);
        let mut refused = None;
        for _ in 0..MAX_ATTEMPTS {
            let attempt = self.manager.attempt(
                &resolution.held(),
                &resolution.added(),
                &decisions.archived,
                &assumed,
                &resolution.removed(),
            )?;
            match attempt {
                Attempt::Accepted(installs) => {
                    if resolution.hold_for_approval(choice, self.local) {
                        continue;
                    }
                    let learned = &self.local.learned;
                    let mut unmet = resolution.unmet(learned, self.offers, self.kept, &installs);
                    unmet.extend(self.conflicting(&resolution, &installs));
                    unmet.extend(self.held_for_programs(choice, &resolution.holds));
                    let foreign = rules::foreign(
                        self.graph,
                        &resolution.holds,
                        updates.clone(),
                        self.news,
                        choice.deciding().ties(),
                    );
                    let unbuilt = unbuilt(&foreign, &resolution.holds, |program, package| {
                        choice.leaves(program)
                            || !self.rules.is_gateiron(program)
                                && self.is_urgent(package, &resolution.holds)
                    });
                    let unfit = resolution.may_unfit(&decisions, self.offers)
                        || choice.is_a_persons()
                            && self
                                .graph
                                .splits_a_source(&resolution.holds, choice.deciding());
                    if unmet.is_empty() && unbuilt.is_none() && !unfit {
                        // What only a foreign update that waits, or is left
                        // out, needed is not added.
                        let foreign = without_needless_rebuilds(foreign, &resolution.holds);
                        if resolution.keep_foreign(updates, &foreign) {
                            continue;
                        }
                        return Ok(Settled {
                            foreign,
                            archived: resolution.archived(decisions.archived),
                            upcoming: decisions.upcoming,
                            resolution,
                            installs,
                            dropped: dropped.clone(),
                            warnings: decisions.warnings,
                        });
                    }
                    held.clone_from(&resolution.holds);
                    held.extend(unmet);
                    held.extend(unbuilt);
                }
                Attempt::Refused(problems) => {
                    let computer_needs = self.needed_among(&problems);
                    let delisted = &self.found.delisted;
                    let changed =
                        resolution.resolve(&problems, self.manager, delisted, &computer_needs);
                    refused = Some(problems);
                    if changed {
                        continue;
                    }
                    if !resolution.may_unfit(&decisions, self.offers) {
                        break;
                    }
                    held.clone_from(&resolution.holds);
                }
            }
            // More waits than the rules decided on.
            decisions = self.decide(choice, &held);
            resolution = self.resolution(choice, &decisions);
        }
        Err(refused.map_or(Error::Unsettled(MAX_ATTEMPTS), Error::Unresolved))
    }

    /// The libraries, languages and kernels not in `holds` that wait for a
    /// foreign package, by name, and why.
    fn held_for_programs(
        &self,
        choice: &Choice,
        holds: &BTreeMap<String, HoldReason>,
    ) -> BTreeMap<String, HoldReason> {
        if choice.is_a_persons() {
            return BTreeMap::new();
        }
        let held = self.found.held.iter();
        held.filter(|(package, _)| !holds.contains_key(*package) && !self.is_urgent(package, holds))
            .map(|(package, reason)| (package.clone(), reason.clone()))
            .collect()
    }

    /// Whether a library or a language installs whatever program cannot be built
    /// for it, as a fix for a flaw under attack installs only with it, with what
    /// waits in `holds`.
    fn is_urgent(&self, package: &str, holds: &BTreeMap<String, HoldReason>) -> bool {
        let mut fixes = self.fixes.get(package).into_iter().flatten();
        fixes.any(|fix| !holds.contains_key(fix))
    }

    /// What [`Self::fixes`] holds.
    fn fixes(&mut self, warnings: &mut Vec<String>) -> BTreeMap<String, BTreeSet<String>> {
        let rebuilds = self.found.updates.iter().flat_map(ForeignUpdate::rebuilds);
        let libraries: BTreeSet<&str> = rebuilds
            .filter(|rebuild| rebuild.kernel().is_none())
            .filter_map(Rebuild::built_for)
            .chain(self.found.held.iter().filter_map(|(package, reason)| {
                let is_kernel = matches!(reason, HoldReason::NeedsModule { .. });
                (!is_kernel).then_some(package.as_str())
            }))
            .collect();
        if libraries.is_empty() {
            return BTreeMap::new();
        }
        let mut fixing = rules::fixing_attacked(self.graph, self.sources.flaws, warnings);
        if fixing.is_empty() {
            return BTreeMap::new();
        }
        let needs = rules::together(self.graph, self.rules, &self.needs_without(&[]));
        let for_gateiron = self.found.held_for_gateiron.iter().map(String::as_str);
        let waiting = rules::needing(for_gateiron, &needs);
        fixing.retain(|fix| !waiting.contains(fix));
        libraries
            .into_iter()
            .map(|library| {
                let needing = rules::needing([library], &needs);
                let fixes = needing.intersection(&fixing).cloned().collect();
                (library.to_owned(), fixes)
            })
            .collect()
    }

    /// What installs with `settled` only together with programs built for it.
    fn dependents(&self, settled: &Settled) -> Vec<Dependents> {
        let building: Vec<ForeignUpdate> = settled
            .foreign
            .iter()
            .filter(|entry| entry.status == Status::Install)
            .map(|entry| entry.update.clone())
            .filter(|update| update.origin == Origin::Aur)
            .collect();
        let mut built_for = building.iter().flat_map(ForeignUpdate::rebuilds);
        if !built_for.any(|rebuild| rebuild.built_for().is_some()) {
            return Vec::new();
        }
        let needs = self.needs(settled);
        rules::dependents(self.graph, &building, self.rules, &needs, |package| {
            self.is_urgent(package, &settled.resolution.holds)
        })
    }

    fn decide(&mut self, choice: &Choice, held: &BTreeMap<String, HoldReason>) -> Decisions {
        let rules = match choice {
            Choice::Recommended | Choice::Trying(_) | Choice::Unlocked => self.rules,
            Choice::Everything { .. } | Choice::Picked { .. } => &self.at_once,
        };
        let locks = self.locks(choice);
        let mut lacking = BTreeSet::new();
        loop {
            let decisions = rules.decide(
                self.graph,
                &mut self.sources,
                &self.local.first_offered,
                &self.local.kept,
                &lacking,
                self.now,
                held,
                self.news,
                choice.deciding(),
                locks,
            );
            // The builds fit one another, so without one the rest are chosen
            // again.
            let found: Vec<(String, String)> = decisions
                .archived
                .iter()
                .map(|Replacement { build, .. }| (build.name.clone(), build.version.clone()))
                .filter(|(name, version)| self.lacks(name, version, &decisions.holds).is_some())
                .collect();
            if found.is_empty() {
                return decisions;
            }
            lacking.extend(found);
        }
    }

    /// What the build `version` of `package` was learned to need and will not
    /// have, once all but `holds` installs.
    fn lacks(
        &self,
        package: &str,
        version: &str,
        holds: &BTreeMap<String, HoldReason>,
    ) -> Option<&LearnedNeed> {
        let version_after = |name: &str| {
            let offer = self.offers.iter().find(|offer| offer.package.name == name);
            let Some(offer) = offer else {
                let kept = self.kept.iter().find(|kept| kept.name == name)?;
                return Some(kept.build.version.as_str());
            };
            if holds.contains_key(name) {
                return Some(offer.installed.as_ref()?.version.as_str());
            }
            Some(offer.package.version.as_str())
        };
        let has = |option: Depend| {
            version_after(option.name())
                .is_some_and(|version| satisfies_dep(&option, option.name(), Version::new(version)))
        };
        let mut needs = self.local.learned.of(package, version);
        needs.find(|need| !need.options().any(has))
    }

    fn offered(&self) -> BTreeMap<&str, &Offer> {
        let offers = self.offers.iter();
        offers
            .map(|offer| (offer.package.name.as_str(), offer))
            .collect()
    }

    /// The other updates each needs, by name, whichever install: what it or
    /// what it brings in among `installs` has a file of, as installed, too.
    fn needs_without(&self, installs: &[PendingUpgrade]) -> Needs {
        let mut needs = rules::needs(self.graph, &self.found.updates, &|dependency| {
            self.new_for(dependency)
        });
        let offers = self.offered();
        let new: BTreeMap<&str, &str> = installs
            .iter()
            .map(|install| (install.name.as_str(), install.version.as_str()))
            .chain(offers.iter().map(|(&name, o)| (name, &*o.package.version)))
            .collect();
        for FileConflict {
            package,
            version,
            with,
            with_version,
        } in self.local.conflicts.iter()
        {
            let (one, other) = ((package, version), (with, with_version));
            for ((name, version), (old, old_version)) in [(one, other), (other, one)] {
                let replaces = offers.get(old.as_str()).is_some_and(|offer| {
                    let installed = offer.installed.as_ref();
                    installed.is_some_and(|installed| installed.version == *old_version)
                });
                let update = brought_by(name, installs);
                if replaces && update != old && new.get(name.as_str()) == Some(&&**version) {
                    let needs = needs.entry(update.to_owned()).or_default();
                    needs.insert(old.clone());
                }
            }
        }
        needs
    }

    /// The other updates each needs, by name. Of several that may have what
    /// one was learned to need, those that install with `recommended`, or all
    /// of them when none does. A library or a kernel needs no program whose build
    /// for it failed.
    fn needs(&self, recommended: &Settled) -> Needs {
        let mut needs = self.needs_without(&recommended.installs);
        let offers = self.offered();
        for (&name, offer) in &offers {
            for need in self.local.learned.of(name, &offer.package.version) {
                let options: Vec<Depend> = need.options().collect();
                let is_met = !self.graph.installed_for(&options).is_empty();
                if need.any_of.is_empty() || is_met {
                    continue;
                }
                let (waiting, ready): (Vec<&str>, Vec<&str>) = options
                    .iter()
                    .map(|option| option.name())
                    .filter(|other| offers.contains_key(other))
                    .partition(|other| recommended.resolution.holds.contains_key(*other));
                let needed = if ready.is_empty() { waiting } else { ready };
                needs
                    .entry(name.to_owned())
                    .or_default()
                    .extend(needed.into_iter().map(str::to_owned));
            }
        }
        for (name, brings) in self.sharing(recommended) {
            needs.entry(name).or_default().insert(brings);
        }
        let waits = recommended.held();
        let failed = waits.iter().filter(|(_, reason)| reason.is_failed_build());
        let failed: BTreeSet<&String> = failed.map(|(name, _)| name).collect();
        for (name, needed) in &mut needs {
            if offers.contains_key(name.as_str()) {
                needed.retain(|needed| !failed.contains(needed));
            }
        }
        needs
    }

    /// Each update that installs with `recommended` only as another brings in
    /// a package new to the machine, with that other: by itself it would wait
    /// for a person to choose one of several.
    fn sharing(&self, recommended: &Settled) -> Vec<(String, String)> {
        let added: BTreeMap<&str, &Need> = recommended.added().collect();
        let new: BTreeMap<&str, Relations> = added
            .keys()
            .filter_map(|&name| Some((name, self.manager.relations(name)?.1)))
            .collect();
        if new.is_empty() {
            return Vec::new();
        }
        let parse = |depends: &[String]| -> Vec<Depend> {
            depends.iter().map(|d| Depend::new(d.as_str())).collect()
        };
        let upgrades = self
            .offers
            .iter()
            .map(|offer| (offer.package.name.as_str(), &offer.relations))
            .filter(|(name, _)| !recommended.resolution.holds.contains_key(*name));
        let users: Vec<(&str, Vec<Depend>)> = upgrades
            .chain(new.iter().map(|(name, relations)| (*name, relations)))
            .map(|(name, relations)| (name, parse(&relations.depends)))
            .collect();
        let mut sharing = Vec::new();
        for (user, depends) in &users {
            for wanted in depends {
                let provides = |relations: &Relations| {
                    let provided = parse(&relations.provides);
                    provided.iter().any(|it| it.name() == wanted.name())
                };
                let shared = new
                    .iter()
                    .find(|(name, relations)| *name != user && provides(relations));
                let Some((shared, _)) = shared else {
                    continue;
                };
                let is_met = !self
                    .graph
                    .installed_for(&[Depend::new(wanted.to_string())])
                    .is_empty();
                if is_met || self.new_for(wanted).is_some() {
                    continue;
                }
                let bringing_it = bringing(shared, &added, &users);
                for update in bringing(user, &added, &users).difference(&bringing_it) {
                    let other = bringing_it.iter().next();
                    sharing.extend(other.map(|&other| ((*update).to_owned(), other.to_owned())));
                }
            }
        }
        sharing
    }

    /// The repository package that would come in for `dependency`, its version
    /// and how it relates to others, unless several could.
    fn new_for(&self, dependency: &Dep) -> Option<(String, String, Relations)> {
        let Satisfiers { exact, providers } = self.manager.satisfiers(&dependency.to_string());
        let name = match (exact, providers.as_slice()) {
            (Some(exact), _) => exact,
            (None, [only]) => only.clone(),
            _ => return None,
        };
        let (version, relations) = self.manager.relations(&name)?;
        Some((name, version, relations))
    }

    fn resolution(&self, choice: &Choice, decisions: &Decisions) -> Resolution {
        let updates = &self.found.updates;
        let mut barred = self.found.barred.clone();
        match choice {
            Choice::Recommended | Choice::Trying(_) | Choice::Unlocked => {}
            Choice::Everything { .. } => {
                barred.retain(|_, r| !r.may_be_approved() && !r.is_failed_build());
            }
            Choice::Picked { rest, .. } => {
                let left_out = updates
                    .iter()
                    .filter_map(|update| rest.get_key_value(&update.name));
                barred.extend(left_out.map(|(name, reason)| (name.clone(), reason.clone())));
            }
        }
        // Over the rest, which waits all the same once this is unlocked.
        barred.extend(ignored(updates.iter().map(|u| &u.name), self.manager));
        let mut resolution = Resolution::new(self.offers, self.manager, decisions.holds.clone());
        resolution.providers = choice.providers();
        resolution.provide_for(updates, &barred, self.graph, self.manager);
        resolution.keep_what_these_need(self.graph, updates, &decisions.archived);
        if let Choice::Picked {
            remove: Some(removal),
            ..
        } = choice
        {
            resolution.removals.insert(
                removal.name.clone(),
                Removing {
                    removal: removal.clone(),
                    kept_for: None,
                    removed_for: BTreeSet::new(),
                    chosen: true,
                },
            );
        }
        resolution
    }

    /// The updates that would leave two builds installed that were found to
    /// conflict, should `resolution` install `installs`.
    fn conflicting(
        &self,
        resolution: &Resolution,
        installs: &[PendingUpgrade],
    ) -> BTreeMap<String, HoldReason> {
        let offers = self.offers.iter().filter_map(|offer| {
            let installed = offer.installed.as_ref()?;
            Some((offer.package.name.as_str(), installed.version.as_str()))
        });
        let kept = self.kept.iter();
        let mut after: BTreeMap<&str, &str> = offers
            .chain(kept.map(|kept| (kept.name.as_str(), kept.build.version.as_str())))
            .collect();
        for gone in installs.iter().flat_map(|install| &install.replaces) {
            after.remove(gone.as_str());
        }
        for update in &self.found.updates {
            if !resolution.holds.contains_key(&update.name) {
                after.insert(&update.name, &update.version);
            }
        }
        after.extend(
            installs
                .iter()
                .map(|i| (i.name.as_str(), i.version.as_str())),
        );
        after.retain(|name, _| !resolution.removals.contains_key(*name));
        let conflicts = &self.local.conflicts;
        let offered = self.versions().collect();
        let mut waits = BTreeMap::new();
        for conflict in conflicts.among(&after) {
            let mut sides = conflict.sides().to_vec();
            if let Some((new, old)) = conflicts.moved(conflict, &offered) {
                let reason = HoldReason::DependsOnHeld {
                    waits_for: old.to_owned(),
                    dependency: old.to_owned(),
                };
                sides = vec![(new, reason)];
            }
            for (package, reason) in sides {
                let cause = if resolution.additions.contains_key(package) {
                    package
                } else {
                    brought_by(package, installs)
                };
                let causes = resolution.causes(&BTreeSet::from([cause.to_owned()]));
                // The other may have no update.
                let updates = causes
                    .into_iter()
                    .filter(|name| resolution.versions.contains_key(name));
                waits.extend(updates.map(|name| (name, reason.clone())));
            }
        }
        waits
    }

    /// What a person may do about each conflict that has updates wait in
    /// `recommended`. `picking` is what each update needs.
    fn conflicts(
        &mut self,
        picking: &BTreeMap<String, Picking>,
        recommended: &Settled,
    ) -> Vec<PackageConflict> {
        let waits = recommended.held();
        let mut found = Vec::new();
        for conflict in self.local.conflicts.iter() {
            let why = conflict.sides().map(|(_, reason)| reason);
            let waiting = || waits.iter().filter(|(_, reason)| why.contains(reason));
            // One new to the machine stands for the update it comes with.
            let side = |name: &str, other: &str| {
                if self.manager.standing(name).is_some() {
                    return Some(name.to_owned());
                }
                let mut updates = waiting().map(|(update, _)| update);
                updates.find(|update| *update != other).cloned()
            };
            let one = side(&conflict.package, &conflict.with);
            let other = side(&conflict.with, &conflict.package);
            if let (Some(one), Some(other), true) = (one, other, waiting().next().is_some())
                && one != other
            {
                let choices = [
                    self.conflict_choice(&one, &other, picking, recommended),
                    self.conflict_choice(&other, &one, picking, recommended),
                ];
                let may_be_made = choices.iter().any(|choice| choice.may_be_made);
                if !may_be_made && !choices.iter().all(ConflictChoice::says_why_not) {
                    continue;
                }
                found.push(PackageConflict {
                    choices,
                    package: one,
                    version: conflict.version.clone(),
                    with: other,
                    with_version: conflict.with_version.clone(),
                });
            }
        }
        found
    }

    /// What removing one package for the other that `stays` comes to, tried
    /// as a person would choose it.
    fn conflict_choice(
        &mut self,
        removes: &str,
        stays: &str,
        picking: &BTreeMap<String, Picking>,
        recommended: &Settled,
    ) -> ConflictChoice {
        let mut installs = BTreeSet::new();
        let mut next = vec![stays];
        while let Some(name) = next.pop() {
            if let Some(picking) = picking.get(name)
                && name != removes
                && installs.insert(name.to_owned())
            {
                next.extend(picking.needs.iter().map(String::as_str));
            }
        }
        // What no repository offers installs after the removal, so the package
        // stays as it is, and its update comes with the next.
        if self
            .found
            .updates
            .iter()
            .any(|u| installs.contains(&u.name))
        {
            installs.clear();
        }
        // What is new to the machine comes with what needs it.
        let picks: Vec<Pick> = self
            .versions()
            .filter(|(name, _)| installs.contains(*name))
            .map(|(name, version)| Pick {
                name: name.to_owned(),
                version: version.to_owned(),
                reasons: Vec::new(),
                provider: None,
            })
            .collect();
        installs.retain(|name| picks.iter().any(|pick| pick.name == *name));
        let computer_needs = self.stays(removes);
        let mut needed_by = self.manager.linking(removes);
        needed_by.remove(stays);
        let brings = if computer_needs || !needed_by.is_empty() {
            None
        } else {
            let choice = self.picked(&picks, Some(removes), &BTreeMap::new(), recommended);
            let settled = self.settle(&choice).ok();
            settled.and_then(|settled| settled.brings(removes, &installs))
        };
        if brings.is_none() {
            needed_by.extend(self.needing(removes));
        }
        // With `removes` gone, it would conflict with these all the same.
        let waits = recommended.held();
        let also = picking
            .get(stays)
            .into_iter()
            .flat_map(|picking| &picking.also);
        let others = waits.get(stays).into_iter().chain(also);
        let blocked_by = others.filter_map(|reason| match reason {
            HoldReason::Conflict { package, with } if package == stays && with != removes => {
                Some(with.clone())
            }
            _ => None,
        });
        let is_told = computer_needs || !needed_by.is_empty();
        let blocked_by = if brings.is_none() && !is_told && installs.contains(stays) {
            blocked_by.collect()
        } else {
            BTreeSet::new()
        };
        let standing = self.manager.standing(removes);
        ConflictChoice {
            removes: removes.to_owned(),
            version: standing.map_or_else(String::new, |standing| standing.version),
            may_be_made: brings.is_some(),
            installs,
            brings: brings.unwrap_or_default(),
            needed_by,
            computer_needs,
            blocked_by,
        }
    }

    /// Whether the installed `package` stays when another has the same file.
    fn stays(&self, package: &str) -> bool {
        self.manager.asks_first(package) || !self.computer_needs(package).is_empty()
    }

    /// What the computer runs on that the installed `package` is or stands in
    /// for, by name. It then stays, but for one that is the same to it.
    fn computer_needs(&self, package: &str) -> BTreeSet<String> {
        let offer = self
            .offers
            .iter()
            .find(|offer| offer.package.name == package);
        let kept = self.kept.iter().find(|kept| kept.name == package);
        let installed = offer
            .and_then(|offer| offer.installed.as_ref())
            .or(kept.map(|kept| &kept.build));
        // Its modules are built here, and no package has their files.
        let mut depends = installed.iter().flat_map(|build| &build.depends);
        let builds_modules = depends.any(|need| Depend::new(need.as_str()).name() == "dkms");
        let itself = offer.is_some_and(|offer| offer.kernel || offer.modules)
            || kept.is_some_and(|kept| !kept.modules.is_empty())
            || self.manager.relies_on(package)
            || builds_modules
            || package.ends_with("-keyring")
            || self.rules.is_essential(package);
        installed
            .iter()
            .flat_map(|build| &build.provides)
            .map(|provided| Depend::new(provided.as_str()).name().to_owned())
            .filter(|provided| self.rules.is_essential(provided))
            .chain(itself.then(|| package.to_owned()))
            .collect()
    }

    /// What the computer runs on among the installed packages that `problems`
    /// could have removed, as [`computer_needs`](Self::computer_needs) gives
    /// it.
    fn needed_among(&self, problems: &[Problem]) -> BTreeMap<String, BTreeSet<String>> {
        problems
            .iter()
            .filter_map(|problem| match problem {
                Problem::Unmet { need, .. } => Some(&need.needed_by),
                Problem::Conflict { with, .. } => Some(with),
                Problem::Needed { .. } => None,
            })
            .map(|package| (package.clone(), self.computer_needs(package)))
            .filter(|(_, needs)| !needs.is_empty())
            .collect()
    }

    /// The installed packages that need `package` as they are now.
    fn needing(&mut self, package: &str) -> BTreeSet<String> {
        let everything = self.versions().map(|(name, _)| name.to_owned()).collect();
        let attempt = self.manager.attempt(
            &everything,
            &BTreeMap::new(),
            &[],
            &BTreeSet::new(),
            &BTreeSet::from([package.to_owned()]),
        );
        let Ok(Attempt::Refused(problems)) = attempt else {
            return BTreeSet::new();
        };
        let needs = problems.into_iter().filter_map(|problem| match problem {
            Problem::Needed { need, .. } => Some(need.needed_by),
            _ => None,
        });
        needs.collect()
    }

    fn versions(&self) -> impl Iterator<Item = (&str, &str)> {
        let offers = self
            .offers
            .iter()
            .map(|offer| (&offer.package.name, &offer.package.version));
        let updates = self.found.updates.iter();
        offers
            .chain(updates.map(|update| (&update.name, &update.version)))
            .map(|(name, version)| (name.as_str(), version.as_str()))
    }

    /// What a repository offers that installs with `recommended`.
    fn ready(&self, recommended: &Settled) -> BTreeSet<String> {
        let names = self.offers.iter().map(|offer| &offer.package.name);
        names
            .filter(|name| !recommended.resolution.holds.contains_key(*name))
            .cloned()
            .collect()
    }

    /// The names of the updates a person is shown when `recommended` installs.
    fn shown<'s>(&'s self, recommended: &'s Settled) -> BTreeSet<&'s str> {
        self.offers
            .iter()
            .map(|offer| offer.package.name.as_str())
            .filter(|name| !recommended.resolution.removals.contains_key(*name))
            .chain(recommended.foreign().map(|(name, _)| name))
            .collect()
    }

    /// What installs of the `picks` of a person, of what `recommended`
    /// settled, and a sentence for each that says why it does not. What they
    /// chose to remove goes in the one transaction they were shown, or nothing
    /// changes. `picking` is what each update needs.
    fn as_chosen(
        &mut self,
        picks: &[Pick],
        picking: &BTreeMap<String, Picking>,
        recommended: &Settled,
    ) -> Result<(Settled, Vec<String>), Error> {
        let untold = untold(picks, picking, recommended);
        let Some(ChosenRemoval { removes, conflict }) = &self.local.remove else {
            let settled = self.settle(&self.picked(picks, None, &untold, recommended))?;
            let left_out = self.left_out(picks, &untold, recommended, &settled);
            return Ok((settled, left_out));
        };
        let shown = conflict.choices.iter().find(|choice| {
            let installs = picks.iter().map(|pick| &pick.name);
            choice.may_be_made
                && choice.removes == *removes
                && choice.installs == installs.cloned().collect()
        });
        if let Some(shown) = shown
            && self.conflicts(picking, recommended).contains(conflict)
        {
            let choice = self.picked(picks, Some(removes), &untold, recommended);
            let settled = self.settle(&choice)?;
            if settled.brings(removes, &shown.installs).as_ref() == Some(&shown.brings) {
                return Ok((settled, Vec::new()));
            }
        }
        let unchanged = self.settle(&self.picked(&[], None, &untold, recommended))?;
        let mut left_out = self.left_out(picks, &untold, recommended, &unchanged);
        left_out.push(format!(
            "{removes} was not removed, because this changed since you saw it"
        ));
        Ok((unchanged, left_out))
    }

    /// The choice of a person who picked `picks` of what `recommended`
    /// settled. Only the build they were shown installs. One that waits for a
    /// reason `untold` to them stays, and so does one they chose a provider
    /// for if it waits for anything else.
    fn picked(
        &self,
        picks: &[Pick],
        remove: Option<&str>,
        untold: &BTreeMap<String, HoldReason>,
        recommended: &Settled,
    ) -> Choice {
        let waits = recommended.held();
        let versions: BTreeMap<&str, &str> = self.versions().collect();
        let archived: BTreeSet<(String, String)> = recommended
            .older()
            .map(|build| (build.name.clone(), build.version.clone()))
            .filter(|(name, version)| {
                !untold.contains_key(name)
                    && picks
                        .iter()
                        .any(|pick| pick.name == *name && pick.version == *version)
            })
            .collect();
        let (as_shown, changed): (Vec<&Pick>, Vec<&Pick>) = picks
            .iter()
            .filter(|pick| !archived.contains(&(pick.name.clone(), pick.version.clone())))
            .partition(|pick| {
                let as_told = match waits.get(&pick.name) {
                    None | Some(HoldReason::AmbiguousDependency { .. }) => true,
                    Some(_) => pick.provider.is_none(),
                };
                versions.get(pick.name.as_str()) == Some(&pick.version.as_str())
                    && !untold.contains_key(&pick.name)
                    && as_told
            });
        let providers = as_shown
            .iter()
            .filter_map(|pick| pick.provider.clone())
            .collect();
        let shown = self.shown(recommended);
        let mut needs = self.needs(recommended);
        needs.retain(|name, _| shown.contains(name.as_str()));
        let sets = rules::sets(self.graph, &self.found.updates, self.rules, &needs);
        let mut others = with_sets(&waits, &sets);
        let ready_left_out = shown
            .iter()
            .filter(|name| !others.contains_key(**name))
            .filter(|name| !picks.iter().any(|pick| pick.name == **name));
        let mut stays: BTreeMap<String, HoldReason> = changed
            .iter()
            .map(|pick| pick.name.as_str())
            .chain(ready_left_out.copied())
            .map(|name| {
                let reason = untold.get(name).or_else(|| waits.get(name)).cloned();
                (name.to_owned(), reason.unwrap_or(HoldReason::NotPicked))
            })
            .collect();
        // What is built on any of these stays with them.
        others.retain(|name, _| !stays.contains_key(name));
        let built_on = rules::built_on(self.graph, &self.found.updates, &others);
        keep_with_libraries(&mut stays, &as_shown, &built_on);
        let mut picked: BTreeSet<&str> = as_shown
            .into_iter()
            .map(|pick| pick.name.as_str())
            .filter(|name| !stays.contains_key(*name))
            .collect();
        // A build again for a library that waits is not among what a person
        // is shown, and comes with the library.
        for update in &self.found.updates {
            let mut built_for = update.rebuilds().filter_map(Rebuild::built_for);
            if !shown.contains(update.name.as_str())
                && built_for.any(|package| picked.contains(package))
            {
                picked.insert(&update.name);
            }
        }
        let never = self.at_most.as_ref().map(Settled::held).unwrap_or_default();
        let refused = |name: &str| {
            let is_refused = HoldReason::comes_of_refusal(name, |other| never.get(other));
            never.get(name).filter(|_| is_refused)
        };
        let rest = versions
            .into_keys()
            .filter(|name| !picked.contains(name))
            .map(|name| {
                let still_waits = |reason: &HoldReason| match reason {
                    HoldReason::HeldDependency { held, .. } => {
                        !held.iter().any(|other| picked.contains(other.as_str()))
                    }
                    _ => reason
                        .waits_for()
                        .is_none_or(|other| !picked.contains(other)),
                };
                let reason = stays
                    .get(name)
                    .or_else(|| refused(name).filter(|reason| still_waits(reason)))
                    .or_else(|| waits.get(name).filter(|reason| still_waits(reason)));
                let reason = reason.cloned().unwrap_or(HoldReason::NotPicked);
                (name.to_owned(), reason)
            })
            .collect();
        Choice::Picked {
            rest,
            archived,
            ready: self.ready(recommended),
            providers,
            remove: remove.and_then(|package| self.chosen_removal(package)),
        }
    }

    /// The removal of an installed `package` that another conflicts with.
    fn chosen_removal(&self, package: &str) -> Option<Removal> {
        if self.stays(package) {
            return None;
        }
        let with = self.local.conflicts.iter().find_map(|conflict| {
            let FileConflict {
                package: one,
                with: other,
                ..
            } = conflict;
            match package {
                name if name == one => Some(other),
                name if name == other => Some(one),
                _ => None,
            }
        })?;
        Some(Removal {
            name: package.to_owned(),
            version: self.manager.standing(package)?.version,
            because: InTheWay::Chosen { with: with.clone() },
        })
    }

    /// Why each of `picks` that `settled` leaves out does not install.
    /// `recommended` is what installs with none picked.
    fn left_out(
        &self,
        picks: &[Pick],
        untold: &BTreeMap<String, HoldReason>,
        recommended: &Settled,
        settled: &Settled,
    ) -> Vec<String> {
        let versions: BTreeMap<&str, &str> = self.versions().collect();
        let held = settled.held();
        let installs: BTreeSet<&str> = settled
            .installs
            .iter()
            .map(|install| install.name.as_str())
            .chain(
                settled
                    .archived
                    .iter()
                    .map(|entry| entry.build.name.as_str()),
            )
            .chain(
                settled
                    .foreign()
                    .filter(|(_, held)| held.is_none())
                    .map(|(name, _)| name),
            )
            // What only another needed goes with it.
            .chain(recommended.added().map(|(name, _)| name))
            // One built with it may take its place.
            .chain(settled.resolution.removals.keys().map(String::as_str))
            .collect();
        picks
            .iter()
            .filter(|pick| !installs.contains(pick.name.as_str()))
            .map(|Pick { name, version, .. }| {
                let archived = recommended
                    .older()
                    .any(|build| build.name == *name && build.version == *version);
                let offered = versions.get(name.as_str()) == Some(&version.as_str());
                let reason = if offered {
                    untold.get(name).or_else(|| held.get(name)).cloned()
                } else {
                    self.lacks(name, version, &settled.resolution.holds)
                        .map(|need| settled.resolution.waits_for(need))
                };
                if let Some(reason) = reason {
                    return format!("{name} {version} was left out: {reason}");
                }
                match held.get(name) {
                    _ if archived && !untold.contains_key(name) => format!(
                        "{name} {version} does not fit what else was selected, and was left out"
                    ),
                    Some(_) => {
                        format!("{name} {version} changed since it was selected, and was left out")
                    }
                    None => format!("{name} {version} is no longer offered, and was left out"),
                }
            })
            .collect()
    }

    /// What picking each update by hand comes with, by its name, and the sets
    /// of them.
    fn picking(&mut self, recommended: &Settled) -> (BTreeMap<String, Picking>, Vec<Set>) {
        let updates = &self.found.updates;
        let waits = recommended.held();
        let (never, asked) = self.at_most.as_ref().map_or_else(
            || (waits.clone(), BTreeMap::new()),
            |settled| (settled.held(), settled.resolution.asked.clone()),
        );
        let mut by_rule = self.rules.reasons(
            self.graph,
            &mut self.sources,
            &self.local.first_offered,
            self.now,
        );
        by_rule.push(self.found.barred.clone());
        by_rule.push(asked);
        by_rule.push(self.once_unlocked.clone());
        let unlocked = self.unlocked.as_ref();
        by_rule.extend(unlocked.map(|settled| settled.resolution.asked.clone()));
        by_rule.push(never.clone());
        by_rule.extend(self.other_conflicts(&waits));
        let own: BTreeMap<String, HoldReason> = waits
            .iter()
            .filter(|(_, reason)| !reason.follows())
            .map(|(name, reason)| (name.clone(), reason.clone()))
            .collect();
        let unlocked = self.unlocked.as_ref().map(Settled::held);
        let reach = Reach::new(&waits, &never, unlocked.as_ref());
        let shown = self.shown(recommended);
        let keep_shown = |needs: &mut Needs| {
            needs.retain(|name, _| shown.contains(name.as_str()));
            for (name, needed) in needs {
                needed.retain(|needed| shown.contains(needed.as_str()));
                reach.trim(name, needed);
            }
        };
        let mut needs = self.needs(recommended);
        keep_shown(&mut needs);
        let sets = rules::sets(self.graph, updates, self.rules, &needs);
        for (name, libraries) in rules::built_on(self.graph, updates, &with_sets(&waits, &sets)) {
            needs.entry(name).or_default().extend(libraries);
        }
        keep_shown(&mut needs);
        self.add_new(recommended, &waits, &mut needs);
        let mut consequences = self.consequences(&reach, &needs);
        let mut providers = self.providers(&waits, &needs, recommended);
        let picking = self
            .versions()
            .map(|(name, _)| name)
            .chain(recommended.added().map(|(name, _)| name))
            .map(|name| {
                // What it waits for in its own set is shown with it.
                let set = sets
                    .iter()
                    .find(|set| set.packages.iter().any(|p| p == name));
                let apart = |other: &str| {
                    let within = |set: &Set| set.packages.iter().any(|p| p == other);
                    other != name && !set.is_some_and(within)
                };
                let mut also = Vec::new();
                if let Some(main) = waits.get(name) {
                    let others = own.iter().filter(|(other, _)| apart(other));
                    let others = others.map(|(other, reason)| (other.clone(), reason.clone()));
                    let follows = own
                        .contains_key(name)
                        .then(|| self.follows(&others.collect(), name))
                        .flatten();
                    let given = by_rule.iter().filter_map(|reasons| reasons.get(name));
                    for reason in given.cloned().chain(follows) {
                        if reason != *main
                            && !also.contains(&reason)
                            && reason.waits_for().is_none_or(apart)
                        {
                            also.push(reason);
                        }
                    }
                }
                let picking = Picking {
                    may_be_picked: reach.may_be_picked(name),
                    may_be_unlocked: reach.may_be_unlocked(name),
                    needs: needs.remove(name).unwrap_or_default(),
                    also,
                    unlocking: consequences.remove(name).unwrap_or_default(),
                    providers: providers.remove(name).unwrap_or_default(),
                };
                (name.to_owned(), picking)
            })
            .collect();
        (picking, sets)
    }

    /// Adds to `needs` what is new to the machine and comes with each update that
    /// does not wait.
    fn add_new(
        &self,
        recommended: &Settled,
        waits: &BTreeMap<String, HoldReason>,
        needs: &mut Needs,
    ) {
        let updates = &self.found.updates;
        for (new, need) in recommended.added() {
            let offers = self.offers.iter().map(|offer| {
                let depends = &offer.relations.depends;
                (offer.package.name.as_str(), depends)
            });
            let names_it = offers
                .chain(updates.iter().map(|u| (u.name.as_str(), &u.depends)))
                .filter(|(name, depends)| {
                    let mut depends = depends.iter();
                    !waits.contains_key(*name)
                        && depends.any(|d| Depend::new(d.as_str()).name() == new)
                })
                .map(|(name, _)| name);
            for name in names_it.chain([need.needed_by.as_str()]) {
                needs
                    .entry(name.to_owned())
                    .or_default()
                    .insert(new.to_owned());
            }
        }
    }

    /// Every conflict found of each update that `waits` for one.
    fn other_conflicts(
        &self,
        waits: &BTreeMap<String, HoldReason>,
    ) -> Vec<BTreeMap<String, HoldReason>> {
        let offered: BTreeMap<&str, &str> = self.versions().collect();
        let is_met = |name: &str, version: &str| {
            let installed = self.manager.standing(name);
            installed
                .is_some_and(|now| now.version == version || offered.get(name) == Some(&version))
        };
        let may_meet = self.local.conflicts.iter().filter(|conflict| {
            is_met(&conflict.package, &conflict.version)
                && is_met(&conflict.with, &conflict.with_version)
        });
        may_meet
            .map(|conflict| {
                let sides = conflict.sides().into_iter();
                sides
                    .filter(|(name, _)| {
                        matches!(waits.get(*name), Some(HoldReason::Conflict { .. }))
                    })
                    .map(|(name, reason)| (name.to_owned(), reason))
                    .collect()
            })
            .collect()
    }

    /// What a person may choose from for each update that `waits` because
    /// several packages provide what it needs, by its name. `needs` is what
    /// each update needs of the others.
    fn providers(
        &mut self,
        waits: &BTreeMap<String, HoldReason>,
        needs: &Needs,
        recommended: &Settled,
    ) -> BTreeMap<String, Vec<Provider>> {
        let mut offered = BTreeMap::new();
        for (name, reason) in waits {
            let HoldReason::AmbiguousDependency { providers, .. } = reason else {
                continue;
            };
            let mut fits: Vec<Provider> = Vec::new();
            let mut conflicts = 0;
            for provider in providers {
                // There can be a hundred, which mostly come with the same.
                let same = fits.last().map(|last| last.needs.clone()).filter(|with| {
                    let held = self.held_when_picked(name, provider, with, recommended);
                    held.is_ok_and(|held| !held.contains_key(name))
                });
                let installs = same.map_or_else(
                    || self.installs_with(name, provider, needs, recommended),
                    Ok,
                );
                match installs {
                    Ok(needs) => fits.push(Provider {
                        name: provider.clone(),
                        description: self.manager.description(provider),
                        usual: false,
                        needs,
                    }),
                    Err(Some(
                        HoldReason::Conflict { .. }
                        | HoldReason::ComputerNeeds { .. }
                        | HoldReason::InTheWay { .. },
                    )) => conflicts += 1,
                    Err(_) => {}
                }
            }
            let known: Vec<&String> = providers
                .iter()
                .filter(|provider| self.rules.is_usual(provider))
                .collect();
            let only_one = fits.len() == 1 && conflicts == providers.len() - 1;
            for provider in &mut fits {
                provider.usual = only_one || known == [&provider.name];
            }
            fits.sort_by_key(|provider| !provider.usual);
            offered.insert(name.clone(), fits);
        }
        offered
    }

    /// The other updates that `name` installs with once `provider` provides
    /// what it needs, or why it still waits, if that is known. All of them
    /// install by the rules.
    fn installs_with(
        &mut self,
        name: &str,
        provider: &str,
        needs: &Needs,
        recommended: &Settled,
    ) -> Result<BTreeSet<String>, Option<HoldReason>> {
        let trying = Choice::Trying(BTreeSet::from([provider.to_owned()]));
        let by_rule = self.settle(&trying).map_err(|_| None)?.held();
        let updates: BTreeSet<String> = self.versions().map(|(name, _)| name.to_owned()).collect();
        let mut with = BTreeSet::new();
        let mut more = vec![name.to_owned()];
        loop {
            while let Some(next) = more.pop() {
                if let Some(reason) = by_rule.get(&next) {
                    return Err(Some(reason.clone()));
                }
                if updates.contains(&next) && with.insert(next.clone()) {
                    more.extend(needs.get(&next).into_iter().flatten().cloned());
                }
            }
            let mut held = self
                .held_when_picked(name, provider, &with, recommended)
                .map_err(|_| None)?;
            let Some(reason) = held.remove(name) else {
                with.retain(|other| other != name && !held.contains_key(other));
                return Ok(with);
            };
            more = match &reason {
                HoldReason::HeldDependency { held, .. } => held.clone(),
                _ => reason.waits_for().map(str::to_owned).into_iter().collect(),
            };
            more.retain(|other| updates.contains(other) && !with.contains(other));
            if more.is_empty() {
                return Err(Some(reason));
            }
        }
    }

    /// What waits, and why, when a person picks `name` with `provider`, and
    /// the updates in `with`.
    fn held_when_picked(
        &mut self,
        name: &str,
        provider: &str,
        with: &BTreeSet<String>,
        recommended: &Settled,
    ) -> Result<BTreeMap<String, HoldReason>, Error> {
        let picks: Vec<Pick> = self
            .versions()
            .filter(|(picked, _)| *picked == name || with.contains(*picked))
            .map(|(picked, version)| Pick {
                name: picked.to_owned(),
                version: version.to_owned(),
                reasons: Vec::new(),
                provider: (picked == name).then(|| provider.to_owned()),
            })
            .collect();
        let choice = self.picked(&picks, None, &BTreeMap::new(), recommended);
        Ok(self.settle(&choice)?.held())
    }

    /// Why the update `name`, which waits on its own account, would wait with
    /// one of `others` if it did not.
    fn follows(&self, others: &BTreeMap<String, HoldReason>, name: &str) -> Option<HoldReason> {
        let update = self.found.updates.iter().find(|u| u.name == name);
        let Some(update) = update else {
            return self.rules.follows(self.graph, others, name);
        };
        let judged = rules::foreign(self.graph, others, vec![update.clone()], &[], Ties::BuiltOn);
        match judged.into_iter().next()?.status {
            Status::Hold { reason } => Some(reason),
            Status::Install => None,
        }
    }
}

/// The updates that bring in `package`, if it is among those `added`, or else
/// itself. `users` has what each package that installs depends on.
fn bringing<'n>(
    package: &'n str,
    added: &BTreeMap<&str, &'n Need>,
    users: &[(&'n str, Vec<Depend>)],
) -> BTreeSet<&'n str> {
    let mut updates = BTreeSet::new();
    // Packages new to the machine may need each other.
    let mut seen = BTreeSet::new();
    let mut next = vec![package];
    while let Some(name) = next.pop() {
        let Some(need) = added.get(name) else {
            updates.insert(name);
            continue;
        };
        if seen.insert(name) {
            let names_it = |depends: &[Depend]| depends.iter().any(|d| d.name() == name);
            let naming = users.iter().filter(|(_, depends)| names_it(depends));
            next.extend(naming.map(|(user, _)| *user));
            next.push(&need.needed_by);
        }
    }
    updates
}

/// Adds to `stays` each of `picks` built on a library in it.
fn keep_with_libraries(
    stays: &mut BTreeMap<String, HoldReason>,
    picks: &[&Pick],
    built_on: &Needs,
) {
    while let Some((name, library)) = picks.iter().find_map(|pick| {
        let mut libraries = built_on.get(&pick.name)?.iter();
        let library = libraries.find(|library| stays.contains_key(*library))?;
        (!stays.contains_key(&pick.name)).then(|| (pick.name.clone(), library.clone()))
    }) {
        let reason = HoldReason::DependsOnHeld {
            waits_for: library.clone(),
            dependency: library,
        };
        stays.insert(name, reason);
    }
}

/// What `waits`, and the rest of each of the `sets` any of it is in, which a
/// person is shown to wait with it.
fn with_sets(waits: &BTreeMap<String, HoldReason>, sets: &[Set]) -> BTreeMap<String, HoldReason> {
    let mut all = waits.clone();
    for set in sets {
        let reason = set.packages.iter().find_map(|name| waits.get(name));
        if let Some(reason) = reason {
            for name in &set.packages {
                all.entry(name.clone()).or_insert_with(|| reason.clone());
            }
        }
    }
    all
}

/// A package that installs and would leave a foreign one broken that cannot be
/// built again for it, by name, and why it waits, unless it `leaves` that one
/// as it is.
fn unbuilt(
    foreign: &[ForeignEntry],
    holds: &BTreeMap<String, HoldReason>,
    leaves: impl Fn(&str, &str) -> bool,
) -> Option<(String, HoldReason)> {
    let waiting = foreign
        .iter()
        .filter(|entry| entry.status != Status::Install)
        .map(|entry| &entry.update);
    waiting
        .flat_map(|update| update.rebuilds().map(move |rebuild| (update, rebuild)))
        .filter_map(|(update, rebuild)| Some((&update.name, rebuild.held_for(&update.name)?)))
        .find(|(program, (package, _))| !holds.contains_key(*package) && !leaves(program, package))
        .map(|(_, (package, reason))| (package.to_owned(), reason))
}

/// The unread news that asks for manual steps, and a warning if it could not
/// be read. Read only when there is an update.
fn unread_news(
    rules: &Rules,
    sources: &mut Sources<'_>,
    now: i64,
    acknowledged: &mut Acknowledged,
    pending: &Pending,
    updates: &[ForeignUpdate],
) -> (Vec<Notice>, Vec<String>) {
    if pending.offers.is_empty() && updates.is_empty() {
        return (Vec::new(), Vec::new());
    }
    // Each update by its name, and by those of what it replaces.
    let offered = pending.offers.iter().flat_map(|offer| {
        let name = offer.package.name.as_str();
        let replaced = offer.package.replaces.iter().map(String::as_str);
        iter::once(name)
            .chain(replaced)
            .map(move |known_as| (known_as, name))
    });
    let updates: Vec<(&str, &str)> = offered
        .chain(
            updates
                .iter()
                .map(|update| (update.name.as_str(), update.name.as_str())),
        )
        .collect();
    let packages: BTreeSet<&str> = pending
        .kept
        .iter()
        .map(|kept| kept.name.as_str())
        .chain(updates.iter().map(|(known_as, _)| *known_as))
        .collect();
    let (items, warnings) = rules.unread_news(sources.news, now, acknowledged, &packages);
    let notices = items.into_iter().map(|(item, about)| Notice {
        digest: item.digest(),
        item,
        holds_everything: about.is_none(),
        packages: updates
            .iter()
            .filter(|(known_as, _)| {
                about
                    .as_ref()
                    .is_some_and(|names| names.contains(*known_as))
            })
            .map(|(_, name)| (*name).to_owned())
            .collect(),
    });
    (notices.collect(), warnings)
}

/// The foreign updates, without the rebuilds for what waits, and what only
/// those need. One the AUR has newer stays as an update, and one that something
/// waits for stays to say why it waits itself.
fn without_needless_rebuilds(
    entries: Vec<ForeignEntry>,
    holds: &BTreeMap<String, HoldReason>,
) -> Vec<ForeignEntry> {
    let hold = |rebuild: &Rebuild| holds.get(rebuild.built_for()?);
    let mut left: Vec<ForeignEntry> = entries
        .into_iter()
        .filter_map(|mut entry| {
            let update = &mut entry.update;
            let waits_for_it = |reason: &HoldReason| reason.waits_for() == Some(&update.name);
            if entry.status != Status::Install
                && update.rebuilds().filter_map(hold).any(waits_for_it)
            {
                return Some(entry);
            }
            let (needless, needed): (Vec<Rebuild>, Vec<Rebuild>) =
                update.rebuilds().cloned().partition(|r| hold(r).is_some());
            let mut needed = needed.into_iter();
            update.rebuild = needed.next();
            update.also_for = needed.collect();
            let is_newer = update.installed().is_some_and(|from| {
                alpm::vercmp(update.version.as_str(), from) == std::cmp::Ordering::Greater
            });
            (needless.is_empty() || update.rebuild.is_some() || is_newer).then_some(entry)
        })
        .collect();
    let is_needless = |new: &ForeignEntry, left: &[ForeignEntry]| {
        let mut others = left.iter().map(|entry| &entry.update);
        new.update.installed().is_none()
            && !others.any(|other| other.need_of(&new.update).is_some())
    };
    while let Some(index) = left.iter().position(|new| is_needless(new, &left)) {
        left.remove(index);
    }
    left
}

struct Addition {
    need: Need,
    /// The pending upgrades it was added for, which wait if it cannot come.
    added_for: BTreeSet<String>,
}

struct Removing {
    removal: Removal,
    /// Why it goes only with a person's approval, if it does.
    kept_for: Option<KeptFor>,
    /// The upgrades it is in the way of.
    removed_for: BTreeSet<String>,
    /// Whether a person chose to do without it, whatever upgrades.
    chosen: bool,
}

enum Remedy {
    /// Add a package for a dependency.
    Add { package: String, need: Need },
    /// Remove an installed package.
    Remove {
        removal: Removal,
        kept_for: Option<KeptFor>,
    },
    /// Hold back the upgrades responsible.
    Hold(HoldReason),
}

/// Whether the offered `package` is each of `needs` itself or provides it.
fn is_the_same(package: &str, needs: &BTreeSet<String>, manager: &impl PackageManager) -> bool {
    let provides: BTreeSet<String> = manager
        .relations(package)
        .into_iter()
        .flat_map(|(_, relations)| relations.provides)
        .map(|provided| Depend::new(provided).name().to_owned())
        .collect();
    needs
        .iter()
        .all(|need| need == package || provides.contains(need))
}

/// What has been decided so far.
struct Resolution {
    /// Every package the upgrade offers.
    pending: BTreeSet<String>,
    /// Of each package the upgrade offers, and of each foreign update.
    versions: BTreeMap<String, String>,
    holds: BTreeMap<String, HoldReason>,
    additions: BTreeMap<String, Addition>,
    removals: BTreeMap<String, Removing>,
    /// The installed packages found needed, which stay.
    needed: BTreeSet<String>,
    /// The upgrades that a person would have to approve, for what they remove.
    /// Set only for [`Choice::Everything`].
    asked: BTreeMap<String, HoldReason>,
    /// What to add where several packages provide what an update needs.
    providers: BTreeSet<String>,
    /// The foreign updates that were only to be built again for what waits.
    left_out: BTreeSet<String>,
}

/// A reason that each of `picks` waits in `recommended` and the person was not
/// told of, if there is one, by its name. `picking` has every reason but the
/// first.
fn untold(
    picks: &[Pick],
    picking: &BTreeMap<String, Picking>,
    recommended: &Settled,
) -> BTreeMap<String, HoldReason> {
    let waits = recommended.held();
    let mut untold = BTreeMap::new();
    for pick in picks {
        let is_it =
            |build: &ArchivedBuild| build.name == pick.name && build.version == pick.version;
        let mut upcoming = recommended.upcoming.iter().flat_map(|group| &group.builds);
        let reasons: Vec<&HoldReason> =
            if recommended.archived.iter().any(|entry| is_it(&entry.build)) {
                Vec::new()
            } else if let Some(older) = upcoming.find(|entry| is_it(&entry.build)) {
                vec![&older.reason]
            } else {
                let also = picking.get(&pick.name).map(|picking| &picking.also);
                let first = waits.get(&pick.name).into_iter();
                first.chain(also.into_iter().flatten()).collect()
            };
        let new = reasons
            .into_iter()
            .find(|reason| !pick.reasons.contains(reason));
        untold.extend(new.map(|reason| (pick.name.clone(), reason.clone())));
    }
    untold
}

/// What `package` installs for, among `installs`: itself, or if it is new to
/// the machine, the update that needs it.
pub(crate) fn brought_by<'p>(
    package: &'p str,
    installs: impl IntoIterator<Item = &'p PendingUpgrade>,
) -> &'p str {
    let needs: BTreeMap<&str, &str> = installs
        .into_iter()
        .filter_map(|install| match &install.change {
            Change::Dependency(need) => Some((install.name.as_str(), need.needed_by.as_str())),
            _ => None,
        })
        .collect();
    let mut cause = package;
    // No further than there are packages, should they need one another.
    for _ in 0..needs.len() {
        cause = needs.get(cause).copied().unwrap_or(cause);
    }
    cause
}

/// Those of `names` that pacman's configuration ignores, and that as why each
/// waits.
fn ignored<'n>(
    names: impl Iterator<Item = &'n String>,
    manager: &impl PackageManager,
) -> impl Iterator<Item = (String, HoldReason)> {
    names
        .filter(|name| manager.ignores(name))
        .map(|name| (name.clone(), HoldReason::Ignored))
}

impl Resolution {
    /// Adds to `holds` what pacman's configuration ignores, which stands over
    /// any rule.
    fn new(
        offers: &[Offer],
        manager: &impl PackageManager,
        mut holds: BTreeMap<String, HoldReason>,
    ) -> Self {
        let pending = offers
            .iter()
            .map(|offer| offer.package.name.clone())
            .collect();
        let versions = offers
            .iter()
            .map(|offer| (offer.package.name.clone(), offer.package.version.clone()))
            .collect();
        let names = offers.iter().map(|offer| &offer.package.name);
        holds.extend(ignored(names, manager));
        Self {
            pending,
            versions,
            holds,
            additions: BTreeMap::new(),
            removals: BTreeMap::new(),
            needed: BTreeSet::new(),
            asked: BTreeMap::new(),
            providers: BTreeSet::new(),
            left_out: BTreeSet::new(),
        }
    }

    /// Has the packages `updates` are of stay, and every installed package
    /// that the `updates` or the `archived` builds need: the package manager
    /// is not told what those need, so it cannot say so.
    fn keep_what_these_need(
        &mut self,
        graph: &Graph<'_>,
        updates: &[ForeignUpdate],
        archived: &[Replacement],
    ) {
        let needs: Vec<Depend> = updates
            .iter()
            .flat_map(ForeignUpdate::needs)
            .chain(archived.iter().flat_map(|replacement| &replacement.depends))
            .map(|need| Depend::new(need.as_str()))
            .collect();
        self.needed.extend(graph.installed_for(&needs));
        self.needed
            .extend(updates.iter().map(|update| update.name.clone()));
    }

    /// Whether what the package manager has held besides what the rules
    /// `decided` may leave something that does not fit. Archived builds fit what
    /// the rules held: one may need what waits now, or something that waits now
    /// may need the build it replaces. And nothing tells the package manager
    /// that a module and its kernel go together.
    fn may_unfit(&self, decided: &Decisions, offers: &[Offer]) -> bool {
        let is_new = |name: &String| !decided.holds.contains_key(name);
        let mut held = self.holds.keys().filter(|name| is_new(name));
        if !decided.archived.is_empty() {
            return held.next().is_some();
        }
        held.any(|name| {
            let mut offers = offers.iter().filter(|offer| offer.package.name == *name);
            offers.any(|offer| offer.kernel || offer.modules)
        })
    }

    fn held(&self) -> BTreeSet<String> {
        self.holds.keys().cloned().collect()
    }

    /// Adds what each foreign update needs that nothing on the machine
    /// answers, or holds the update when it cannot be had, and holds those
    /// `barred`, for which nothing is added. A need only the new build of a
    /// package that waits answers is left to the rules, and so is one
    /// another foreign update answers.
    fn provide_for(
        &mut self,
        updates: &[ForeignUpdate],
        barred: &BTreeMap<String, HoldReason>,
        graph: &Graph<'_>,
        manager: &impl PackageManager,
    ) {
        self.holds.extend(
            barred
                .iter()
                .map(|(name, reason)| (name.clone(), reason.clone())),
        );
        self.versions.extend(
            updates
                .iter()
                .map(|update| (update.name.clone(), update.version.clone())),
        );
        for update in updates
            .iter()
            .filter(|update| !barred.contains_key(&update.name))
        {
            for need in update.needs() {
                let dependency = Depend::new(need.as_str());
                let dependency: &Dep = &dependency;
                let foreign = updates.iter().any(|other| other.answers(dependency));
                if foreign || graph.answers(dependency) {
                    continue;
                }
                let need = Need {
                    dependency: need.clone(),
                    needed_by: update.name.clone(),
                };
                match self.satisfy(&need, manager) {
                    Ok(package) => {
                        self.additions
                            .entry(package)
                            .or_insert_with(|| Addition {
                                need,
                                added_for: BTreeSet::new(),
                            })
                            .added_for
                            .insert(update.name.clone());
                    }
                    Err(reason) => {
                        self.holds.insert(update.name.clone(), reason);
                        break;
                    }
                }
            }
        }
        self.drop_needless_changes();
    }

    /// Holds the foreign updates that wait, leaves out those of the `updates`
    /// not among `entries`, and says whether that leaves out anything added.
    fn keep_foreign(&mut self, updates: &[ForeignUpdate], entries: &[ForeignEntry]) -> bool {
        let is_kept = |name: &String| entries.iter().any(|entry| entry.update.name == *name);
        let names = updates.iter().map(|update| &update.name);
        self.left_out = names.filter(|name| !is_kept(name)).cloned().collect();
        for entry in entries {
            if let Status::Hold { reason } = &entry.status {
                self.holds
                    .entry(entry.update.name.clone())
                    .or_insert_with(|| reason.clone());
            }
        }
        let added = self.additions.len();
        self.drop_needless_changes();
        self.additions.len() < added
    }

    /// Leaves out what was added, or removed, only for what waits.
    fn drop_needless_changes(&mut self) {
        let removed = self.removed();
        let installs = |upgrade: &String| {
            !self.holds.contains_key(upgrade)
                && !removed.contains(upgrade)
                && !self.left_out.contains(upgrade)
        };
        self.additions
            .retain(|_, addition| addition.added_for.iter().any(installs));
        self.removals
            .retain(|_, removing| removing.chosen || removing.removed_for.iter().any(installs));
    }

    /// Holds each upgrade that would remove a package only a person can
    /// approve removing, unless `local` has their approval, and says whether
    /// there was one. Asked only once the package manager has accepted the
    /// removals, so that what is offered can be done. When `choice` is
    /// everything, they are only noted.
    fn hold_for_approval(&mut self, choice: &Choice, local: &Local) -> bool {
        let asking: BTreeSet<&String> = self
            .removals
            .values()
            .filter(|removing| removing.kept_for.is_some())
            .flat_map(|removing| &removing.removed_for)
            .filter(|upgrade| !self.holds.contains_key(*upgrade))
            .collect();
        let unapproved: Vec<(String, HoldReason)> = asking
            .into_iter()
            .map(|upgrade| {
                let removes = self
                    .removals
                    .values()
                    .filter(|removing| removing.removed_for.contains(upgrade))
                    .map(|removing| WouldRemove {
                        name: removing.removal.name.clone(),
                        kept_for: removing.kept_for.clone(),
                    })
                    .collect();
                (upgrade.clone(), HoldReason::InTheWay { removes })
            })
            .filter(|(upgrade, reason)| !local.approves(upgrade, &self.versions[upgrade], reason))
            .collect();
        if matches!(choice, Choice::Everything { .. }) {
            self.asked = unapproved.into_iter().collect();
            return false;
        }
        let found = !unapproved.is_empty();
        self.holds.extend(unapproved);
        self.drop_needless_changes();
        found
    }

    /// What has to wait besides, and why, for what was `learned` of the
    /// packages in `installs`, or of those that wait, which the package
    /// manager is not told.
    fn unmet(
        &self,
        learned: &Learned,
        offers: &[Offer],
        kept: &[Kept],
        installs: &[PendingUpgrade],
    ) -> BTreeMap<String, HoldReason> {
        let now: BTreeMap<&str, &str> = offers
            .iter()
            .filter_map(|offer| {
                let installed = offer.installed.as_ref()?;
                Some((offer.package.name.as_str(), installed.version.as_str()))
            })
            .chain(
                kept.iter()
                    .map(|kept| (kept.name.as_str(), kept.build.version.as_str())),
            )
            .collect();
        let mut after = now.clone();
        after.extend(
            installs
                .iter()
                .map(|install| (install.name.as_str(), install.version.as_str())),
        );
        let has = |versions: &BTreeMap<&str, &str>, dependency: &Depend| {
            versions.get(dependency.name()).is_some_and(|version| {
                satisfies_dep(dependency, dependency.name(), Version::new(*version))
            })
        };
        let mut unmet = BTreeMap::new();
        for install in installs {
            for need in learned.of(&install.name, &install.version) {
                if need.options().any(|option| has(&after, &option)) {
                    continue;
                }
                let reason = self.waits_for(need);
                let causes = self.causes(&BTreeSet::from([install.name.clone()]));
                unmet.extend(causes.into_iter().map(|cause| (cause, reason.clone())));
            }
        }
        for name in self.holds.keys() {
            let Some(version) = now.get(name.as_str()) else {
                continue;
            };
            let learned = learned.of(name, version);
            for need in learned.filter(|need| need.any_of.is_empty()) {
                let dependency = Depend::new(need.dependency.as_str());
                if self.pending.contains(dependency.name())
                    && has(&now, &dependency)
                    && !has(&after, &dependency)
                {
                    let reason = HoldReason::NeededByHeld {
                        waits_for: name.clone(),
                        dependency: need.dependency.clone(),
                    };
                    unmet.insert(dependency.name().to_owned(), reason);
                }
            }
        }
        unmet
    }

    /// Why a build waits that lacks what it was learned to `need`.
    fn waits_for(&self, need: &LearnedNeed) -> HoldReason {
        let mut held: Vec<String> = need
            .options()
            .filter(|option| {
                let name = option.name();
                self.holds.contains_key(name)
                    && self.versions.get(name).is_some_and(|version| {
                        satisfies_dep(option, name, Version::new(version.as_str()))
                    })
            })
            .map(|option| option.name().to_owned())
            .collect();
        let missing = Need {
            dependency: need.dependency.clone(),
            needed_by: need.package.clone(),
        };
        if held.is_empty() {
            HoldReason::MissingDependency(missing)
        } else if need.any_of.is_empty() {
            HoldReason::DependsOnHeld {
                waits_for: held.remove(0),
                dependency: missing.dependency,
            }
        } else {
            HoldReason::HeldDependency {
                need: missing,
                held,
            }
        }
    }

    fn added(&self) -> BTreeMap<String, Need> {
        self.additions
            .iter()
            .map(|(name, addition)| (name.clone(), addition.need.clone()))
            .collect()
    }

    fn removed(&self) -> BTreeSet<String> {
        self.removals.keys().cloned().collect()
    }

    fn removals(&self) -> Vec<Removal> {
        self.removals
            .values()
            .map(|removing| removing.removal.clone())
            .collect()
    }

    /// Acts on each problem, and says whether anything changed.
    fn resolve(
        &mut self,
        problems: &[Problem],
        manager: &impl PackageManager,
        delisted: &BTreeSet<String>,
        computer_needs: &BTreeMap<String, BTreeSet<String>>,
    ) -> bool {
        let mut changed = false;
        for problem in problems {
            changed |= match problem {
                Problem::Unmet { need, responsible } => self.act(responsible, |resolution, _| {
                    let stays = computer_needs.contains_key(&need.needed_by);
                    resolution.satisfy_or_remove(need, manager, delisted, stays)
                }),
                Problem::Conflict {
                    package,
                    with,
                    responsible,
                } => self.act(responsible, |resolution, causes| {
                    let needs = computer_needs.get(with);
                    resolution.clear_the_way(package, with, causes, manager, needs)
                }),
                Problem::Needed { removed, .. } => {
                    self.removals.remove(removed);
                    self.needed.insert(removed.clone())
                }
            };
        }
        self.drop_needless_changes();
        changed
    }

    /// Applies `remedy` to the upgrades behind the targets `responsible` for a
    /// problem, and says whether anything changed.
    fn act(
        &mut self,
        responsible: &BTreeSet<String>,
        remedy: impl FnOnce(&Self, &BTreeSet<String>) -> Remedy,
    ) -> bool {
        let causes = self.causes(responsible);
        if causes.is_empty() {
            // A consequence of another problem, or of one already acted on.
            return false;
        }
        match remedy(self, &causes) {
            Remedy::Add { package, need } => match self.additions.entry(package) {
                Entry::Occupied(mut added) => {
                    added.get_mut().added_for.extend(causes);
                    false
                }
                Entry::Vacant(slot) => {
                    slot.insert(Addition {
                        need,
                        added_for: causes,
                    });
                    true
                }
            },
            Remedy::Remove { removal, kept_for } => {
                match self.removals.entry(removal.name.clone()) {
                    Entry::Occupied(mut removing) => {
                        removing.get_mut().removed_for.extend(causes);
                        false
                    }
                    Entry::Vacant(slot) => {
                        slot.insert(Removing {
                            removal,
                            kept_for,
                            removed_for: causes,
                            chosen: false,
                        });
                        true
                    }
                }
            }
            Remedy::Hold(reason) => {
                for cause in causes {
                    self.holds.insert(cause, reason.clone());
                }
                true
            }
        }
    }

    /// The pending upgrades behind the targets an attempt blamed, leaving
    /// out those that already wait.
    fn causes(&self, responsible: &BTreeSet<String>) -> BTreeSet<String> {
        responsible
            .iter()
            .flat_map(|target| match self.additions.get(target) {
                Some(addition) => addition.added_for.clone(),
                None => BTreeSet::from([target.clone()]),
            })
            .filter(|upgrade| !self.holds.contains_key(upgrade))
            .collect()
    }

    /// What to do about `with`, which conflicts with `package`: remove it,
    /// when it is installed and may be, or hold the `causes`, the upgrades
    /// `package` comes with. It stays when its own upgrade is the cause, or
    /// when something needs its new build; and when it waits itself, as it
    /// may no longer conflict once it upgrades; and when the computer needs it
    /// and `package` is not the same to it.
    fn clear_the_way(
        &self,
        package: &str,
        with: &str,
        causes: &BTreeSet<String>,
        manager: &impl PackageManager,
        computer_needs: Option<&BTreeSet<String>>,
    ) -> Remedy {
        let stays = causes.contains(with)
            || self.additions.contains_key(with)
            || self.needed.contains(with)
            || self
                .holds
                .get(with)
                .is_some_and(|reason| *reason != HoldReason::Ignored);
        let Some(standing) = manager.standing(with).filter(|_| !stays) else {
            return Remedy::Hold(HoldReason::Conflict {
                package: package.to_owned(),
                with: with.to_owned(),
            });
        };
        if !computer_needs.is_none_or(|needs| is_the_same(package, needs, manager)) {
            return Remedy::Hold(HoldReason::ComputerNeeds {
                package: package.to_owned(),
                with: with.to_owned(),
            });
        }
        Remedy::Remove {
            removal: Removal {
                name: with.to_owned(),
                version: standing.version,
                because: InTheWay::Conflict {
                    with: package.to_owned(),
                },
            },
            kept_for: standing.kept_for,
        }
    }

    /// What to do about a dependency left unmet: add what satisfies it, or
    /// hold the upgrade behind it; but when nothing satisfies it any more,
    /// remove what needs it if that is itself obsolete, among those
    /// `delisted`.
    fn satisfy_or_remove(
        &self,
        need: &Need,
        manager: &impl PackageManager,
        delisted: &BTreeSet<String>,
        computer_needs: bool,
    ) -> Remedy {
        let reason = match self.satisfy(need, manager) {
            Ok(package) => {
                return Remedy::Add {
                    package,
                    need: need.clone(),
                };
            }
            Err(reason) => reason,
        };
        let name = &need.needed_by;
        let obsolete = matches!(reason, HoldReason::MissingDependency(_))
            && delisted.contains(name)
            && !self.needed.contains(name)
            && !computer_needs;
        match manager.standing(name).filter(|_| obsolete) {
            Some(standing) => Remedy::Remove {
                removal: Removal {
                    name: name.clone(),
                    version: standing.version,
                    because: InTheWay::Obsolete {
                        dependency: need.dependency.clone(),
                    },
                },
                kept_for: standing.kept_for,
            },
            None => Remedy::Hold(reason),
        }
    }

    /// The package to add for a dependency, or why the upgrade that needs it
    /// has to wait.
    fn satisfy(&self, need: &Need, manager: &impl PackageManager) -> Result<String, HoldReason> {
        let Satisfiers { exact, providers } = manager.satisfiers(&need.dependency);
        // An upgrade already in the attempt cannot be added. That one of its
        // copies satisfies the dependency means a repository later in
        // pacman's order lags with an older build, which is not installed.
        let (exact, providers): (Option<String>, Vec<String>) = {
            let addable =
                |name: &String| !self.pending.contains(name) || self.holds.contains_key(name);
            (
                exact.filter(addable),
                providers.into_iter().filter(addable).collect(),
            )
        };
        let waits = |name: &String| self.holds.contains_key(name) || manager.ignores(name);
        if let Some(exact) = exact.as_ref().filter(|name| !waits(name)) {
            return Ok(exact.clone());
        }
        let (held, mut available): (Vec<_>, Vec<_>) = exact
            .into_iter()
            .chain(providers)
            .partition(|name| waits(name));
        if let Some(chosen) = available.iter().find(|name| self.providers.contains(*name)) {
            return Ok(chosen.clone());
        }
        let reason = match available.len() {
            1 => return Ok(available.remove(0)),
            0 if held.is_empty() => HoldReason::MissingDependency(need.clone()),
            0 => HoldReason::HeldDependency {
                need: need.clone(),
                held,
            },
            _ => HoldReason::AmbiguousDependency {
                need: need.clone(),
                providers: available,
            },
        };
        Err(reason)
    }

    /// The archived builds that install, each with why the build offered in
    /// its place waits.
    fn archived(&self, replacements: Vec<Replacement>) -> Vec<ArchivedEntry> {
        replacements
            .into_iter()
            .map(
                |Replacement {
                     build, fits, with, ..
                 }| ArchivedEntry {
                    offered_waits: self.holds.get(&build.name).cloned(),
                    build,
                    fits,
                    with,
                    downloaded: false,
                },
            )
            .collect()
    }

    /// Each pending upgrade with what was decided for it, and the packages
    /// that come in with them.
    fn into_entries(
        mut self,
        offers: &[Offer],
        installs: Vec<PendingUpgrade>,
    ) -> Result<Vec<PlanEntry>, Error> {
        let mut installs: BTreeMap<String, PendingUpgrade> = installs
            .into_iter()
            .map(|install| (install.name.clone(), install))
            .collect();
        let mut entries = Vec::with_capacity(offers.len() + installs.len());
        for upgrade in offers.iter().map(|offer| offer.package.clone()) {
            if self.removals.contains_key(&upgrade.name) {
                continue;
            }
            let entry = if let Some(reason) = self.holds.remove(&upgrade.name) {
                PlanEntry {
                    package: upgrade,
                    status: Status::Hold { reason },
                    picking: Picking::default(),
                }
            } else {
                let install = installs
                    .remove(&upgrade.name)
                    .ok_or(Error::Unaccounted(upgrade.name))?;
                PlanEntry {
                    package: install,
                    status: Status::Install,
                    picking: Picking::default(),
                }
            };
            entries.push(entry);
        }
        entries.extend(installs.into_values().map(|package| PlanEntry {
            package,
            status: Status::Install,
            picking: Picking::default(),
        }));
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Attempt, MAX_ATTEMPTS, Offer, PackageManager, Pending, Problem, Relations, Replacement,
        Satisfiers, Standing,
    };
    use crate::Error;
    use crate::plan::{ArchivedBuild, Change, Need, PendingUpgrade, Plan};
    use crate::rules::Rules;
    use crate::sources::{
        Archive, Aur, AurPackage, Downloaded, Flaws, Hardware, Issue, KnownFlaws, KnownReports,
        News, NewsItem, PackageChange, PciDevice, Release, Releases, Report, Reports, Sources,
        Tracker, Unavailable,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;
    use std::time::SystemTime;

    struct Silent;

    impl Tracker for Silent {
        fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
            Ok(Vec::new())
        }
    }

    impl Reports for Silent {
        fn known_reports(&mut self) -> KnownReports {
            KnownReports::default()
        }

        fn changes_since(&mut self, _: &Report) -> Result<Vec<PackageChange>, Unavailable> {
            Ok(Vec::new())
        }
    }

    impl Flaws for Silent {
        fn known_flaws(&mut self) -> KnownFlaws {
            KnownFlaws::default()
        }
    }

    impl Archive for Silent {
        fn builds(&mut self, _: &str, _: &str) -> Result<Vec<ArchivedBuild>, Unavailable> {
            Ok(Vec::new())
        }

        fn relations(&mut self, _: &ArchivedBuild) -> Result<super::Relations, Unavailable> {
            Ok(super::Relations::default())
        }
    }

    impl Aur for Silent {
        fn info(&mut self, _: &[String]) -> Result<Vec<AurPackage>, Unavailable> {
            Ok(Vec::new())
        }

        fn providers(&mut self, _: &str) -> Result<Vec<AurPackage>, Unavailable> {
            Ok(Vec::new())
        }

        fn srcinfo(&mut self, base: &str) -> Result<Option<String>, Unavailable> {
            Err(Unavailable::new(base, "silent"))
        }

        fn upkeep(&mut self, _: &AurPackage, _: i64) -> crate::sources::Upkeep {
            crate::sources::Upkeep::default()
        }
    }

    impl News for Silent {
        fn items(&mut self, _: &str) -> Result<Vec<NewsItem>, Unavailable> {
            Ok(Vec::new())
        }

        fn page(&mut self, url: &str) -> Result<String, Unavailable> {
            Err(Unavailable::new(url, "silent"))
        }
    }

    impl Hardware for Silent {
        fn pci_devices(&mut self) -> Vec<PciDevice> {
            Vec::new()
        }

        fn device_list(&mut self, _: &Path) -> Option<BTreeSet<u16>> {
            None
        }

        fn may_load(&mut self, _: &[String]) -> bool {
            true
        }
    }

    impl Releases for Silent {
        fn latest(&mut self, latest: &str) -> Result<Release, Unavailable> {
            Err(Unavailable::new(latest, "silent"))
        }

        fn download(&mut self, release: &Release) -> Result<Downloaded, Unavailable> {
            Err(Unavailable::new(&release.url, "silent"))
        }

        fn keeps(&self, _: &Release) -> bool {
            false
        }
    }

    fn plan(manager: &mut impl PackageManager) -> Result<Plan, Error> {
        let sources = Sources {
            tracker: &mut Silent,
            reports: &mut Silent,
            flaws: &mut Silent,
            archive: &mut Silent,
            aur: &mut Silent,
            news: &mut Silent,
            hardware: &mut Silent,
            releases: &mut Silent,
        };
        super::plan(
            manager,
            &Rules::default(),
            sources,
            &mut super::Local::default(),
            SystemTime::UNIX_EPOCH,
        )
    }

    fn upgrade(name: &str) -> Offer {
        let package = PendingUpgrade {
            name: name.to_owned(),
            version: "2-1".to_owned(),
            repository: "extra".to_owned(),
            build_date: 0,
            download_size: 0,
            size: 0,
            change: Change::Upgrade {
                from: "1-1".to_owned(),
            },
            replaces: Vec::new(),
        };
        Offer {
            package,
            published: None,
            relations: super::Relations::default(),
            installed: None,
            kernel: false,
            modules: false,
            firmware: Vec::new(),
        }
    }

    /// Refuses every attempt for an unmet dependency.
    struct Contrary {
        /// Whether the same package would satisfy it every time.
        same_offer: bool,
        attempts: usize,
    }

    impl PackageManager for Contrary {
        fn pending(&mut self) -> Result<Pending, Error> {
            Ok(Pending {
                offers: vec![upgrade("app")],
                kept: Vec::new(),
            })
        }

        fn ignores(&self, _: &str) -> bool {
            false
        }

        fn unlock(&mut self, _: &BTreeSet<String>) -> Result<(), Error> {
            Ok(())
        }

        fn attempt(
            &mut self,
            _: &BTreeSet<String>,
            _: &BTreeMap<String, Need>,
            _: &[Replacement],
            _: &BTreeSet<String>,
            _: &BTreeSet<String>,
        ) -> Result<Attempt, Error> {
            self.attempts += 1;
            Ok(Attempt::Refused(vec![Problem::Unmet {
                need: Need {
                    dependency: "lib".to_owned(),
                    needed_by: "app".to_owned(),
                },
                responsible: BTreeSet::from(["app".to_owned()]),
            }]))
        }

        fn standing(&self, _: &str) -> Option<Standing> {
            None
        }

        fn relies_on(&self, _: &str) -> bool {
            false
        }

        fn asks_first(&self, _: &str) -> bool {
            false
        }

        fn linking(&self, _: &str) -> BTreeSet<String> {
            BTreeSet::new()
        }

        fn satisfiers(&self, _: &str) -> Satisfiers {
            let offer = if self.same_offer {
                "lib".to_owned()
            } else {
                format!("lib{}", self.attempts)
            };
            Satisfiers {
                exact: None,
                providers: vec![offer],
            }
        }

        fn description(&self, _: &str) -> Option<String> {
            None
        }

        fn relations(&self, _: &str) -> Option<(String, Relations)> {
            None
        }

        fn links(&self, _: &str) -> BTreeSet<String> {
            BTreeSet::new()
        }

        fn files(&self, _: &str) -> Vec<String> {
            Vec::new()
        }

        fn kernels(&self) -> BTreeMap<String, String> {
            BTreeMap::new()
        }

        fn libraries(&self) -> BTreeSet<String> {
            BTreeSet::new()
        }

        fn requires_signed_files(&self) -> bool {
            false
        }
    }

    #[test]
    fn stops_when_an_attempt_changes_nothing() {
        let mut manager = Contrary {
            same_offer: true,
            attempts: 0,
        };

        assert!(
            matches!(plan(&mut manager), Err(Error::Unresolved(problems)) if problems.len() == 1)
        );
        assert_eq!(manager.attempts, 2);
    }

    #[test]
    fn stops_after_a_bounded_number_of_attempts() {
        let mut manager = Contrary {
            same_offer: false,
            attempts: 0,
        };

        assert!(matches!(plan(&mut manager), Err(Error::Unresolved(_))));
        assert_eq!(manager.attempts, MAX_ATTEMPTS);
    }
}
