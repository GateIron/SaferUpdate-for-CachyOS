// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The walkback: the boot packages that wait take, together, the newest
//! builds that qualify and fit. A build qualifies when it has been out long
//! enough, with no report: the one offered, when only another package held
//! it back, or one in CachyOS's archive newer than the one installed, with
//! every package built from the same source. The builds fit when every
//! dependency on the machine holds once the upgrade is done, and the rules,
//! applied again to what still waits, hold none of those that install. An
//! NVIDIA module requires its exact driver version, so a kernel takes a
//! build whose module fits the driver installed with it.
//!
//! The packages named in the rules choose first, then the kernels: the
//! driver takes its newest build that every kernel has a build to fit, and
//! each kernel the newest build that fits that driver. Each package has at
//! most five choices (the build offered, the archive's last three, and
//! staying), so the driver and two kernels make at most 125 combinations;
//! they are tried in that order of preference, and the first that fits is
//! taken.

use super::Decisions;
use super::boot::BootRules;
use super::graph::{Build, Graph, Keeps, Node};
use crate::plan::{ArchivedBuild, HoldReason};
use crate::planner::Replacement;
use crate::sources::{Archive, Issue};
use alpm::{Dep, vercmp};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

/// A boot package that waits, first, with the packages built from the same
/// source, and what they could install, in order of preference.
struct Unit<'g, 'a> {
    members: Vec<&'g Node<'a>>,
    choices: Vec<Choice>,
}

/// What a unit can install.
enum Choice {
    /// The builds offered, which wait no longer.
    Offered,
    /// Older builds from the archive, one for each member, in place of
    /// those offered.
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
        issues: &[Issue],
        archive: &mut dyn Archive,
        now: i64,
    ) -> Decisions {
        let mut decided = nominated.clone();
        expand(&mut decided, &Keeps::new());
        let units: Vec<Unit<'_, '_>> = self
            .units(graph, &decided)
            .into_iter()
            .map(|members| Unit {
                choices: self.choices(&members, issues, archive, now),
                members,
            })
            .collect();
        let mut builds = ArchivedBuilds {
            archive,
            read: HashMap::new(),
        };
        let walk = Walk {
            graph,
            nominated,
            decided: &decided,
            expand: &expand,
            named: &self.packages,
        };
        // In order of preference, the first unit's turning slowest, up to
        // staying everywhere, which is what the rules decided without the
        // walkback.
        let counts: Vec<usize> = units.iter().map(|unit| unit.choices.len()).collect();
        let stays: Vec<usize> = counts.iter().map(|count| count - 1).collect();
        let mut choice = vec![0; units.len()];
        while choice != stays {
            let chosen: Vec<(&Unit<'_, '_>, &Choice)> = units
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
    fn units<'g, 'a>(
        &self,
        graph: &'g Graph<'a>,
        holds: &BTreeMap<String, HoldReason>,
    ) -> Vec<Vec<&'g Node<'a>>> {
        // A driver that no longer supports the machine's card waits
        // whatever its build.
        let mut leaders: Vec<&Node<'a>> = graph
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

    /// What a unit could install, in order of preference: the builds
    /// offered, when they qualify; the archived builds that qualify, newest
    /// first; and staying.
    fn choices(
        &self,
        members: &[&Node<'_>],
        issues: &[Issue],
        archive: &mut dyn Archive,
        now: i64,
    ) -> Vec<Choice> {
        let offered = &members[0].offer().package;
        let mut choices = Vec::new();
        if self.qualifies(&offered.version, offered.build_date, issues, now) {
            choices.push(Choice::Offered);
        }
        let archived = self.archived(members, issues, archive, now);
        choices.extend(archived.into_iter().map(Choice::Archived));
        choices.push(Choice::Stay);
        choices
    }

    /// The archived builds that could install in place of a unit, newest
    /// first: newer than the one installed, qualifying, and kept for every
    /// member.
    fn archived(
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
        // The archive's date stands for an archived build's release, in its
        // wait and in which series reports were opened after it.
        let mut qualifying: Vec<&ArchivedBuild> = kept[0]
            .iter()
            .filter(|build| {
                vercmp(build.version.as_str(), installed) == Ordering::Greater
                    && self.qualifies(&build.version, build.published, issues, now)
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
    /// `build`, read from the archive unless it was before, or none when it
    /// cannot be.
    fn read(&mut self, build: &ArchivedBuild) -> Option<&Build> {
        let Self { archive, read } = self;
        read.entry(build.url.clone())
            .or_insert_with(|| {
                let relations = archive.relations(build).ok()?;
                Some(Build::archived(&build.version, &relations))
            })
            .as_ref()
    }
}

/// What every combination of choices is decided from: the packages
/// `nominated`, what the rules `decided` from them, how `expand` adds to
/// what waits, and the packages `named` in the rules.
struct Walk<'w, E> {
    graph: &'w Graph<'w>,
    nominated: &'w BTreeMap<String, HoldReason>,
    decided: &'w BTreeMap<String, HoldReason>,
    expand: &'w E,
    named: &'w [String],
}

impl<E: Fn(&mut BTreeMap<String, HoldReason>, &Keeps<'_>)> Walk<'_, E> {
    /// What the rules decide when each unit takes its choice in `chosen`,
    /// or nothing when that does not fit. A unit that takes the builds
    /// offered waits no longer, nor does what waited only for it; the
    /// others wait as decided, keeping any archived builds chosen in place
    /// of the installed ones. Each archived build is listed with what its
    /// unit needs of the packages named, so a kernel's says which driver its
    /// module fits.
    fn decide(
        &self,
        chosen: &[(&Unit<'_, '_>, &Choice)],
        builds: &mut ArchivedBuilds<'_>,
    ) -> Option<Decisions> {
        let mut holds = self.nominated.clone();
        let mut released = Vec::new();
        let mut archived = Vec::new();
        for &(unit, choice) in chosen {
            match choice {
                Choice::Offered => {
                    released.extend(unit.members.iter().copied());
                    continue;
                }
                Choice::Archived(from_archive) => {
                    let read = unit
                        .members
                        .iter()
                        .zip(from_archive)
                        .map(|(&member, kept)| Some((member, kept, builds.read(kept)?.clone())))
                        .collect::<Option<Vec<_>>>()?;
                    let mut fits: Vec<String> = read
                        .iter()
                        .flat_map(|(_, _, build)| build.depends())
                        .filter(|dependency| {
                            self.named.iter().any(|name| name == dependency.name())
                        })
                        .map(ToString::to_string)
                        .collect();
                    fits.sort();
                    fits.dedup();
                    archived.extend(
                        read.into_iter()
                            .map(|(member, kept, build)| (member, kept, build, fits.clone())),
                    );
                }
                Choice::Stay => {}
            }
            for member in &unit.members {
                let name = member.name();
                let reason = self
                    .decided
                    .get(name)
                    .expect("a unit is made only of packages the rules decided wait");
                holds
                    .entry(name.to_owned())
                    .or_insert_with(|| reason.clone());
            }
        }
        let keeps: Keeps<'_> = archived
            .iter()
            .map(|(node, _, build, _)| (node.name(), build))
            .collect();
        (self.expand)(&mut holds, &keeps);
        if released.iter().any(|node| holds.contains_key(node.name())) {
            return None;
        }
        let changed: Vec<(&Node<'_>, &Build)> = archived
            .iter()
            .map(|(node, _, build, _)| (*node, build))
            .chain(released.iter().map(|&node| (node, node.offered())))
            .collect();
        if !fits(self.graph, &holds, &changed) {
            return None;
        }
        let archived = archived
            .iter()
            .map(|(_, kept, build, fits)| Replacement {
                build: (*kept).clone(),
                provides: build.provides().iter().map(ToString::to_string).collect(),
                fits: fits.clone(),
            })
            .collect();
        Some(Decisions {
            holds,
            archived,
            warnings: Vec::new(),
        })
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
    let (others, changed_builds) = after.split_at(after.len() - changed.len());
    if !changed_builds
        .iter()
        .all(|(_, build)| build.depends().iter().all(|depend| holds_for(depend)))
    {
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
