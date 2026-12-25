// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Working out the plan. The rules decide first what waits. The package
//! manager then tries the full upgrade without it; when it refuses, its
//! reasons come back as data. A dependency left unmet is added when exactly
//! one package satisfies it, and otherwise the upgrade that brought the
//! problem in waits, with the reason. That repeats until the package manager
//! accepts what is left.

use crate::Error;
use crate::plan::{
    ArchivedBuild, ArchivedEntry, ForeignUpdate, HoldReason, Need, PendingUpgrade, Plan, PlanEntry,
    Status,
};
use crate::rules::{self, Graph, Rules};
use crate::sources::Sources;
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
    /// `archived` in place of the builds installed.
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
    ) -> Result<Attempt, Error>;

    /// The repository packages that satisfy a dependency.
    fn satisfiers(&self, dependency: &str) -> Satisfiers;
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

/// The most attempts before planning gives up. Every refused attempt holds
/// or adds at least one package, so this is reached only if the package
/// manager contradicts itself.
const MAX_ATTEMPTS: usize = 100;

/// Works out what a full upgrade would install, and what waits, as of
/// `created`: by `rules`, which read `sources`, and by what the package
/// manager accepts. `foreign` are the updates to packages no repository
/// offers, which the rules judge with the rest.
///
/// # Errors
///
/// When the package manager fails, or keeps refusing the upgrade for a
/// reason that nothing here can resolve.
pub fn plan(
    manager: &mut impl PackageManager,
    rules: &Rules,
    mut sources: Sources<'_>,
    foreign: Vec<ForeignUpdate>,
    created: SystemTime,
) -> Result<Plan, Error> {
    let Pending { offers, kept } = manager.pending()?;
    let now = created
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs().try_into().unwrap_or(i64::MAX));
    let graph = Graph::new(&offers, &kept);
    let mut decisions = rules.decide(&graph, &mut sources, now, &BTreeMap::new());
    let mut resolution = Resolution::new(&offers, manager, decisions.holds.clone());
    let mut refused = None;
    for _ in 0..MAX_ATTEMPTS {
        match manager.attempt(&resolution.held(), &resolution.added(), &decisions.archived)? {
            Attempt::Accepted(installs) => {
                // The archived builds fit what the rules held, and the package
                // manager has held more, perhaps something one of them needs.
                if !decisions.archived.is_empty() && resolution.holds.len() > decisions.holds.len()
                {
                    decisions = rules.decide(&graph, &mut sources, now, &resolution.holds);
                    resolution = Resolution::new(&offers, manager, decisions.holds.clone());
                    refused = None;
                    continue;
                }
                let foreign = rules::foreign(&graph, &resolution.holds, foreign);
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
                return Ok(Plan::new(packages, archived, foreign, created));
            }
            Attempt::Refused(problems) => {
                let changed = resolution.resolve(&problems, manager);
                refused = Some(problems);
                if !changed {
                    break;
                }
            }
        }
    }
    Err(refused.map_or(Error::Unsettled(MAX_ATTEMPTS), Error::Unresolved))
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

    fn held(&self) -> BTreeSet<String> {
        self.holds.keys().cloned().collect()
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
        self.additions.retain(|_, addition| {
            addition
                .added_for
                .iter()
                .any(|upgrade| !self.holds.contains_key(upgrade))
        });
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
    use crate::sources::{Archive, History, Issue, Published, Sources, Tracker, Unavailable};
    use std::collections::{BTreeMap, BTreeSet};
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

    fn plan(manager: &mut impl PackageManager) -> Result<Plan, Error> {
        let sources = Sources {
            tracker: &mut Silent,
            archive: &mut Silent,
            history: &mut Silent,
        };
        super::plan(
            manager,
            &Rules::default(),
            sources,
            Vec::new(),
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
