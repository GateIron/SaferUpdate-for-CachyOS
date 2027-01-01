// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The walkback: the boot packages that wait take, together, the newest builds
//! that qualify and fit. A build qualifies when it has been out long enough,
//! with no report. It is the one offered, when only another package held it
//! back, or one newer than the one installed that was kept here while it waited
//! or is in CachyOS's archive, with every package built from the same source.
//! The builds fit when every dependency on the machine holds once the upgrade
//! is done, and the rules, applied again to what still waits, hold none of
//! those that install.
//!
//! An NVIDIA module requires its exact driver version, so a kernel takes a
//! build whose module fits the driver installed with it. The driver's 32-bit
//! libraries require its exact version too and are built apart from it, so an
//! archived driver brings their archived build with it.
//!
//! A ready-built module that needs its kernel at no version, as Arch's are,
//! loads only with the build of it that its files are for. It is a set with its
//! kernel and the driver: where one takes another build, so does the module,
//! the newest that waited as long as its kernel has to and is for the builds
//! that the machine then has. Where no build kept is, the kernel and the driver
//! stay.
//!
//! The packages named in the rules choose first, then the kernels. The
//! combinations are tried in that order of preference, the newest builds first,
//! and the first that fits is taken. Only builds that qualify count, so there
//! are few to try.

use super::boot::BootRules;
use super::flaws::Fixes;
use super::graph::{Build, Graph, Keeps, Node, ReadyBuilt};
use super::release::ReleaseRules;
use super::reports::OpenProblems;
use super::{Decisions, early_fix};
use crate::kept::{Kept, KeptBuild, exact_needs};
use crate::offered::{FirstOffered, replaces};
use crate::plan::{ArchivedBuild, HoldReason, Upcoming, UpcomingBuild};
use crate::planner::{KernelFiles, Replacement};
use crate::sources::{Archive, Issue};
use alpm::{Dep, Depend, vercmp};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A boot package that waits, first among `members`, with the packages built
/// from the same source.
struct Unit<'g> {
    members: Vec<&'g Node<'g>>,
    /// The newest first, without any build reported.
    candidates: Vec<Candidate>,
}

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

pub(super) struct Known<'k> {
    pub(super) issues: &'k [Issue],
    pub(super) problems: &'k OpenProblems<'k>,
    pub(super) fixes: &'k Fixes,
    pub(super) releases: &'k ReleaseRules,
    pub(super) offered: &'k FirstOffered,
    pub(super) kept: &'k Kept,
    /// The archived builds that would lack something, by name and version.
    pub(super) lacking: &'k BTreeSet<(String, String)>,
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

/// Which build of a package there is once the upgrade is done.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lands {
    /// The one installed.
    Stays,
    Offered,
    /// One between the two.
    Older,
}

impl Lands {
    const ALL: [Self; 3] = [Self::Stays, Self::Offered, Self::Older];
}

#[derive(Clone, PartialEq, Eq)]
enum Choice {
    /// The builds offered, which wait no longer.
    Offered,
    /// Older builds, one for each member.
    Archived(Vec<ArchivedBuild>),
    /// The installed builds stay.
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
            lacking: known.lacking,
            archive,
            read: HashMap::new(),
        };
        let units: Vec<Unit<'_>> = self
            .units(graph, &decided)
            .into_iter()
            .map(|members| self.unit(graph, members, &mut builds, known))
            .collect();
        let modules = graph.ready_built().into_iter().map(|built| {
            let members = built.node.map(|node| graph.built_together(node));
            let members = members.filter(|members| may_step_back(members, &decided));
            let unit = members.map(|members| self.unit(graph, members, &mut builds, known));
            (built, unit)
        });
        let modules = modules.collect();
        let walk = Walk {
            graph,
            modules,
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
    /// same source, unless one of them is ignored or waits for news to be
    /// read: the packages named first, in that order, then the kernels.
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
            .filter(|members| may_step_back(members, holds))
            .collect()
    }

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
            let release_ends = members.iter().filter_map(|member| {
                known
                    .releases
                    .wait(member, version, known.offered, since)?
                    .waited_out()
            });
            let ready = self.ready(leader, version, since, known.offered, known.fixes);
            (!is_reported).then(|| Candidate {
                choice,
                version: version.to_owned(),
                qualifies: release_ends.fold(ready, i64::max),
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
    /// newer than the first one's installed, had for every member, lacking
    /// nothing, and not built again since. A later build of the same version
    /// that needs another exact version of something, as a kernel's module does
    /// of the driver, was made to fit that, and the earlier one still counts. So
    /// it does when its modules are for another kernel's build. There are none
    /// when a module might not load with one.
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
        let kept = builds.kept;
        // A kernel's own build has the modules of its release.
        let is_kernel = members.iter().any(|member| member.offer().kernel);
        let made_for = |candidate: &[ArchivedBuild]| -> BTreeSet<&String> {
            candidate
                .iter()
                .filter(|_| !is_kernel)
                .filter_map(|build| kept.kernels(repository, &build.name, &build.version))
                .flat_map(|kernels| &kernels.modules)
                .collect()
        };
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
                    let since = of_every_member(other);
                    let needs_since = if other == offered {
                        let depends = members.iter().flat_map(|member| member.offered().depends());
                        Some(exact_needs(depends.map(ToString::to_string), &own).collect())
                    } else {
                        let since = since.as_deref();
                        since.and_then(|since| builds.exact_needs(since, &own))
                    };
                    let kernels_since = since.as_deref().map(made_for).unwrap_or_default();
                    let is_for_others =
                        !kernels_since.is_empty() && kernels_since != made_for(&candidate);
                    let fits_others =
                        needs.is_some() && needs_since.is_some() && needs != needs_since;
                    !is_for_others && !fits_others
                });
                (!is_replaced && !builds.lacks_any(&candidate)).then_some(candidate)
            })
            .collect()
    }

    /// The builds `graph` offers that are worth keeping, as `holds` says
    /// they wait: of what starts the machine, with what is built from the
    /// same source, of the modules made for its kernels, and of what requires
    /// one of them at its exact version.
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
        let ready_built = graph.ready_built();
        // A kernel stays while a module made for it is ignored.
        let is_stuck = |member: &&Node<'_>| {
            ready_built.iter().any(|built| {
                built.kernels.contains(&member.name())
                    && holds.get(built.name) == Some(&HoldReason::Ignored)
            })
        };
        let modules = ready_built
            .iter()
            .filter_map(|built| built.node)
            .filter(|node| holds.contains_key(node.name()))
            .map(|node| graph.built_together(node))
            .filter(|members| !ignored(members));
        let waiting: Vec<&Node<'_>> = self
            .units(graph, holds)
            .into_iter()
            .filter(|members| !parts_a_module(graph, members) && !members.iter().any(is_stuck))
            .chain(modules)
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
                    kernels: KernelFiles::default(),
                }
            })
            .collect()
    }
}

/// The builds kept and those in the archive, with how each relates to other
/// packages, read once.
struct ArchivedBuilds<'s> {
    kept: &'s Kept,
    lacking: &'s BTreeSet<(String, String)>,
    archive: &'s mut dyn Archive,
    read: HashMap<String, Option<Build>>,
}

impl ArchivedBuilds<'_> {
    /// The builds of `package` for `repository`: those kept, and the others in
    /// the archive, when it `is_archived` there. An archive that cannot be read
    /// has none.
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

    /// Whether one of `unit` would lack something.
    fn lacks_any(&self, unit: &[ArchivedBuild]) -> bool {
        self.lacking.iter().any(|(name, version)| {
            unit.iter()
                .any(|b| b.name == *name && b.version == *version)
        })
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

    /// None when it cannot be read.
    fn read(&mut self, build: &ArchivedBuild) -> Option<&Build> {
        let Self {
            kept,
            archive,
            read,
            ..
        } = self;
        read.entry(build.url.clone())
            .or_insert_with(|| {
                let relations = kept
                    .relations(build)
                    .or_else(|| archive.relations(build).ok())?;
                let kernels = kept.kernels(&build.repository, &build.name, &build.version);
                let kernels = kernels.cloned().unwrap_or_default();
                Some(Build::offered(&build.version, &relations).with(kernels))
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

    fn names(&self) -> impl Iterator<Item = String> {
        let older = self.older.iter().map(|taken| taken.build.name.clone());
        older.chain(self.with.iter().cloned())
    }

    /// By name and version.
    fn versions(&self) -> BTreeSet<(String, String)> {
        self.older
            .iter()
            .map(|taken| (taken.build.name.clone(), taken.build.version.clone()))
            .collect()
    }
}

/// What every combination of choices is decided from: the packages `nominated`,
/// what the rules `decided` from them, the modules made for the kernels, and
/// how `expand` adds to what waits.
struct Walk<'w, E> {
    graph: &'w Graph<'w>,
    /// Each installed package of ready-built modules, with the builds it could
    /// install unless it is ignored, waits for news or has no new one.
    modules: Vec<(ReadyBuilt<'w, 'w>, Option<Unit<'w>>)>,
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
            let fit = self.first_fit(self.now, units, &choices, builds);
            let Some((chosen, mut decisions)) = fit else {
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
        let (_, decisions) = self.first_fit(now, units, &choices, builds)?;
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
            .chain(self.modules.iter().filter_map(|(_, unit)| unit.as_ref()))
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
                let names: Vec<String> = combination.names().collect();
                let builds = combination.older.into_iter().map(|taken| UpcomingBuild {
                    reason: self.waits(units, &taken, &names, qualifies),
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
                    || self.kernels_of(name).any(|kernel| kernel == node.name())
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

    /// Why the build `taken` waits until `qualifies`, as it installs only with
    /// the others in `names`.
    fn waits(
        &self,
        units: &[Unit<'w>],
        taken: &Replacement,
        names: &[String],
        qualifies: i64,
    ) -> HoldReason {
        let name = &taken.build.name;
        let mut kernels = self.kernels_of(name);
        if let Some(kernel) = kernels.find(|kernel| names.iter().any(|other| other == kernel)) {
            return HoldReason::DependsOnHeld {
                waits_for: kernel.to_owned(),
                dependency: kernel.to_owned(),
            };
        }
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
    /// built from the same source, or a module and its kernel, or fitting the
    /// same build of a package named, which is not the one installed.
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
            }) || self.is_made_for(&one.build.name, &other.build.name)
                || self.is_made_for(&other.build.name, &one.build.name)
                || needs.iter().any(|need| others.contains(need))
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

    /// What the rules decide at `now` for the first of `choices` that fits,
    /// with what each unit takes: in order of preference, the first unit's
    /// turning slowest. Staying everywhere is what the rules decided without the
    /// walkback, and is not among them.
    fn first_fit<'c>(
        &self,
        now: i64,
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
            if let Some(decisions) = self.decide(now, &chosen, builds) {
                return Some((taken, decisions));
            }
        }
        None
    }

    /// What the rules decide when each unit takes its choice in `chosen`, or
    /// nothing when that does not fit. A unit that takes the builds offered
    /// waits no longer, nor does what waited only for it; the others wait as
    /// decided, keeping any archived builds chosen in place of the installed
    /// ones.
    fn decide(
        &self,
        now: i64,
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
        let modules = self.modules_for(now, &taken, &released, builds)?;
        waiting.extend(modules.iter().map(|module| module.node));
        taken.extend(modules);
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

    /// The archived build of each of `members`, or nothing when one cannot be
    /// read.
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

    /// The packages of the kernels that `package` has ready-built modules for.
    fn kernels_of(&self, package: &str) -> impl Iterator<Item = &'w str> {
        let built = self
            .modules
            .iter()
            .filter(move |(built, _)| built.name == package);
        built.flat_map(|(built, _)| built.kernels.iter().copied())
    }

    fn is_made_for(&self, module: &str, kernel: &str) -> bool {
        self.kernels_of(module).any(|made_for| made_for == kernel)
    }

    /// The build of `name` there is once the upgrade is done, with the older
    /// builds `taken` and with what is `released` in the build offered.
    fn after<'b>(
        &'b self,
        name: &str,
        taken: &'b [Taken<'w>],
        released: &[&Node<'w>],
    ) -> Option<(&'b Build, Lands)> {
        if let Some(taken) = taken.iter().find(|taken| taken.node.name() == name) {
            return Some((&taken.build, Lands::Older));
        }
        if let Some(node) = self.graph.nodes().find(|node| node.name() == name) {
            let is_released = released.iter().any(|other| other.name() == name);
            return if is_released || !self.decided.contains_key(name) {
                Some((node.offered(), Lands::Offered))
            } else {
                Some((node.installed()?, Lands::Stays))
            };
        }
        let mut kept = self.graph.kept();
        let (_, build) = kept.find(|(kept, _)| *kept == name)?;
        Some((build, Lands::Stays))
    }

    /// The kept builds of ready-built modules that go with the older builds
    /// `taken` and with what is `released` in the build offered: for each package
    /// of them that waits and whose installed build no longer fits, the newest
    /// that does, of those whose waits are over at `now`. Nothing when a package
    /// is left with modules that do not load.
    fn modules_for(
        &self,
        now: i64,
        taken: &[Taken<'w>],
        released: &[&Node<'w>],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Option<Vec<Taken<'w>>> {
        let mut modules: Vec<Taken<'w>> = Vec::new();
        for (built, unit) in &self.modules {
            let kernels = built
                .kernels
                .iter()
                .map(|kernel| self.after(kernel, taken, released))
                .collect::<Option<Vec<_>>>()?;
            // The repositories offer a kernel with the modules made for it, so
            // those are not compared with it unless one of them is older.
            let loads = |build: &Build, needs: &[Lands]| {
                let mut kernels = kernels.iter().filter(|(_, lands)| needs.contains(lands));
                kernels.all(|(kernel, _)| build.kernels().fit(kernel.kernels()))
            };
            if let Some(chosen) = modules
                .iter()
                .find(|chosen| chosen.node.name() == built.name)
            {
                // It came with another from its source.
                if loads(&chosen.build, &Lands::ALL) {
                    continue;
                }
                return None;
            }
            let Some(node) = built.node.filter(|_| self.decided.contains_key(built.name)) else {
                let after = built.node.map_or(built.installed, Node::offered);
                if loads(after, &[Lands::Older]) {
                    continue;
                }
                return None;
            };
            let members = self.graph.built_together(node);
            let pins_fit = |build: &Build| {
                self.graph
                    .nodes()
                    .filter(|other| {
                        build.pins(other.name())
                            && !members.iter().any(|member| member.name() == other.name())
                    })
                    .all(|other| {
                        let after = self.after(other.name(), taken, released);
                        after.is_some_and(|(after, _)| build.pins_fit(other.name(), after))
                    })
            };
            let installs_as_offered = kernels.iter().all(|(_, lands)| *lands == Lands::Offered)
                && !self.nominated.contains_key(built.name)
                && pins_fit(node.offered());
            let stays = loads(built.installed, &[Lands::Older, Lands::Offered])
                && pins_fit(built.installed);
            if installs_as_offered || stays {
                continue;
            }
            let unit = unit.as_ref()?;
            let chosen = unit
                .candidates
                .iter()
                .filter(|candidate| candidate.qualifies <= now)
                .filter_map(|candidate| match &candidate.choice {
                    Choice::Archived(kept) => self.take(&unit.members, kept, builds),
                    Choice::Offered | Choice::Stay => None,
                })
                .find(|members| {
                    members.iter().all(|member| {
                        let is_it = member.node.name() == built.name;
                        pins_fit(&member.build) && (!is_it || loads(&member.build, &Lands::ALL))
                    })
                })?;
            modules.extend(chosen);
        }
        Some(modules)
    }

    /// The archived builds that come with those `taken`: of packages from a
    /// source of their own that require one of them at its exact version, and
    /// fit it neither as installed nor as offered. Nothing when one has no
    /// build that fits, is ignored, or is built with what starts the machine or
    /// a module made for it, whose build is chosen by the days it has been out.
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
                    || self.kernels_of(member.name()).next().is_some()
                    || self.decided.get(member.name()) == Some(&HoldReason::Ignored)
            }) {
                return None;
            }
            // Not asked how long they have been out, nor about reports: their
            // pin leaves no other build, and the driver they come with has
            // qualified.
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

/// Whether `members`, built from the same source, may take an older build than
/// the one offered: all wait, and none is ignored.
fn may_step_back(members: &[&Node<'_>], holds: &BTreeMap<String, HoldReason>) -> bool {
    members.iter().all(|member| {
        // The steps the news asks for may be for an older build.
        holds.get(member.name()).is_some_and(|reason| {
            !matches!(reason, HoldReason::Ignored | HoldReason::UnreadNews { .. })
        })
    })
}

/// Whether an older build of `members`, built from the same source, might leave
/// a module that does not load, with nothing to say so: for a kernel that a
/// package from no repository has a module for, and for a module that says
/// which build of a kernel it needs and is not built with it.
fn parts_a_module(graph: &Graph<'_>, members: &[&Node<'_>]) -> bool {
    let mut kernels = members
        .iter()
        .filter(|member| member.offer().kernel)
        .peekable();
    if kernels.peek().is_some() {
        return kernels.any(|kernel| graph.has_foreign_module(kernel.name()));
    }
    let ready_built = graph.ready_built();
    members.iter().any(|member| {
        member.offer().modules && !ready_built.iter().any(|built| built.name == member.name())
    })
}

/// Whether the builds in `changed` fit with everything on the machine once the
/// upgrade is done, with `holds` waiting: their dependencies hold, and so does
/// every other package's dependency on what they replace.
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
