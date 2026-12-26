// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Working out the plan. The rules decide first what waits. The package
//! manager then tries the full upgrade without it; when it refuses, its
//! reasons come back as data. A dependency left unmet is added when exactly
//! one package satisfies it, and otherwise the upgrade that brought the
//! problem in waits, with the reason. That repeats until the package manager
//! accepts what is left.
//!
//! Updates to foreign packages come from the AUR, and for now GateIron's
//! own from their releases. What they need from the repositories is added
//! to the upgrade the same way, and what they cannot have makes them wait.
//! A library that drops a soname a foreign package needs installs only with
//! that package built again; while the build waits, so does the library.

use crate::Error;
use crate::foreign;
use crate::gateiron;
use crate::offered::FirstOffered;
use crate::plan::{
    ArchivedBuild, ArchivedEntry, ForeignEntry, ForeignUpdate, HoldReason, Need, PendingUpgrade,
    Plan, PlanEntry, Rebuild, Status,
};
use crate::record::Held;
use crate::rules::{self, Decisions, Graph, Rules};
use crate::sources::{Maintainers, NewsItem, Sources};
use alpm::{Dep, Depend};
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
    /// installed.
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
    ) -> Result<Attempt, Error>;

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
        /// The package it conflicts with.
        with: String,
        /// The targets of the attempt that brought the problem in.
        responsible: BTreeSet<String>,
    },
}

impl Problem {
    /// The targets of the attempt, pending upgrades or added packages, that
    /// brought the problem in.
    #[must_use]
    pub fn responsible(&self) -> &BTreeSet<String> {
        match self {
            Self::Unmet { responsible, .. } | Self::Conflict { responsible, .. } => responsible,
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unmet { need, .. } => write!(f, "{need}"),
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
    /// When this machine was first offered each series the release rule
    /// watches, which planning brings up to date.
    pub first_offered: FirstOffered,
    /// What a person approved of what waited to be trusted, as it was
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
    let pending = manager.pending()?;
    let now = created
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs().try_into().unwrap_or(i64::MAX));
    let foreign::Found {
        mut updates,
        mut barred,
        mut held,
        mut warnings,
    } = foreign::updates(&pending, manager, rules, sources.aur, local, now);
    // Temporary, with the rules' [gateiron].
    let released = gateiron::updates(&pending, manager, rules, sources.releases);
    updates.extend(released.updates);
    barred.extend(released.barred);
    warnings.extend(released.warnings);
    let (news, unread) = unread_news(rules, &mut sources, now, local, &pending, &updates);
    warnings.extend(unread);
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
    let mut resolution = Resolution::new(&offers, manager, decisions.holds.clone());
    resolution.provide_for(&updates, &barred, &graph, manager);
    let mut refused = None;
    for _ in 0..MAX_ATTEMPTS {
        let attempt = manager.attempt(
            &resolution.held(),
            &resolution.added(),
            &decisions.archived,
            &assumed,
        )?;
        match attempt {
            Attempt::Accepted(installs) => {
                let foreign = rules::foreign(&graph, &resolution.holds, updates.clone(), &news);
                let unbuilt = unbuilt(&foreign, &resolution.holds);
                if unbuilt.is_none() && !resolution.may_unfit(&decisions) {
                    // What only a foreign update that waits needed is not
                    // added.
                    if resolution.hold_foreign(&foreign) {
                        continue;
                    }
                    let foreign = without_needless_rebuilds(foreign, &resolution.holds);
                    let archived = decisions
                        .archived
                        .into_iter()
                        .map(|Replacement { build, fits, .. }| ArchivedEntry {
                            offered_waits: resolution.holds.get(&build.name).cloned(),
                            build,
                            fits,
                        })
                        .collect();
                    let pending = offers.iter().map(|offer| offer.package.clone()).collect();
                    let packages = resolution.into_entries(pending, installs)?;
                    let mut plan = Plan::new(packages, archived, foreign, news, created);
                    for warning in warnings.into_iter().chain(decisions.warnings) {
                        plan.warn(warning);
                    }
                    return Ok(plan);
                }
                held.clone_from(&resolution.holds);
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
                let changed = resolution.resolve(&problems, manager);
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
        resolution = Resolution::new(&offers, manager, decisions.holds.clone());
        resolution.provide_for(&updates, &barred, &graph, manager);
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

/// What to do about a problem.
enum Remedy {
    /// Add a package for a dependency.
    Add { package: String, need: Need },
    /// Hold back the upgrades responsible.
    Hold(HoldReason),
}

/// What has been decided so far: what waits, and what is added.
struct Resolution {
    /// Every package the upgrade offers.
    pending: BTreeSet<String>,
    holds: BTreeMap<String, HoldReason>,
    additions: BTreeMap<String, Addition>,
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
        for offer in offers
            .iter()
            .filter(|offer| manager.ignores(&offer.package.name))
        {
            holds.insert(offer.package.name.clone(), HoldReason::Ignored);
        }
        Self {
            pending,
            holds,
            additions: BTreeMap::new(),
        }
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
                    Remedy::Add { package, need } => {
                        self.additions
                            .entry(package)
                            .or_insert_with(|| Addition {
                                need,
                                added_for: BTreeSet::new(),
                            })
                            .added_for
                            .insert(update.name.clone());
                    }
                    Remedy::Hold(reason) => {
                        self.holds.insert(update.name.clone(), reason);
                        break;
                    }
                }
            }
        }
        self.drop_needless_additions();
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
        self.drop_needless_additions();
        self.additions.len() < added
    }

    /// Leaves out what was added only for what waits.
    fn drop_needless_additions(&mut self) {
        self.additions.retain(|_, addition| {
            addition
                .added_for
                .iter()
                .any(|upgrade| !self.holds.contains_key(upgrade))
        });
    }

    fn added(&self) -> BTreeMap<String, Need> {
        self.additions
            .iter()
            .map(|(name, addition)| (name.clone(), addition.need.clone()))
            .collect()
    }

    /// Acts on each problem, and says whether anything changed.
    fn resolve(&mut self, problems: &[Problem], manager: &impl PackageManager) -> bool {
        let mut changed = false;
        for problem in problems {
            let causes = self.causes(problem.responsible());
            if causes.is_empty() {
                // A consequence of another problem, or of one already acted on.
                continue;
            }
            let remedy = match problem {
                Problem::Unmet { need, .. } => self.satisfy(need, manager),
                Problem::Conflict { package, with, .. } => Remedy::Hold(HoldReason::Conflict {
                    package: package.clone(),
                    with: with.clone(),
                }),
            };
            match remedy {
                Remedy::Add { package, need } => match self.additions.entry(package) {
                    Entry::Occupied(mut added) => added.get_mut().added_for.extend(causes),
                    Entry::Vacant(slot) => {
                        slot.insert(Addition {
                            need,
                            added_for: causes,
                        });
                        changed = true;
                    }
                },
                Remedy::Hold(reason) => {
                    for cause in causes {
                        self.holds.insert(cause, reason.clone());
                    }
                    changed = true;
                }
            }
        }
        self.drop_needless_additions();
        changed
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

    /// The package to add for a dependency, or why the upgrade that needs it
    /// has to wait.
    fn satisfy(&self, need: &Need, manager: &impl PackageManager) -> Remedy {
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
        let add = |package: String| Remedy::Add {
            package,
            need: need.clone(),
        };
        if let Some(exact) = exact.as_ref().filter(|name| !waits(name)) {
            return add(exact.clone());
        }
        let (held, mut available): (Vec<_>, Vec<_>) = exact
            .into_iter()
            .chain(providers)
            .partition(|name| waits(name));
        let reason = match available.len() {
            1 => return add(available.remove(0)),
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
        Remedy::Hold(reason)
    }

    /// Each pending upgrade with what was decided for it, and the packages
    /// that come in with them.
    fn into_entries(
        mut self,
        pending: Vec<PendingUpgrade>,
        installs: Vec<PendingUpgrade>,
    ) -> Result<Vec<PlanEntry>, Error> {
        let mut installs: BTreeMap<String, PendingUpgrade> = installs
            .into_iter()
            .map(|install| (install.name.clone(), install))
            .collect();
        let mut entries = Vec::with_capacity(pending.len() + installs.len());
        for upgrade in pending {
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
    };
    use crate::Error;
    use crate::plan::{ArchivedBuild, Change, Need, PendingUpgrade, Plan};
    use crate::rules::Rules;
    use crate::sources::{
        Archive, Aur, AurPackage, Downloaded, Hardware, History, Issue, News, NewsItem, PciDevice,
        Published, Release, Releases, Sources, Tracker, Unavailable,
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

    impl History for Silent {
        fn published(&mut self, _: &str) -> Result<Vec<Published>, Unavailable> {
            Ok(Vec::new())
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
            history: &mut Silent,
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
