// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The walkback: the boot packages that wait take, together, the newest
//! builds that qualify and fit. A build qualifies when it has been out long
//! enough, with no report: the one offered, when only another package held
//! it back, or one newer than the one installed that was kept here while it
//! waited or is in CachyOS's archive, with every package built from the same
//! source. The builds fit when every
//! dependency on the machine holds once the upgrade is done, and the rules,
//! applied again to what still waits, hold none of those that install. An
//! NVIDIA module requires its exact driver version, so a kernel takes a
//! build whose module fits the driver installed with it. The driver's 32-bit
//! libraries require its exact version too and are built apart from it, so
//! an archived driver brings their archived build with it.
//!
//! The packages named in the rules choose first, then the kernels: the
//! driver takes its newest build that every kernel has a build to fit, and
//! each kernel the newest build that fits that driver. The combinations are
//! tried in that order of preference, and the first that fits is taken.
//! Each package has a handful of choices, as only those that qualify count.

use super::boot::BootRules;
use super::flaws::Fixes;
use super::graph::{Build, Graph, Keeps, Node};
use super::reports::OpenProblems;
use super::{Decisions, early_fix};
use crate::kept::{Kept, KeptBuild, exact_needs};
use crate::offered::{FirstOffered, replaces};
use crate::plan::{ArchivedBuild, HoldReason, Upcoming, UpcomingBuild};
use crate::planner::Replacement;
use crate::sources::{Archive, Issue};
use alpm::{Dep, DepModVer, Depend, vercmp};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A boot package that waits, first, with the packages built from the same
/// source, and what they could install, in order of preference.
struct Unit<'g> {
    members: Vec<&'g Node<'g>>,
    /// The builds it could install, the newest first. A build reported is not
    /// among them.
    candidates: Vec<Candidate>,
}

/// A build a unit could install once its wait ends.
struct Candidate {
    choice: Choice,
    version: String,
    /// When its wait ends.
    qualifies: i64,
    /// The flaw under attack it fixes, by its CVE number.
    fixes: Option<String>,
}

impl Unit<'_> {
    /// What it could install at `now`, in order of preference.
    fn choices(&self, now: i64) -> Vec<&Choice> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.qualifies <= now)
            .map(|candidate| &candidate.choice)
            .chain([&Choice::Stay])
            .collect()
    }

    /// The builds whose waits are not over at `now`, the longest out first.
    fn early(&self, now: i64) -> impl DoubleEndedIterator<Item = &Candidate> {
        let waits = move |candidate: &&Candidate| candidate.qualifies > now;
        self.candidates.iter().rev().filter(waits)
    }

    /// The builds that fix a flaw under attack: those whose waits are over at
    /// `now`, the newest first, then the others, the longest out first.
    fn fixing(&self, now: i64) -> Vec<&Choice> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.qualifies <= now)
            .chain(self.early(now))
            .filter(|candidate| candidate.fixes.is_some())
            .map(|candidate| &candidate.choice)
            .collect()
    }
}

/// What says whether a build has been out long enough, with no report.
pub(super) struct Known<'k> {
    /// The tracker's open issues.
    pub(super) issues: &'k [Issue],
    /// The problems reported to Arch and to CachyOS.
    pub(super) problems: &'k OpenProblems<'k>,
    /// The security flaws known.
    pub(super) fixes: &'k Fixes,
    /// Since when each build offered here has been out.
    pub(super) offered: &'k FirstOffered,
    /// The builds kept while they waited.
    pub(super) kept: &'k Kept,
    pub(super) now: i64,
    /// The archived builds that may install, by name and version, when a
    /// person picked them.
    pub(super) picked: Option<&'k BTreeSet<(String, String)>>,
}

/// An archived build to install in place of the one `node` offers.
#[derive(Clone)]
struct Taken<'g> {
    node: &'g Node<'g>,
    kept: ArchivedBuild,
    build: Build,
    /// What it and the builds from the same source need of the packages
    /// named in the rules.
    fits: Vec<String>,
}

/// What a unit can install.
#[derive(Clone, PartialEq, Eq)]
enum Choice {
    /// The builds offered, which wait no longer.
    Offered,
    /// Older builds, one for each member, in place of those offered.
    Archived(Vec<ArchivedBuild>),
    /// Nothing: the installed builds stay.
    Stay,
}

impl BootRules {
    /// What waits once the boot packages that wait have taken the newest
    /// builds that qualify and fit: the packages `nominated`, and what
    /// `expand` adds to them, with the archived builds that install.
    pub(super) fn walk_back(
        &self,
        graph: &Graph<'_>,
        nominated: &BTreeMap<String, HoldReason>,
        expand: impl Fn(&mut BTreeMap<String, HoldReason>, &Keeps<'_>),
        archive: &mut dyn Archive,
        known: &Known<'_>,
    ) -> Decisions {
        let mut decided = nominated.clone();
        expand(&mut decided, &Keeps::new());
        let mut builds = ArchivedBuilds {
            kept: known.kept,
            archive,
            read: HashMap::new(),
        };
        let units: Vec<Unit<'_>> = self
            .units(graph, &decided)
            .into_iter()
            .map(|members| self.unit(graph, members, &mut builds, known))
            .collect();
        let walk = Walk {
            graph,
            nominated,
            decided: &decided,
            expand: &expand,
            rules: self,
            now: known.now,
        };
        let mut decisions = walk.decide_now(&units, &mut builds);
        if known.picked.is_none() {
            let now = walk.combinations(&units, &decisions, &mut builds);
            decisions.upcoming = walk.upcoming(&units, &now, &mut builds);
            for taken in &mut decisions.archived {
                let name = &taken.build.name;
                if let Some(all) = now.iter().find(|all| all.has(name)) {
                    taken.with = all.names().filter(|other| other != name).collect();
                }
            }
        }
        decisions
    }

    /// The boot packages that wait, each with the packages built from the
    /// same source, unless one of them is ignored: the packages named first,
    /// in that order, then the kernels.
    fn units<'g>(
        &self,
        graph: &'g Graph<'g>,
        holds: &BTreeMap<String, HoldReason>,
    ) -> Vec<Vec<&'g Node<'g>>> {
        // A driver that no longer supports the machine's card waits
        // whatever its build.
        let mut leaders: Vec<&Node<'g>> = graph
            .nodes()
            .filter(|node| {
                self.starts_machine(node)
                    && holds
                        .get(node.name())
                        .is_some_and(|reason| !matches!(reason, HoldReason::UnsupportedGpu { .. }))
            })
            .collect();
        leaders.sort_by_key(|node| {
            self.packages
                .iter()
                .position(|named| named == node.name())
                .unwrap_or(usize::MAX)
        });
        let mut bases = HashSet::new();
        leaders
            .into_iter()
            .filter(|leader| bases.insert(&leader.offer().relations.base))
            .map(|leader| graph.built_together(leader))
            .filter(|members| {
                members.iter().all(|member| {
                    let reason = holds.get(member.name());
                    reason.is_some_and(|reason| *reason != HoldReason::Ignored)
                })
            })
            .collect()
    }

    /// The unit of `members`, with the builds it could install: the one
    /// offered, and the archived ones.
    fn unit<'g>(
        &self,
        graph: &Graph<'_>,
        members: Vec<&'g Node<'g>>,
        builds: &mut ArchivedBuilds<'_>,
        known: &Known<'_>,
    ) -> Unit<'g> {
        let leader = members[0];
        let offered = &leader.offer().package;
        // The archive dates a build from its upload, which can be a day before
        // it was out: that stands in only for a build never offered here.
        let since = |version: &str, or_since: i64| {
            let since = known.offered.since(&offered.name, version);
            since.unwrap_or(or_since)
        };
        let candidate = |choice: Choice, version: &str, dated: i64, since: i64| {
            let is_reported = !self
                .tracker
                .reports(known.issues, version, dated)
                .is_empty()
                || members
                    .iter()
                    .any(|member| known.problems.holding(member, version, since).is_some());
            (!is_reported).then(|| Candidate {
                choice,
                version: version.to_owned(),
                qualifies: self.ready(leader, version, since, known.offered, known.fixes),
                fixes: known.fixes.under_attack(leader, version).map(str::to_owned),
            })
        };
        let out_since = since(&offered.version, known.now);
        let newest = candidate(
            Choice::Offered,
            &offered.version,
            offered.build_date,
            out_since,
        );
        let older = self
            .archived(graph, &members, builds)
            .into_iter()
            .filter_map(|archived| {
                let version = archived[0].version.clone();
                let listed = archived[0].published;
                let is_picked = known.picked.is_none_or(|picked| {
                    archived
                        .iter()
                        .all(|build| picked.contains(&(build.name.clone(), build.version.clone())))
                });
                let out_since = since(&version, listed);
                is_picked
                    .then(|| candidate(Choice::Archived(archived), &version, listed, out_since))?
            });
        Unit {
            candidates: newest.into_iter().chain(older).collect(),
            members,
        }
    }

    /// The older builds of packages built from the same source, newest first:
    /// newer than the first one's installed, had for every member, and not
    /// built again since. A later build of the same version that needs
    /// another exact version of something, as a kernel's module does of the
    /// driver, was made to fit that, and the earlier one still counts. There
    /// are none when a module might not load with one.
    fn archived(
        &self,
        graph: &Graph<'_>,
        members: &[&Node<'_>],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Vec<Vec<ArchivedBuild>> {
        let leader = members[0].offer();
        let Some(installed) = members[0].installed_version() else {
            return Vec::new();
        };
        if parts_a_module(graph, members) {
            return Vec::new();
        }
        let repository = &leader.package.repository;
        let is_archived = self.archive.repositories.contains(repository);
        let had: Vec<Vec<ArchivedBuild>> = members
            .iter()
            .map(|member| builds.of(repository, member.name(), is_archived))
            .collect();
        let offered = &leader.package.version;
        let mut newer: Vec<&ArchivedBuild> = had[0]
            .iter()
            .filter(|build| {
                let version = build.version.as_str();
                vercmp(version, installed) == Ordering::Greater
                    && vercmp(version, offered.as_str()) == Ordering::Less
            })
            .collect();
        newer.sort_by(|a, b| vercmp(b.version.as_str(), a.version.as_str()));
        let of_every_member = |version: &str| -> Option<Vec<ArchivedBuild>> {
            had.iter()
                .map(|builds| builds.iter().find(|had| had.version == version).cloned())
                .collect()
        };
        let own: Vec<&str> = members.iter().map(|member| member.name()).collect();
        newer
            .iter()
            .filter_map(|build| {
                let version = build.version.as_str();
                let candidate = of_every_member(version)?;
                let mut again = had[0]
                    .iter()
                    .map(|other| other.version.as_str())
                    .chain([offered.as_str()])
                    .filter(|other| replaces(other, version));
                let is_replaced = again.any(|other| {
                    let needs = builds.exact_needs(&candidate, &own);
                    let needs_since = if other == offered {
                        let depends = members.iter().flat_map(|member| member.offered().depends());
                        Some(exact_needs(depends.map(ToString::to_string), &own).collect())
                    } else {
                        of_every_member(other).and_then(|since| builds.exact_needs(&since, &own))
                    };
                    needs.is_none() || needs_since.is_none() || needs == needs_since
                });
                (!is_replaced).then_some(candidate)
            })
            .collect()
    }

    /// The builds `graph` offers that are worth keeping, as `holds` says
    /// they wait: of what starts the machine, with what is built from the
    /// same source, and of what requires one of them at its exact version.
    pub(super) fn worth_keeping(
        &self,
        graph: &Graph<'_>,
        holds: &BTreeMap<String, HoldReason>,
    ) -> Vec<KeptBuild> {
        let ignored = |members: &[&Node<'_>]| {
            members
                .iter()
                .any(|member| holds.get(member.name()) == Some(&HoldReason::Ignored))
        };
        let units = self.units(graph, holds).into_iter();
        let waiting: Vec<&Node<'_>> = units
            .filter(|members| !parts_a_module(graph, members))
            .flatten()
            .collect();
        let mut worth: BTreeMap<&str, &Node<'_>> =
            waiting.iter().map(|node| (node.name(), *node)).collect();
        for node in graph.nodes() {
            let waits = holds.contains_key(node.name());
            if waits && waiting.iter().any(|held| node.offered().pins(held.name())) {
                let together = graph.built_together(node);
                if !ignored(&together) && !parts_a_module(graph, &together) {
                    worth.extend(together.into_iter().map(|node| (node.name(), node)));
                }
            }
        }
        worth
            .into_values()
            .map(|node| {
                let offer = node.offer();
                KeptBuild {
                    build: ArchivedBuild {
                        name: offer.package.name.clone(),
                        version: offer.package.version.clone(),
                        repository: offer.package.repository.clone(),
                        url: String::new(),
                        published: offer.published.unwrap_or(offer.package.build_date),
                        size: None,
                    },
                    base: offer.relations.base.clone(),
                    depends: offer.relations.depends.clone(),
                    provides: offer.relations.provides.clone(),
                }
            })
            .collect()
    }
}

/// The builds kept and those in the archive, with how each relates to other
/// packages, read once.
struct ArchivedBuilds<'s> {
    kept: &'s Kept,
    archive: &'s mut dyn Archive,
    read: HashMap<String, Option<Build>>,
}

impl ArchivedBuilds<'_> {
    /// The builds of `package` for `repository`: those kept, and those in the
    /// archive, when it `is_archived` there, that are not. An archive that
    /// cannot be read has none.
    fn of(&mut self, repository: &str, package: &str, is_archived: bool) -> Vec<ArchivedBuild> {
        let mut builds: Vec<ArchivedBuild> = self
            .kept
            .of(repository, package)
            .map(|kept| kept.build.clone())
            .collect();
        if is_archived && let Ok(archived) = self.archive.builds(repository, package) {
            for build in archived {
                if !builds.iter().any(|kept| kept.version == build.version) {
                    builds.push(build);
                }
            }
        }
        builds
    }

    /// The exact versions `unit` needs of packages other than its `own`, or
    /// none when one of its builds cannot be read.
    fn exact_needs(&mut self, unit: &[ArchivedBuild], own: &[&str]) -> Option<BTreeSet<String>> {
        let mut needs = BTreeSet::new();
        for build in unit {
            let depends = self.read(build)?.depends().iter().map(ToString::to_string);
            needs.extend(exact_needs(depends, own));
        }
        Some(needs)
    }

    /// `build`, read unless it was before, or none when it cannot be.
    fn read(&mut self, build: &ArchivedBuild) -> Option<&Build> {
        let Self {
            kept,
            archive,
            read,
        } = self;
        read.entry(build.url.clone())
            .or_insert_with(|| {
                let relations = kept
                    .relations(build)
                    .or_else(|| archive.relations(build).ok())?;
                Some(Build::archived(&build.version, &relations))
            })
            .as_ref()
    }
}

/// Archived builds that install only with one another, and the updates in the
/// build offered that they install only with, by name.
struct Combination {
    older: Vec<Replacement>,
    with: Vec<String>,
}

impl Combination {
    fn has(&self, name: &str) -> bool {
        self.older.iter().any(|taken| taken.build.name == name)
    }

    /// Every package in it.
    fn names(&self) -> impl Iterator<Item = String> {
        let older = self.older.iter().map(|taken| taken.build.name.clone());
        older.chain(self.with.iter().cloned())
    }

    /// The archived builds, by name and version.
    fn versions(&self) -> BTreeSet<(String, String)> {
        self.older
            .iter()
            .map(|taken| (taken.build.name.clone(), taken.build.version.clone()))
            .collect()
    }
}

/// What every combination of choices is decided from: the packages
/// `nominated`, what the rules `decided` from them, how `expand` adds to
/// what waits, and the boot `rules`.
struct Walk<'w, E> {
    graph: &'w Graph<'w>,
    nominated: &'w BTreeMap<String, HoldReason>,
    decided: &'w BTreeMap<String, HoldReason>,
    expand: &'w E,
    rules: &'w BootRules,
    now: i64,
}

impl<'w, E: Fn(&mut BTreeMap<String, HoldReason>, &Keeps<'_>)> Walk<'w, E> {
    /// What the rules decide now. What fixes a flaw under attack comes first,
    /// all of it or else one at a time, and then the builds whose waits are
    /// over. Another build installs before its wait is over only when no fix
    /// fits without one.
    fn decide_now(&self, units: &[Unit<'w>], builds: &mut ArchivedBuilds<'_>) -> Decisions {
        let urgent: Vec<usize> = (0..units.len())
            .filter(|&at| !units[at].fixing(self.now).is_empty())
            .collect();
        let each = urgent.iter().map(|&at| vec![at]);
        let each = each.filter(|_| urgent.len() > 1);
        let all = (!urgent.is_empty()).then(|| urgent.clone());
        let hurried: Vec<Vec<usize>> = all.into_iter().chain(each).collect();
        let tries = hurried
            .iter()
            .flat_map(|hurried| [(hurried, false), (hurried, true)]);
        for (hurried, may_be_early) in tries {
            let choices: Vec<Vec<&Choice>> = units
                .iter()
                .enumerate()
                .map(|(at, unit)| {
                    if hurried.contains(&at) {
                        return unit.fixing(self.now);
                    }
                    let early = unit.early(self.now).filter(|_| may_be_early);
                    let early = early.map(|candidate| &candidate.choice);
                    unit.choices(self.now).into_iter().chain(early).collect()
                })
                .collect();
            let Some((chosen, mut decisions)) = self.first_fit(units, &choices, builds) else {
                continue;
            };
            for (unit, choice) in units.iter().zip(chosen) {
                let mut early = unit.early(self.now);
                let taken = early.find(|candidate| candidate.choice == *choice);
                if let Some(candidate) = taken
                    && let Some(flaw) = &candidate.fixes
                {
                    let name = unit.members[0].name();
                    let warning = early_fix(name, &candidate.version, flaw);
                    decisions.warnings.push(warning);
                }
            }
            return decisions;
        }
        self.decide_at(self.now, units, builds)
            .unwrap_or_else(|| Decisions::none_older(self.decided.clone(), Vec::new()))
    }

    /// What the rules decide with the builds whose waits are over at `now`,
    /// or nothing when none fits.
    fn decide_at(
        &self,
        now: i64,
        units: &[Unit<'w>],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Option<Decisions> {
        let choices: Vec<Vec<&Choice>> = units.iter().map(|unit| unit.choices(now)).collect();
        let (_, decisions) = self.first_fit(units, &choices, builds)?;
        Some(decisions)
    }

    /// The archived builds that would install as the waits end, with nothing
    /// new out by then, the soonest first, but for the combinations that
    /// install `now`.
    fn upcoming(
        &self,
        units: &[Unit<'w>],
        now: &[Combination],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Vec<Upcoming> {
        let ends: BTreeSet<i64> = units
            .iter()
            .flat_map(|unit| unit.early(self.now))
            .map(|candidate| candidate.qualifies)
            .collect();
        let mut seen: Vec<_> = now.iter().map(Combination::versions).collect();
        let mut upcoming = Vec::new();
        for qualifies in ends {
            let Some(decisions) = self.decide_at(qualifies, units, builds) else {
                continue;
            };
            for combination in self.combinations(units, &decisions, builds) {
                let versions = combination.versions();
                if seen.contains(&versions) {
                    continue;
                }
                seen.push(versions);
                let builds = combination.older.into_iter().map(|taken| UpcomingBuild {
                    reason: Self::waits(units, &taken, qualifies),
                    build: taken.build,
                    fits: taken.fits,
                    downloaded: false,
                });
                upcoming.push(Upcoming {
                    qualifies,
                    builds: builds.collect(),
                    with: combination.with,
                });
            }
        }
        upcoming
    }

    /// The archived builds that install by `decisions`, each combination with
    /// the updates it installs only with.
    fn combinations(
        &self,
        units: &[Unit<'w>],
        decisions: &Decisions,
        builds: &mut ArchivedBuilds<'_>,
    ) -> Vec<Combination> {
        self.together(units, &decisions.archived)
            .into_iter()
            .map(|older| Combination {
                with: self.offered_with(&older, decisions, builds),
                older,
            })
            .collect()
    }

    /// The updates that install by `decisions` in the build offered, and that
    /// the builds `older` need, or that need them: the installed build of one
    /// does not fit.
    fn offered_with(
        &self,
        older: &[Replacement],
        decisions: &Decisions,
        builds: &mut ArchivedBuilds<'_>,
    ) -> Vec<String> {
        let mut changed: Vec<(&str, Build)> = older
            .iter()
            .filter_map(|taken| {
                let build = builds.read(&taken.build)?.clone();
                Some((taken.build.name.as_str(), build))
            })
            .collect();
        let mut rest: Vec<&'w Node<'w>> = self
            .graph
            .nodes()
            .filter(|node| {
                let name = node.name();
                let is_older = |taken: &Replacement| taken.build.name == name;
                !decisions.holds.contains_key(name) && !decisions.archived.iter().any(is_older)
            })
            .collect();
        let own = changed.len();
        let mut at = 0;
        while let Some((name, build)) = changed.get(at).cloned() {
            at += 1;
            let (tied, others): (Vec<_>, Vec<_>) = rest.into_iter().partition(|node| {
                let broken = node
                    .installed()
                    .is_some_and(|installed| !installed.pins_fit(name, &build));
                broken
                    || build.depends().iter().any(|need| {
                        node.offered().satisfies(node.name(), need)
                            && !node
                                .installed()
                                .is_some_and(|installed| installed.satisfies(node.name(), need))
                    })
            });
            rest = others;
            changed.extend(
                tied.iter()
                    .map(|node| (node.name(), node.offered().clone())),
            );
        }
        let mut with: Vec<String> = changed[own..]
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect();
        with.sort();
        with
    }

    /// Why the build `taken` waits until `qualifies`.
    fn waits(units: &[Unit<'w>], taken: &Replacement, qualifies: i64) -> HoldReason {
        let name = &taken.build.name;
        let unit = units
            .iter()
            .find(|unit| unit.members.iter().any(|member| member.name() == name));
        match unit.map(|unit| unit.members[0].name()) {
            Some(leader) if leader == name => HoldReason::NewBootBuild { qualifies },
            Some(leader) => HoldReason::SameSource {
                waits_for: leader.to_owned(),
            },
            None => {
                let need = taken.fits.first().map(|fit| Depend::new(fit.as_str()));
                need.map_or(HoldReason::NewBootBuild { qualifies }, |need| {
                    HoldReason::DependsOnHeld {
                        waits_for: need.name().to_owned(),
                        dependency: need.to_string(),
                    }
                })
            }
        }
    }

    /// The builds `taken`, those that install only with one another together:
    /// built from the same source, or fitting the same build of a package
    /// named, which is not the one installed.
    fn together(&self, units: &[Unit<'w>], taken: &[Replacement]) -> Vec<Vec<Replacement>> {
        let new_needs = |one: &Replacement| -> Vec<String> {
            let is_installed = |fit: &&String| {
                let need = Depend::new(fit.as_str());
                let mut nodes = self.graph.nodes();
                let provider = nodes.find(|node| node.name() == need.name());
                // One with no other build offered is the one installed.
                provider
                    .and_then(Node::installed)
                    .is_none_or(|build| build.satisfies(need.name(), &need))
            };
            let new = one.fits.iter().filter(|fit| !is_installed(fit));
            new.cloned().collect()
        };
        let tied = |one: &Replacement, other: &Replacement| {
            let (needs, others) = (new_needs(one), new_needs(other));
            let names = |needs: &[String], name: &str| {
                needs
                    .iter()
                    .any(|need| Depend::new(need.as_str()).name() == name)
            };
            units.iter().any(|unit| {
                let has = |name: &str| unit.members.iter().any(|member| member.name() == name);
                has(&one.build.name) && has(&other.build.name)
            }) || needs.iter().any(|need| others.contains(need))
                || names(&needs, &other.build.name)
                || names(&others, &one.build.name)
        };
        let mut groups: Vec<Vec<Replacement>> = Vec::new();
        for build in taken {
            let (joined, apart): (Vec<_>, Vec<_>) = groups
                .into_iter()
                .partition(|group| group.iter().any(|other| tied(build, other)));
            groups = apart;
            let mut group: Vec<Replacement> = joined.into_iter().flatten().collect();
            group.push(build.clone());
            groups.push(group);
        }
        groups
    }

    /// What the rules decide for the first of `choices` that fits, with what
    /// each unit takes: in order of preference, the first unit's turning
    /// slowest. Staying everywhere is what the rules decided without the
    /// walkback, and is not among them.
    fn first_fit<'c>(
        &self,
        units: &[Unit<'w>],
        choices: &[Vec<&'c Choice>],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Option<(Vec<&'c Choice>, Decisions)> {
        let counts: Vec<usize> = choices.iter().map(Vec::len).collect();
        let combinations = counts.iter().product::<usize>();
        let mut choice = vec![0; units.len()];
        for _ in 0..combinations {
            let taken: Vec<&Choice> = choices
                .iter()
                .zip(&choice)
                .map(|(choices, &index)| choices[index])
                .collect();
            next(&mut choice, &counts);
            if taken.iter().all(|&choice| *choice == Choice::Stay) {
                continue;
            }
            let chosen: Vec<(&Unit<'_>, &Choice)> = units.iter().zip(taken.clone()).collect();
            if let Some(decisions) = self.decide(&chosen, builds) {
                return Some((taken, decisions));
            }
        }
        None
    }

    /// What the rules decide when each unit takes its choice in `chosen`,
    /// or nothing when that does not fit. A unit that takes the builds
    /// offered waits no longer, nor does what waited only for it; the
    /// others wait as decided, keeping any archived builds chosen in place
    /// of the installed ones. Each archived build is listed with what its
    /// unit needs of the packages named, so a kernel's says which driver its
    /// module fits.
    fn decide(
        &self,
        chosen: &[(&Unit<'w>, &Choice)],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Option<Decisions> {
        let mut holds = self.nominated.clone();
        let mut released = Vec::new();
        let mut taken = Vec::new();
        let mut waiting: Vec<&Node<'_>> = Vec::new();
        for &(unit, choice) in chosen {
            match choice {
                Choice::Offered => {
                    // Its own wait is over, or it goes ahead of it.
                    let mut early = unit.early(self.now);
                    if early.any(|candidate| candidate.choice == Choice::Offered) {
                        for member in &unit.members {
                            let hold = holds.get(member.name());
                            if hold.is_some_and(|hold| hold.waited_out().is_some()) {
                                holds.remove(member.name());
                            }
                        }
                    }
                    released.extend(unit.members.iter().copied());
                    continue;
                }
                Choice::Archived(from_archive) => {
                    taken.extend(self.take(&unit.members, from_archive, builds)?);
                }
                Choice::Stay => {}
            }
            waiting.extend(&unit.members);
        }
        let followers = self.followers(&taken, builds)?;
        waiting.extend(followers.iter().map(|follower| follower.node));
        taken.extend(followers);
        for node in waiting {
            let name = node.name();
            let reason = self.decided.get(name)?;
            holds
                .entry(name.to_owned())
                .or_insert_with(|| reason.clone());
        }
        let keeps: Keeps<'_> = taken
            .iter()
            .map(|taken| (taken.node.name(), &taken.build))
            .collect();
        (self.expand)(&mut holds, &keeps);
        if released.iter().any(|node| holds.contains_key(node.name())) {
            return None;
        }
        let changed: Vec<(&Node<'_>, &Build)> = taken
            .iter()
            .map(|taken| (taken.node, &taken.build))
            .chain(released.iter().map(|&node| (node, node.offered())))
            .collect();
        if !fits(self.graph, &holds, &changed) {
            return None;
        }
        let archived = taken
            .into_iter()
            .map(|taken| Replacement {
                build: taken.kept,
                depends: taken
                    .build
                    .depends()
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                provides: taken
                    .build
                    .provides()
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                fits: taken.fits,
                with: Vec::new(),
            })
            .collect();
        Some(Decisions {
            holds,
            archived,
            upcoming: Vec::new(),
            warnings: Vec::new(),
        })
    }

    /// The archived build of each of `members`, which are built from the
    /// same source, or nothing when one cannot be read.
    fn take(
        &self,
        members: &[&'w Node<'w>],
        from_archive: &[ArchivedBuild],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Option<Vec<Taken<'w>>> {
        let read = members
            .iter()
            .zip(from_archive)
            .map(|(&node, kept)| Some((node, kept, builds.read(kept)?.clone())))
            .collect::<Option<Vec<_>>>()?;
        let mut fits: Vec<String> = read
            .iter()
            .flat_map(|(_, _, build)| build.depends())
            .filter(|dependency| self.rules.names(dependency.name()))
            .map(ToString::to_string)
            .collect();
        fits.sort();
        fits.dedup();
        let taken = read.into_iter().map(|(node, kept, build)| Taken {
            node,
            kept: kept.clone(),
            build,
            fits: fits.clone(),
        });
        Some(taken.collect())
    }

    /// The archived builds that come with those `taken`, of packages that
    /// require one of them at its exact version, from a source of their
    /// own, and fit it neither as installed nor as offered. Nothing when one
    /// is ignored or has no build that fits. A kernel's module is not among them: its
    /// kernel chooses a build itself, by the days it has been out.
    fn followers(
        &self,
        taken: &[Taken<'w>],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Option<Vec<Taken<'w>>> {
        let fits = |build: &Build| {
            taken
                .iter()
                .all(|taken| build.pins_fit(taken.node.name(), &taken.build))
        };
        let mut followers: Vec<Taken<'w>> = Vec::new();
        for node in self.graph.nodes() {
            let chosen = taken
                .iter()
                .chain(&followers)
                .any(|taken| taken.node.name() == node.name());
            if chosen || fits(node.offered()) || node.installed().is_none_or(fits) {
                continue;
            }
            let members = self.graph.built_together(node);
            if members.iter().any(|member| {
                self.rules.starts_machine(member)
                    || self.decided.get(member.name()) == Some(&HoldReason::Ignored)
            }) {
                return None;
            }
            // Not asked how long they have been out, nor about reports: their
            // pin leaves no other build, and the driver they come with has
            // qualified. Whether they fit the machine, `fits` checks with
            // the rest.
            let follower = self
                .rules
                .archived(self.graph, &members, builds)
                .iter()
                .filter_map(|from_archive| self.take(&members, from_archive, builds))
                .find(|members| members.iter().all(|member| fits(&member.build)))?;
            followers.extend(follower);
        }
        Some(followers)
    }
}

/// Whether an older build of `members`, built from the same source, might
/// leave a module that does not load, with nothing to say so: Arch's modules,
/// such as `nvidia-open`, are each built for one build of its kernel and need
/// it at no version. So it is for a kernel with such a module installed, and
/// for such a module.
fn parts_a_module(graph: &Graph<'_>, members: &[&Node<'_>]) -> bool {
    let is_kernel = |name: &str| {
        let mut kernels = members.iter().filter(|member| member.offer().kernel);
        kernels.any(|kernel| kernel.name() == name)
    };
    if !members.iter().any(|member| member.offer().kernel) {
        return members.iter().any(|member| member.offer().modules);
    }
    let others = graph
        .nodes()
        .filter(|node| node.base() != members[0].base())
        .filter_map(Node::installed)
        .chain(graph.kept().map(|(_, build)| build));
    others.flat_map(Build::depends).any(|dependency| {
        is_kernel(dependency.name()) && !matches!(dependency.depmodver(), DepModVer::Eq(_))
    })
}

/// Whether the builds in `changed` fit with everything on the machine once
/// the upgrade is done, with `holds` waiting and the installed packages it
/// keeps: each one's dependencies hold, and so does every other package's
/// dependency on what they replace.
fn fits(
    graph: &Graph<'_>,
    holds: &BTreeMap<String, HoldReason>,
    changed: &[(&Node<'_>, &Build)],
) -> bool {
    let replaced: HashSet<&str> = changed.iter().map(|(node, _)| node.name()).collect();
    let after: Vec<(&str, &Build)> = graph
        .nodes()
        .filter(|node| !replaced.contains(node.name()))
        .filter_map(|node| Some((node.name(), node.after(holds.contains_key(node.name()))?)))
        .chain(graph.kept())
        .chain(changed.iter().map(|&(node, build)| (node.name(), build)))
        .collect();
    let mut providers: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, (name, build)) in after.iter().enumerate() {
        for answers_to in build.names(name) {
            providers.entry(answers_to).or_default().push(index);
        }
    }
    let holds_for = |dependency: &Dep| {
        providers.get(dependency.name()).is_some_and(|indices| {
            indices.iter().any(|&index| {
                let (name, build) = after[index];
                build.satisfies(name, dependency)
            })
        })
    };
    // A dependency of a changed build that nothing on the machine answers to
    // is new to it, which installing the build brings in from the
    // repositories, or fails to. Of any other package, it is one the change
    // broke.
    let is_new = |dependency: &Dep| !providers.contains_key(dependency.name());
    let (others, changed_builds) = after.split_at(after.len() - changed.len());
    if !changed_builds.iter().all(|(_, build)| {
        build
            .depends()
            .iter()
            .all(|depend| is_new(depend) || holds_for(depend))
    }) {
        return false;
    }
    let mut affected: HashSet<&str> = HashSet::new();
    for (&(node, build), (name, _)) in changed.iter().zip(changed_builds) {
        affected.extend(build.names(name));
        if let Some(installed) = node.installed() {
            affected.extend(installed.names(name));
        }
    }
    others.iter().all(|(_, build)| {
        build
            .depends()
            .iter()
            .filter(|depend| affected.contains(depend.name()))
            .all(|depend| holds_for(depend))
    })
}

/// Moves `choice` to the next combination, the last position turning
/// fastest.
fn next(choice: &mut [usize], counts: &[usize]) {
    for (index, &count) in choice.iter_mut().zip(counts).rev() {
        *index += 1;
        if *index < count {
            return;
        }
        *index = 0;
    }
}
