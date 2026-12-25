// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Working out the plan. The package manager tries the full upgrade; when it
//! refuses, its reasons come back as data. A dependency left unmet is added
//! when exactly one package satisfies it, and otherwise the upgrade that
//! brought the problem in waits, with the reason. That repeats until the
//! package manager accepts what is left.

use crate::Error;
use crate::plan::{HoldReason, Need, PendingUpgrade, Plan, PlanEntry, Status};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::SystemTime;

/// What the planner asks of the package manager, so that planning can run on
/// the machine's databases or on recorded ones.
pub trait PackageManager {
    /// Every package a full upgrade would install as its own target, with
    /// nothing held back.
    ///
    /// # Errors
    ///
    /// When the package manager cannot start a transaction.
    fn pending(&mut self) -> Result<Vec<PendingUpgrade>, Error>;

    /// Whether the package manager's own configuration holds this package
    /// back.
    fn ignores(&self, package: &str) -> bool;

    /// Tries a full upgrade that holds back `held` and installs `added`
    /// with it, each added package for the dependency it satisfies.
    ///
    /// # Errors
    ///
    /// When the package manager fails for any reason other than refusing
    /// the upgrade.
    fn attempt(
        &mut self,
        held: &BTreeSet<String>,
        added: &BTreeMap<String, Need>,
    ) -> Result<Attempt, Error>;

    /// The repository packages that satisfy a dependency.
    fn satisfiers(&self, dependency: &str) -> Satisfiers;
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
/// `created`.
///
/// # Errors
///
/// When the package manager fails, or keeps refusing the upgrade for a
/// reason that nothing here can resolve.
pub fn plan(manager: &mut impl PackageManager, created: SystemTime) -> Result<Plan, Error> {
    let pending = manager.pending()?;
    let mut resolution = Resolution::new(&pending, manager);
    let mut problems = Vec::new();
    for _ in 0..MAX_ATTEMPTS {
        match manager.attempt(&resolution.held(), &resolution.added())? {
            Attempt::Accepted(installs) => {
                return resolution.into_plan(pending, installs, created);
            }
            Attempt::Refused(refusal) => {
                problems = refusal;
                if !resolution.resolve(&problems, manager) {
                    break;
                }
            }
        }
    }
    Err(Error::Unresolved(problems))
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
    holds: BTreeMap<String, HoldReason>,
    additions: BTreeMap<String, Addition>,
}

impl Resolution {
    fn new(pending: &[PendingUpgrade], manager: &impl PackageManager) -> Self {
        let holds = pending
            .iter()
            .filter(|upgrade| manager.ignores(&upgrade.name))
            .map(|upgrade| (upgrade.name.clone(), HoldReason::Ignored))
            .collect();
        Self {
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

    /// The plan: each pending upgrade with what was decided for it, and the
    /// packages that come in with them.
    fn into_plan(
        mut self,
        pending: Vec<PendingUpgrade>,
        installs: Vec<PendingUpgrade>,
        created: SystemTime,
    ) -> Result<Plan, Error> {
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
        Ok(Plan::new(entries, created))
    }
}

#[cfg(test)]
mod tests {
    use super::{Attempt, MAX_ATTEMPTS, PackageManager, Problem, Satisfiers, plan};
    use crate::Error;
    use crate::plan::{Change, Need, PendingUpgrade};
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::SystemTime;

    fn upgrade(name: &str) -> PendingUpgrade {
        PendingUpgrade {
            name: name.to_owned(),
            version: "2-1".to_owned(),
            repository: "extra".to_owned(),
            build_date: 0,
            download_size: 0,
            change: Change::Upgrade {
                from: "1-1".to_owned(),
            },
            replaces: Vec::new(),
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
        fn pending(&mut self) -> Result<Vec<PendingUpgrade>, Error> {
            Ok(vec![upgrade("app")])
        }

        fn ignores(&self, _: &str) -> bool {
            false
        }

        fn attempt(
            &mut self,
            _: &BTreeSet<String>,
            _: &BTreeMap<String, Need>,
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
            matches!(plan(&mut manager, SystemTime::UNIX_EPOCH), Err(Error::Unresolved(problems)) if problems.len() == 1)
        );
        assert_eq!(manager.attempts, 2);
    }

    #[test]
    fn stops_after_a_bounded_number_of_attempts() {
        let mut manager = Contrary {
            same_offer: false,
            attempts: 0,
        };

        assert!(matches!(
            plan(&mut manager, SystemTime::UNIX_EPOCH),
            Err(Error::Unresolved(_))
        ));
        assert_eq!(manager.attempts, MAX_ATTEMPTS);
    }
}
