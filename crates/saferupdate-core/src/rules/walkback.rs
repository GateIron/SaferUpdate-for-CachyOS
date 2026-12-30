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

use super::Decisions;
use super::boot::BootRules;
use super::graph::{Build, Graph, Keeps, Node};
use crate::kept::{Kept, KeptBuild, exact_needs};
use crate::offered::{FirstOffered, replaces};
use crate::plan::{ArchivedBuild, HoldReason};
use crate::planner::Replacement;
use crate::sources::{Archive, Issue};
use alpm::{Dep, vercmp};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A boot package that waits, first, with the packages built from the same
/// source, and what they could install, in order of preference.
struct Unit<'g> {
    members: Vec<&'g Node<'g>>,
    choices: Vec<Choice>,
}

/// What says whether a build has been out long enough, with no report.
pub(super) struct Known<'k> {
    /// The tracker's open issues.
    pub(super) issues: &'k [Issue],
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
struct Taken<'g> {
    node: &'g Node<'g>,
    kept: ArchivedBuild,
    build: Build,
    /// What it and the builds from the same source need of the packages
    /// named in the rules.
    fits: Vec<String>,
}

/// What a unit can install.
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
            .map(|members| Unit {
                choices: self.choices(&members, &mut builds, known),
                members,
            })
            .collect();
        let walk = Walk {
            graph,
            nominated,
            decided: &decided,
            expand: &expand,
            rules: self,
        };
        // In order of preference, the first unit's turning slowest, up to
        // staying everywhere, which is what the rules decided without the
        // walkback.
        let counts: Vec<usize> = units.iter().map(|unit| unit.choices.len()).collect();
        let stays: Vec<usize> = counts.iter().map(|count| count - 1).collect();
        let mut choice = vec![0; units.len()];
        while choice != stays {
            let chosen: Vec<(&Unit<'_>, &Choice)> = units
                .iter()
                .zip(&choice)
                .map(|(unit, &index)| (unit, &unit.choices[index]))
                .collect();
            if let Some(decisions) = walk.decide(&chosen, &mut builds) {
                return decisions;
            }
            next(&mut choice, &counts);
        }
        Decisions {
            holds: decided,
            archived: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// The boot packages that wait, each with the packages built from the
    /// same source: the packages named first, in that order, then the
    /// kernels.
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
                members
                    .iter()
                    .all(|member| holds.contains_key(member.name()))
            })
            .collect()
    }

    /// What a unit could install, in order of preference: the builds
    /// offered, when they qualify; the archived builds that qualify, newest
    /// first; and staying.
    fn choices(
        &self,
        members: &[&Node<'_>],
        builds: &mut ArchivedBuilds<'_>,
        known: &Known<'_>,
    ) -> Vec<Choice> {
        let offered = &members[0].offer().package;
        // The archive dates a build from its upload, which can be a day before
        // it was out: that stands in only for a build never offered here.
        let qualifies = |version: &str, dated: i64, or_since: i64| {
            let since = known.offered.since(&offered.name, version);
            let since = since.unwrap_or(or_since);
            self.qualifies(&offered.name, version, since, known.offered) <= known.now
                && self
                    .tracker
                    .reports(known.issues, version, dated)
                    .is_empty()
        };
        let mut choices = Vec::new();
        if qualifies(&offered.version, offered.build_date, known.now) {
            choices.push(Choice::Offered);
        }
        let qualifying = self.archived(members, builds).into_iter().filter(|builds| {
            let listed = builds[0].published;
            let picked = known.picked.is_none_or(|picked| {
                builds
                    .iter()
                    .all(|build| picked.contains(&(build.name.clone(), build.version.clone())))
            });
            picked && qualifies(&builds[0].version, listed, listed)
        });
        choices.extend(qualifying.map(Choice::Archived));
        choices.push(Choice::Stay);
        choices
    }

    /// The older builds of packages built from the same source, newest first:
    /// newer than the first one's installed, had for every member, and not
    /// built again since. A later build of the same version that needs
    /// another exact version of something, as a kernel's module does of the
    /// driver, was made to fit that, and the earlier one still counts.
    fn archived(
        &self,
        members: &[&Node<'_>],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Vec<Vec<ArchivedBuild>> {
        let leader = members[0].offer();
        let Some(installed) = members[0].installed_version() else {
            return Vec::new();
        };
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
        let units: Vec<Vec<&Node<'_>>> = self
            .units(graph, holds)
            .into_iter()
            .filter(|members| !ignored(members))
            .collect();
        let waiting: Vec<&Node<'_>> = units.into_iter().flatten().collect();
        let mut worth: BTreeMap<&str, &Node<'_>> =
            waiting.iter().map(|node| (node.name(), *node)).collect();
        for node in graph.nodes() {
            let waits = holds.contains_key(node.name());
            if waits && waiting.iter().any(|held| node.offered().pins(held.name())) {
                let together = graph.built_together(node);
                if !ignored(&together) {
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

/// What every combination of choices is decided from: the packages
/// `nominated`, what the rules `decided` from them, how `expand` adds to
/// what waits, and the boot `rules`.
struct Walk<'w, E> {
    graph: &'w Graph<'w>,
    nominated: &'w BTreeMap<String, HoldReason>,
    decided: &'w BTreeMap<String, HoldReason>,
    expand: &'w E,
    rules: &'w BootRules,
}

impl<'w, E: Fn(&mut BTreeMap<String, HoldReason>, &Keeps<'_>)> Walk<'w, E> {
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
            })
            .collect();
        Some(Decisions {
            holds,
            archived,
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
    /// has no build that fits. A kernel's module is not among them: its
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
            if members
                .iter()
                .any(|member| self.rules.starts_machine(member))
            {
                return None;
            }
            // Not asked how long they have been out, nor about reports: their
            // pin leaves no other build, and the driver they come with has
            // qualified. Whether they fit the machine, `fits` checks with
            // the rest.
            let follower = self
                .rules
                .archived(&members, builds)
                .iter()
                .filter_map(|from_archive| self.take(&members, from_archive, builds))
                .find(|members| members.iter().all(|member| fits(&member.build)))?;
            followers.extend(follower);
        }
        Some(followers)
    }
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
