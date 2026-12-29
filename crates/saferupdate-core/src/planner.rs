// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Working out the plan. The rules decide first what waits. The package
//! manager then tries the full upgrade without it; when it refuses, its
//! reasons come back as data. A dependency left unmet is added when exactly
//! one package satisfies it, and otherwise the upgrade that brought the
//! problem in waits, with the reason. That repeats until the package manager
//! accepts what is left.
//!
//! An installed package in the way of an upgrade is removed when the package
//! manager shows that nothing needs it any more, and nothing else says that
//! the machine may have a use for it. When something does, the upgrade waits
//! for a person to approve it.
//!
//! Updates to foreign packages come from the AUR, and for now GateIron's
//! own from their releases. What they need from the repositories is added
//! to the upgrade the same way, and what they cannot have makes them wait.
//! A library that drops a soname a foreign package needs installs only with
//! that package built again; while the build waits, so does the library.

use crate::Error;
use crate::foreign;
use crate::gateiron;
use crate::learned::Learned;
use crate::offered::FirstOffered;
use crate::plan::{
    ArchivedBuild, ArchivedEntry, ForeignEntry, ForeignUpdate, HoldReason, InTheWay, KeptFor, Need,
    PendingUpgrade, Plan, PlanEntry, Rebuild, Removal, Status, WouldRemove,
};
use crate::record::Held;
use crate::rules::{self, Decisions, Graph, Rules};
use crate::sources::{Maintainers, NewsItem, Sources};
use alpm::{Dep, Depend, Version};
use alpm_utils::depends::satisfies_dep;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// What the planner asks of the package manager, so that planning can run on
/// the machine's databases or on recorded ones.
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

    /// Tries a full upgrade that holds back `held` and installs `added`
    /// with it, each added package for the dependency it satisfies, and
    /// `archived` in place of the builds installed, taking `assumed` as
    /// installed, and that removes `removed`.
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

    /// The repository packages that satisfy a dependency.
    fn satisfiers(&self, dependency: &str) -> Satisfiers;

    /// The sonames the programs and libraries an installed package has
    /// need, as they name them: `libicuuc.so.76`.
    fn links(&self, package: &str) -> BTreeSet<String>;

    /// The files an installed package has, relative to the root.
    fn files(&self, package: &str) -> Vec<String>;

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
    /// Whether the build installed now installs a kernel.
    pub kernel: bool,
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
    /// Nothing the upgrade leaves installed satisfies a dependency.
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
    /// The news items acknowledged, which hold nothing.
    pub acknowledged: BTreeSet<String>,
    /// Why foreign updates cannot be built here, when they cannot.
    pub unbuildable: Option<HoldReason>,
    /// Who maintains each foreign package, which planning brings up to date.
    pub maintainers: Maintainers,
    /// Since when each release that may have to wait has been out, which
    /// planning brings up to date.
    pub first_offered: FirstOffered,
    /// What packages need and do not say, of which planning keeps what is
    /// about the builds there are now.
    pub learned: Learned,
    /// What a person approved of what waited for that, as it was
    /// shown to them.
    pub approved: Vec<Held>,
}

impl Local {
    /// Whether a person approved `name` at `version` while it waited for
    /// `reason`. An approval holds only for what was shown: should the AUR
    /// have changed since, such as by changing hands again, it is asked
    /// afresh.
    #[must_use]
    pub fn approves(&self, name: &str, version: &str, reason: &HoldReason) -> bool {
        self.approved
            .iter()
            .any(|held| held.name == name && held.version == version && held.reason == *reason)
    }
}

/// The most attempts before planning gives up. Every refused attempt holds
/// or adds at least one package, so this is reached only if the package
/// manager contradicts itself.
const MAX_ATTEMPTS: usize = 100;

/// Works out what a full upgrade would install, and what waits, as of
/// `created`: by `rules`, which read `sources`, and by what the package
/// manager accepts, with the updates to foreign packages, and what `local`
/// settles.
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
    let foreign::Found {
        mut updates,
        mut barred,
        mut held,
        mut warnings,
        delisted,
    } = foreign::updates(&pending, manager, rules, sources.aur, local, now);
    // Temporary, with the rules' [gateiron].
    let released = gateiron::updates(&pending, manager, rules, sources.releases);
    updates.extend(released.updates);
    barred.extend(released.barred);
    warnings.extend(released.warnings);
    let (news, unread) = unread_news(rules, &mut sources, now, local, &pending, &updates);
    warnings.extend(unread);
    local.learned.apply(&mut pending, &mut updates);
    let Pending { offers, kept } = pending;
    let graph = Graph::new(&offers, &kept);
    // A soname a rebuilt package declares is taken as installed while the
    // library that drops it installs, as the rebuild comes after.
    let mut assumed: BTreeSet<String> = updates
        .iter()
        .filter_map(|update| update.rebuild.as_ref()?.declared_soname())
        .map(str::to_owned)
        .collect();
    rules.note_offers(&graph, &mut local.first_offered, now);
    let mut decide = |held: &BTreeMap<String, HoldReason>| {
        rules.decide(&graph, &mut sources, &local.first_offered, now, held, &news)
    };
    let mut decisions = decide(&held);
    let resolve = |manager: &_, decisions: &Decisions| {
        let mut resolution = Resolution::new(&offers, manager, decisions.holds.clone());
        resolution.provide_for(&updates, &barred, &graph, manager);
        resolution.keep_what_these_need(&graph, &updates, &decisions.archived);
        resolution
    };
    let mut resolution = resolve(manager, &decisions);
    let mut refused = None;
    for _ in 0..MAX_ATTEMPTS {
        let attempt = manager.attempt(
            &resolution.held(),
            &resolution.added(),
            &decisions.archived,
            &assumed,
            &resolution.removed(),
        )?;
        match attempt {
            Attempt::Accepted(installs) => {
                if resolution.hold_for_approval(local) {
                    continue;
                }
                let unmet = resolution.unmet(&local.learned, &offers, &kept, &installs);
                let foreign = rules::foreign(&graph, &resolution.holds, updates.clone(), &news);
                let unbuilt = unbuilt(&foreign, &resolution.holds);
                if unmet.is_empty() && unbuilt.is_none() && !resolution.may_unfit(&decisions) {
                    // What only a foreign update that waits needed is not
                    // added.
                    if resolution.hold_foreign(&foreign) {
                        continue;
                    }
                    let foreign = without_needless_rebuilds(foreign, &resolution.holds);
                    let archived = resolution.archived(decisions.archived);
                    let removals = resolution.removals();
                    let packages = resolution.into_entries(&offers, installs)?;
                    let mut plan = Plan::new(packages, archived, removals, foreign, news, created);
                    for warning in warnings.into_iter().chain(decisions.warnings) {
                        plan.warn(warning);
                    }
                    return Ok(plan);
                }
                held.clone_from(&resolution.holds);
                held.extend(unmet);
                if let Some((library, soname, waits_for)) = unbuilt {
                    assumed.remove(soname);
                    held.insert(
                        library.to_owned(),
                        HoldReason::NeededByHeld {
                            waits_for: waits_for.to_owned(),
                            dependency: soname.to_owned(),
                        },
                    );
                }
            }
            Attempt::Refused(problems) => {
                let changed = resolution.resolve(&problems, manager, &delisted);
                refused = Some(problems);
                if changed {
                    continue;
                }
                if !resolution.may_unfit(&decisions) {
                    break;
                }
                held.clone_from(&resolution.holds);
            }
        }
        // More waits than the rules decided on.
        decisions = decide(&held);
        resolution = resolve(manager, &decisions);
    }
    Err(refused.map_or(Error::Unsettled(MAX_ATTEMPTS), Error::Unresolved))
}

/// A library that installs and drops a soname of its own, the soname, and the
/// foreign package that needs it and cannot be built again.
fn unbuilt<'e>(
    foreign: &'e [ForeignEntry],
    holds: &BTreeMap<String, HoldReason>,
) -> Option<(&'e str, &'e str, &'e str)> {
    foreign.iter().find_map(|entry| {
        let (Status::Hold { .. }, Some(rebuild)) = (&entry.status, &entry.update.rebuild) else {
            return None;
        };
        match rebuild {
            Rebuild::Dropped {
                library, soname, ..
            } if !holds.contains_key(library) => Some((
                library.as_str(),
                soname.as_str(),
                entry.update.name.as_str(),
            )),
            _ => None,
        }
    })
}

/// The news that asks for manual steps with an update, read only when there
/// is one: the items unread, and a warning if the news could not be read.
fn unread_news(
    rules: &Rules,
    sources: &mut Sources<'_>,
    now: i64,
    local: &Local,
    pending: &Pending,
    updates: &[ForeignUpdate],
) -> (Vec<NewsItem>, Vec<String>) {
    if pending.offers.is_empty() && updates.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let packages: BTreeSet<&str> = pending
        .offers
        .iter()
        .map(|offer| offer.package.name.as_str())
        .chain(pending.kept.iter().map(|kept| kept.name.as_str()))
        .collect();
    rules.unread_news(sources.news, now, &local.acknowledged, &packages)
}

/// The foreign updates without the builds again for libraries that wait:
/// one the AUR has newer stays as an update.
fn without_needless_rebuilds(
    entries: Vec<ForeignEntry>,
    holds: &BTreeMap<String, HoldReason>,
) -> Vec<ForeignEntry> {
    entries
        .into_iter()
        .filter_map(|mut entry| {
            let library_waits = entry
                .update
                .rebuild
                .as_ref()
                .and_then(Rebuild::built_for)
                .is_some_and(|package| holds.contains_key(package));
            if library_waits {
                entry.update.rebuild = None;
                let newer = entry.update.installed().is_some_and(|from| {
                    alpm::vercmp(entry.update.version.as_str(), from) == std::cmp::Ordering::Greater
                });
                return newer.then_some(entry);
            }
            Some(entry)
        })
        .collect()
}

/// A package added to the upgrade to satisfy a dependency.
struct Addition {
    need: Need,
    /// The pending upgrades it was added for, which wait if it cannot come.
    added_for: BTreeSet<String>,
}

/// An installed package to remove, in the way of upgrades.
struct Removing {
    removal: Removal,
    /// Why it goes only with a person's approval, if it does.
    kept_for: Option<KeptFor>,
    /// The upgrades it is in the way of.
    removed_for: BTreeSet<String>,
}

/// What to do about a problem.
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

/// What has been decided so far: what waits, what is added, and what is
/// removed.
struct Resolution {
    /// Every package the upgrade offers.
    pending: BTreeSet<String>,
    /// The version of each package the upgrade offers, and of each foreign
    /// update.
    versions: BTreeMap<String, String>,
    holds: BTreeMap<String, HoldReason>,
    additions: BTreeMap<String, Addition>,
    removals: BTreeMap<String, Removing>,
    /// The installed packages found needed, which stay.
    needed: BTreeSet<String>,
}

impl Resolution {
    /// Starts from what the rules hold, and what pacman's configuration
    /// ignores, which stands over any rule.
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
        for offer in offers
            .iter()
            .filter(|offer| manager.ignores(&offer.package.name))
        {
            holds.insert(offer.package.name.clone(), HoldReason::Ignored);
        }
        Self {
            pending,
            versions,
            holds,
            additions: BTreeMap::new(),
            removals: BTreeMap::new(),
            needed: BTreeSet::new(),
        }
    }

    /// Has every installed package stay that the foreign `updates` or the
    /// `archived` builds need, as the package manager, which is not told
    /// what those need, cannot say so; and the packages `updates` are of.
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

    /// Whether the package manager has held more than the rules `decided`,
    /// with archived builds to install, which fit what the rules held: one
    /// may need what waits now, or something that waits now may need the
    /// build it replaces.
    fn may_unfit(&self, decided: &Decisions) -> bool {
        !decided.archived.is_empty() && self.holds.len() > decided.holds.len()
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

    /// Takes the foreign updates that wait among the holds, and says
    /// whether that leaves out anything added.
    fn hold_foreign(&mut self, entries: &[ForeignEntry]) -> bool {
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
        let installs =
            |upgrade: &String| !self.holds.contains_key(upgrade) && !removed.contains(upgrade);
        self.additions
            .retain(|_, addition| addition.added_for.iter().any(installs));
        self.removals
            .retain(|_, removing| removing.removed_for.iter().any(installs));
    }

    /// Holds each upgrade that would remove a package only a person can
    /// approve removing, unless `local` has their approval of all that it
    /// removes, and says whether there was one. Asked only once the package
    /// manager has accepted the removals, so that what is offered can be
    /// done.
    fn hold_for_approval(&mut self, local: &Local) -> bool {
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
                let dependency = Depend::new(need);
                if has(&after, &dependency) {
                    continue;
                }
                let name = dependency.name();
                let offered = self.versions.get(name).is_some_and(|version| {
                    self.holds.contains_key(name)
                        && satisfies_dep(&dependency, name, Version::new(version.as_str()))
                });
                let reason = if offered {
                    HoldReason::DependsOnHeld {
                        waits_for: name.to_owned(),
                        dependency: need.to_owned(),
                    }
                } else {
                    HoldReason::MissingDependency(Need {
                        dependency: need.to_owned(),
                        needed_by: install.name.clone(),
                    })
                };
                let causes = self.causes(&BTreeSet::from([install.name.clone()]));
                unmet.extend(causes.into_iter().map(|cause| (cause, reason.clone())));
            }
        }
        for name in self.holds.keys() {
            let Some(version) = now.get(name.as_str()) else {
                continue;
            };
            for need in learned.of(name, version) {
                let dependency = Depend::new(need);
                if self.pending.contains(dependency.name())
                    && has(&now, &dependency)
                    && !has(&after, &dependency)
                {
                    let reason = HoldReason::NeededByHeld {
                        waits_for: name.clone(),
                        dependency: need.to_owned(),
                    };
                    unmet.insert(dependency.name().to_owned(), reason);
                }
            }
        }
        unmet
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
    ) -> bool {
        let mut changed = false;
        for problem in problems {
            changed |= match problem {
                Problem::Unmet { need, responsible } => self.act(responsible, |resolution, _| {
                    resolution.satisfy_or_remove(need, manager, delisted)
                }),
                Problem::Conflict {
                    package,
                    with,
                    responsible,
                } => self.act(responsible, |resolution, causes| {
                    resolution.clear_the_way(package, with, causes, manager)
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

    /// Applies what `remedy` finds for the upgrades behind the targets
    /// `responsible` for a problem, and says whether anything changed.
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
    /// may no longer conflict once it upgrades.
    fn clear_the_way(
        &self,
        package: &str,
        with: &str,
        causes: &BTreeSet<String>,
        manager: &impl PackageManager,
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
            && !self.needed.contains(name);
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
            .map(|Replacement { build, fits, .. }| ArchivedEntry {
                offered_waits: self.holds.get(&build.name).cloned(),
                build,
                fits,
            })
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
                }
            } else {
                let install = installs
                    .remove(&upgrade.name)
                    .ok_or(Error::Unaccounted(upgrade.name))?;
                PlanEntry {
                    package: install,
                    status: Status::Install,
                }
            };
            entries.push(entry);
        }
        entries.extend(installs.into_values().map(|package| PlanEntry {
            package,
            status: Status::Install,
        }));
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Attempt, MAX_ATTEMPTS, Offer, PackageManager, Pending, Problem, Replacement, Satisfiers,
        Standing,
    };
    use crate::Error;
    use crate::plan::{ArchivedBuild, Change, Need, PendingUpgrade, Plan};
    use crate::rules::Rules;
    use crate::sources::{
        Archive, Aur, AurPackage, Downloaded, Hardware, Issue, News, NewsItem, PciDevice, Release,
        Releases, Sources, Tracker, Unavailable,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;
    use std::time::SystemTime;

    /// Sources with nothing to say.
    struct Silent;

    impl Tracker for Silent {
        fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
            Ok(Vec::new())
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
    }

    impl Releases for Silent {
        fn latest(&mut self, latest: &str) -> Result<Release, Unavailable> {
            Err(Unavailable::new(latest, "silent"))
        }

        fn download(&mut self, release: &Release) -> Result<Downloaded, Unavailable> {
            Err(Unavailable::new(&release.url, "silent"))
        }
    }

    fn plan(manager: &mut impl PackageManager) -> Result<Plan, Error> {
        let sources = Sources {
            tracker: &mut Silent,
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
        }
    }

    /// Refuses every attempt for an unmet dependency that a new package
    /// would satisfy each time, as a package manager that contradicts
    /// itself might.
    struct Contrary {
        /// Whether the package offered is the same every time.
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

        fn links(&self, _: &str) -> BTreeSet<String> {
            BTreeSet::new()
        }

        fn files(&self, _: &str) -> Vec<String> {
            Vec::new()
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
