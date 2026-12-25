// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The walkback: a boot package that waits gives way to the newest build in
//! CachyOS's archive that has been out long enough, with no report, and is
//! newer than the one installed, together with every package built from the
//! same source. Builds are chosen so that each one's dependencies hold, and
//! so does every other package's on them, installed or offered: an NVIDIA
//! module requires its exact driver version, so a kernel gives way only to a
//! build whose module fits the driver that will be installed.

use super::boot::BootRules;
use super::days;
use super::graph::{Build, Graph, Node};
use crate::plan::{ArchivedBuild, HoldReason};
use crate::sources::{Archive, Issue};
use alpm::{Dep, vercmp};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A boot package that waits, first, with the packages built from the same
/// source, and the archived builds that could install in their place,
/// newest first, each a build for every member.
struct Unit<'g, 'a> {
    members: Vec<&'g Node<'a>>,
    candidates: Vec<Vec<ArchivedBuild>>,
}

impl BootRules {
    /// The archived builds to install in place of the boot packages that
    /// wait: for each, the newest that fits with the others, or none, when
    /// it stays as it is.
    pub(super) fn walk_back(
        &self,
        graph: &Graph<'_>,
        holds: &BTreeMap<String, HoldReason>,
        issues: &[Issue],
        archive: &mut dyn Archive,
        now: i64,
    ) -> Vec<ArchivedBuild> {
        let units: Vec<Unit<'_, '_>> = self
            .units(graph, holds)
            .into_iter()
            .map(|members| Unit {
                candidates: self.candidates(&members, issues, archive, now),
                members,
            })
            .collect();
        let mut builds = ArchivedBuilds {
            archive,
            read: HashMap::new(),
        };
        // In order of preference: the first unit's newest build first, and
        // staying last. Staying everywhere always fits, so this ends.
        let options: Vec<usize> = units.iter().map(|unit| unit.candidates.len() + 1).collect();
        let mut choice = vec![0; units.len()];
        loop {
            let chosen: Vec<(&Node<'_>, &ArchivedBuild)> = units
                .iter()
                .zip(&choice)
                .filter_map(|(unit, &index)| {
                    unit.candidates.get(index).map(|builds| (unit, builds))
                })
                .flat_map(|(unit, builds)| unit.members.iter().copied().zip(builds))
                .collect();
            if fits(graph, holds, &chosen, &mut builds) {
                return chosen.into_iter().map(|(_, build)| build.clone()).collect();
            }
            if !next(&mut choice, &options) {
                return Vec::new();
            }
        }
    }

    /// The boot packages that wait, each with the packages built from the
    /// same source: the packages named first, in that order, then the
    /// kernels.
    fn units<'g, 'a>(
        &self,
        graph: &'g Graph<'a>,
        holds: &BTreeMap<String, HoldReason>,
    ) -> Vec<Vec<&'g Node<'a>>> {
        let mut leaders: Vec<&Node<'a>> = graph
            .nodes()
            .filter(|node| self.starts_machine(node) && holds.contains_key(node.name()))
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
            .map(|leader| {
                let base = &leader.offer().relations.base;
                let siblings = graph.nodes().filter(|node| {
                    &node.offer().relations.base == base && node.name() != leader.name()
                });
                std::iter::once(leader).chain(siblings).collect::<Vec<_>>()
            })
            .filter(|members| {
                members
                    .iter()
                    .all(|member| holds.contains_key(member.name()))
            })
            .collect()
    }

    /// The archived builds that could install in place of a unit, newest
    /// first: newer than the one installed, out long enough, with no
    /// report, and kept for every member.
    fn candidates(
        &self,
        members: &[&Node<'_>],
        issues: &[Issue],
        archive: &mut dyn Archive,
        now: i64,
    ) -> Vec<Vec<ArchivedBuild>> {
        let leader = members[0];
        let repository = &leader.offer().package.repository;
        let Some(installed) = leader.installed_version() else {
            return Vec::new();
        };
        if !self.archive.repositories.contains(repository) {
            return Vec::new();
        }
        let Ok(kept) = members
            .iter()
            .map(|member| archive.builds(repository, member.name()))
            .collect::<Result<Vec<_>, _>>()
        else {
            return Vec::new();
        };
        let mut qualifying: Vec<&ArchivedBuild> = kept[0]
            .iter()
            .filter(|build| {
                vercmp(build.version.as_str(), installed) == Ordering::Greater
                    && build.published + days(self.wait_days) <= now
                    && self.tracker.reports(issues, &build.version).is_empty()
            })
            .collect();
        qualifying.sort_by(|a, b| vercmp(b.version.as_str(), a.version.as_str()));
        qualifying
            .into_iter()
            .filter_map(|build| {
                kept.iter()
                    .map(|builds| {
                        builds
                            .iter()
                            .find(|kept| kept.version == build.version)
                            .cloned()
                    })
                    .collect()
            })
            .collect()
    }
}

/// How archived builds relate to other packages, read from the archive once
/// each.
struct ArchivedBuilds<'s> {
    archive: &'s mut dyn Archive,
    read: HashMap<String, Option<Build>>,
}

impl ArchivedBuilds<'_> {
    /// Reads `build`, unless it was read before. False when it cannot be.
    fn read(&mut self, build: &ArchivedBuild) -> bool {
        let Self { archive, read } = self;
        read.entry(build.url.clone())
            .or_insert_with(|| {
                let relations = archive.relations(build).ok()?;
                Some(Build::archived(&build.version, &relations))
            })
            .is_some()
    }

    /// `build`, once read.
    fn get(&self, build: &ArchivedBuild) -> Option<&Build> {
        self.read.get(&build.url)?.as_ref()
    }
}

/// Whether the chosen builds fit with everything on the machine once the
/// upgrade is done, installed packages it keeps included: each one's
/// dependencies hold, and so does every other package's dependency on what
/// they replace.
fn fits(
    graph: &Graph<'_>,
    holds: &BTreeMap<String, HoldReason>,
    chosen: &[(&Node<'_>, &ArchivedBuild)],
    builds: &mut ArchivedBuilds<'_>,
) -> bool {
    if !chosen.iter().all(|(_, build)| builds.read(build)) {
        return false;
    }
    let replaced: HashSet<&str> = chosen.iter().map(|(node, _)| node.name()).collect();
    let mut after: Vec<(&str, &Build)> = graph
        .nodes()
        .filter(|node| !replaced.contains(node.name()))
        .filter_map(|node| Some((node.name(), node.after(holds.contains_key(node.name()))?)))
        .chain(graph.kept())
        .collect();
    let others = after.len();
    after.extend(
        chosen
            .iter()
            .filter_map(|(node, build)| Some((node.name(), builds.get(build)?))),
    );
    let mut providers: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, (name, build)) in after.iter().enumerate() {
        for answers_to in build.names(name) {
            providers.entry(answers_to).or_default().push(index);
        }
    }
    // A dependency nothing on the machine answers to is new to it, which
    // installing the build brings in from the repositories, or fails to.
    let holds_for = |dependency: &Dep| {
        providers.get(dependency.name()).is_none_or(|indices| {
            indices.iter().any(|&index| {
                let (name, build) = after[index];
                build.satisfies(name, dependency)
            })
        })
    };
    let (others, chosen_builds) = after.split_at(others);
    if !chosen_builds
        .iter()
        .all(|(_, build)| build.depends().iter().all(|depend| holds_for(depend)))
    {
        return false;
    }
    let mut affected: HashSet<&str> = HashSet::new();
    for ((node, _), (name, build)) in chosen.iter().zip(chosen_builds) {
        affected.extend(build.names(name));
        if let Some(before) = node.after(holds.contains_key(node.name())) {
            affected.extend(before.names(name));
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
/// fastest. False after the last.
fn next(choice: &mut [usize], options: &[usize]) -> bool {
    for (index, &count) in choice.iter_mut().zip(options).rev() {
        *index += 1;
        if *index < count {
            return true;
        }
        *index = 0;
    }
    false
}
