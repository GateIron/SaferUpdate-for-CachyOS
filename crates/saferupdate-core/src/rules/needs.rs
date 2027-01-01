// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What has to install with each update for it to install at all, which a
//! person who picks some of them cannot leave out: what its new build needs
//! that no installed one does for, what it conflicts with as installed, and
//! what would lose what it needs once the update installs.

use super::graph::{Build, Graph};
use super::{Rules, foreign};
use crate::plan::{Dependents, ForeignUpdate, HoldReason, Rebuild, Set};
use crate::planner::Relations;
use alpm::{Dep, Depend};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The other updates each needs, by name.
pub(crate) type Needs = BTreeMap<String, BTreeSet<String>>;

/// An installed build, and the update that comes in its place: a new build of
/// it, or of a package that replaces it.
struct Installed<'g> {
    name: &'g str,
    build: &'g Build,
    offered: Option<(&'g str, &'g Build)>,
}

/// The package new to the machine that would come in for a dependency, its
/// version and how it relates to others.
pub(crate) type NewFor<'n> = &'n dyn Fn(&Dep) -> Option<(String, String, Relations)>;

struct Answers<'g> {
    graph: &'g Graph<'g>,
    updates: &'g [ForeignUpdate],
    new: NewFor<'g>,
    /// The installed builds that answer to each name.
    installed: HashMap<&'g str, Vec<Installed<'g>>>,
    /// The update that replaces each installed package, and its build.
    replacing: HashMap<&'g str, (&'g str, &'g Build)>,
}

impl<'g> Answers<'g> {
    fn new(graph: &'g Graph<'g>, updates: &'g [ForeignUpdate], new: NewFor<'g>) -> Self {
        let upgraded = graph.nodes().filter_map(|node| {
            let offered = (node.name(), node.offered());
            Some((node.name(), node.installed()?, Some(offered)))
        });
        let replacing: HashMap<&str, (&str, &Build)> = graph
            .nodes()
            .flat_map(|node| {
                let offered = (node.name(), node.offered());
                node.replaces().iter().map(move |name| (&**name, offered))
            })
            .collect();
        let kept = graph
            .kept()
            .map(|(name, build)| (name, build, replacing.get(name).copied()));
        let mut installed: HashMap<&str, Vec<Installed<'g>>> = HashMap::new();
        for (name, build, offered) in upgraded.chain(kept) {
            for answers_to in build.names(name) {
                installed.entry(answers_to).or_default().push(Installed {
                    name,
                    build,
                    offered,
                });
            }
        }
        Self {
            graph,
            updates,
            new,
            installed,
            replacing,
        }
    }

    fn installed(&self, dependency: &Dep) -> impl Iterator<Item = &Installed<'g>> {
        self.installed
            .get(dependency.name())
            .into_iter()
            .flatten()
            .filter(|installed| installed.build.satisfies(installed.name, dependency))
    }

    /// The update that has what `dependency` asks for.
    fn offered(&self, dependency: &Dep) -> Option<&'g str> {
        self.graph.offered_for(dependency).or_else(|| {
            let mut answering = self.updates.iter().filter(|u| u.answers(dependency));
            answering.next().map(|update| update.name.as_str())
        })
    }

    /// The updates that `dependency` needs, itself or through packages new to
    /// the machine: none when what is installed does for it.
    fn needed(&self, dependency: &Dep) -> BTreeSet<&'g str> {
        let mut needed = BTreeSet::new();
        let mut new = BTreeSet::new();
        let mut next = vec![Depend::new(dependency.to_string())];
        while let Some(dependency) = next.pop() {
            if self.installed(&dependency).next().is_some() {
                continue;
            }
            if let Some(update) = self.offered(&dependency) {
                needed.insert(update);
            } else if let Some((name, version, relations)) = (self.new)(&dependency)
                && new.insert(name.clone())
            {
                needed.extend(self.in_the_way(&name, &Build::offered(&version, &relations)));
                next.extend(relations.depends.into_iter().map(Depend::new));
            }
        }
        needed
    }

    /// The updates that end a conflict between `build`, of `package`, and
    /// something installed.
    fn in_the_way(&self, package: &str, build: &Build) -> BTreeSet<&'g str> {
        let conflict = |name: &str, other: &Build| {
            build.conflicts_with(name, other) || other.conflicts_with(package, build)
        };
        let installed = self.installed.values().flatten();
        installed
            .filter(|other| other.name != package && conflict(other.name, other.build))
            .filter_map(|other| other.offered)
            .filter(|(update, offered)| !conflict(update, offered))
            .map(|(update, _)| update)
            .collect()
    }

    /// The updates that leave an installed build without `dependency`,
    /// which it has now.
    fn breaking(&self, dependency: &Dep) -> Vec<&'g str> {
        let mut breaking = Vec::new();
        for installed in self.installed(dependency) {
            match installed.offered {
                Some((update, offered)) if !offered.satisfies(update, dependency) => {
                    breaking.push(update);
                }
                _ => return Vec::new(),
            }
        }
        if self.offered(dependency).is_some() {
            return Vec::new();
        }
        breaking
    }
}

/// What each update in `graph`, or among the foreign `updates`, needs of
/// the others.
pub(crate) fn needs(graph: &Graph<'_>, updates: &[ForeignUpdate], new: NewFor<'_>) -> Needs {
    let answers = Answers::new(graph, updates, new);
    let mut needs = Needs::new();
    let mut add = |update: &str, needed: &str| {
        if update != needed {
            let needs = needs.entry(update.to_owned()).or_default();
            needs.insert(needed.to_owned());
        }
    };
    for node in graph.nodes() {
        for dependency in node.offered().depends() {
            if node.offered().satisfies(node.name(), dependency) {
                continue;
            }
            for needed in answers.needed(dependency) {
                add(node.name(), needed);
            }
        }
    }
    for node in graph.nodes() {
        for needed in answers.in_the_way(node.name(), node.offered()) {
            add(node.name(), needed);
        }
    }
    for (module, kernel) in graph.modules() {
        add(module.name(), kernel.name());
        add(kernel.name(), module.name());
    }
    let foreign: HashSet<&str> = updates.iter().map(|update| update.name.as_str()).collect();
    let upgraded = graph
        .nodes()
        .filter_map(|node| Some((node.name(), node.installed()?)))
        .chain(graph.kept().filter(|(name, _)| foreign.contains(name)))
        .chain(graph.kept().filter_map(|(name, build)| {
            let (update, _) = answers.replacing.get(name)?;
            Some((*update, build))
        }));
    for (name, build) in upgraded {
        for dependency in build.depends() {
            for breaks in answers.breaking(dependency) {
                add(breaks, name);
            }
        }
    }
    for update in updates {
        for need in update.needs() {
            let dependency = Depend::new(need.as_str());
            for needed in answers.needed(&dependency) {
                add(&update.name, needed);
            }
        }
        let built_for = update.rebuilds().filter_map(Rebuild::built_for);
        for package in built_for.filter(|package| graph.offers(package)) {
            add(package, &update.name);
            if update.installed() == Some(&update.version) {
                add(&update.name, package);
            }
        }
    }
    needs
}

/// The updates that need any of `names`, by `needs`, and those themselves.
pub(crate) fn needing<'n>(
    names: impl IntoIterator<Item = &'n str>,
    needs: &'n Needs,
) -> BTreeSet<String> {
    let mut needed_by: HashMap<&str, Vec<&str>> = HashMap::new();
    for (name, needed) in needs {
        for other in needed {
            needed_by.entry(other).or_default().push(name);
        }
    }
    let mut needing: BTreeSet<&str> = names.into_iter().collect();
    let mut queue: Vec<&str> = needing.iter().copied().collect();
    while let Some(name) = queue.pop() {
        for &other in needed_by.get(name).into_iter().flatten() {
            if needing.insert(other) {
                queue.push(other);
            }
        }
    }
    needing.into_iter().map(str::to_owned).collect()
}

/// What installs only with the programs among the `building` updates that are
/// built again for it, by `needs`, what that is built or released with, and
/// what needs any of it. What shares anything is one. `is_urgent` says whether
/// a library or language installs all the same: never with a kernel, which
/// would lack its module.
pub(crate) fn dependents(
    graph: &Graph<'_>,
    building: &[ForeignUpdate],
    rules: &Rules,
    needs: &Needs,
    is_urgent: impl Fn(&str) -> bool,
) -> Vec<Dependents> {
    let together = together(graph, rules, needs);
    let mut all: Vec<Dependents> = Vec::new();
    for program in building {
        let built_for: Vec<&str> = program
            .rebuilds()
            .filter_map(Rebuild::built_for)
            .filter(|package| graph.offers(package))
            .collect();
        if built_for.is_empty() {
            continue;
        }
        let needed = reached_from(&program.name, needs);
        let needed: BTreeSet<&str> = building
            .iter()
            .filter(|update| needed.contains(update.name.as_str()))
            .map(|update| update.base.as_str())
            .collect();
        let mut dependents = Dependents {
            urgent: built_for.iter().any(|package| is_urgent(package)),
            packages: needing(built_for, &together),
            // One build makes all that is of one source.
            programs: building
                .iter()
                .filter(|update| needed.contains(update.base.as_str()))
                .map(|update| update.name.clone())
                .collect(),
        };
        let (shared, apart) = all.into_iter().partition(|other| {
            !other.packages.is_disjoint(&dependents.packages)
                || !other.programs.is_disjoint(&dependents.programs)
        });
        all = apart;
        for Dependents {
            packages,
            programs,
            urgent,
        } in shared
        {
            dependents.packages.extend(packages);
            dependents.programs.extend(programs);
            dependents.urgent |= urgent;
        }
        all.push(dependents);
    }
    for dependents in &mut all {
        let mut programs = building
            .iter()
            .filter(|update| dependents.programs.contains(&update.name));
        let has_module = programs.any(|program| program.rebuilds().any(|r| r.kernel().is_some()));
        dependents.urgent &= !has_module;
    }
    all
}

/// The updates each is built on, by name, but for those that wait in `waits`:
/// one of those would install before its time, so the programs downloaded are
/// checked against the build kept instead.
pub(crate) fn built_on(
    graph: &Graph<'_>,
    updates: &[ForeignUpdate],
    waits: &BTreeMap<String, HoldReason>,
) -> Needs {
    let mut built_on = Needs::new();
    let mut add = |update: &str, library: &str| {
        if update != library {
            let libraries = built_on.entry(update.to_owned()).or_default();
            libraries.insert(library.to_owned());
        }
    };
    for node in graph.nodes() {
        for dependency in node.offered().depends() {
            for library in graph.built_on(dependency, waits) {
                add(node.name(), library);
            }
        }
    }
    for update in updates {
        for library in foreign::built_on(graph, update, updates, waits) {
            add(&update.name, library);
        }
    }
    built_on
}

/// The updates that install together or not at all: those that need one
/// another, by `needs`, and those built from the same source or released
/// together.
pub(crate) fn sets(
    graph: &Graph<'_>,
    updates: &[ForeignUpdate],
    rules: &Rules,
    needs: &Needs,
) -> Vec<Set> {
    let sources: BTreeMap<&str, &str> = graph
        .nodes()
        .map(|node| (node.name(), node.base()))
        .chain(updates.iter().map(|u| (u.name.as_str(), u.base.as_str())))
        .collect();
    let groups = release_groups(graph, rules);
    let together = together(graph, rules, needs);
    let reached: BTreeMap<&str, BTreeSet<&str>> = together
        .keys()
        .map(|name| (name.as_str(), reached_from(name, &together)))
        .collect();
    let mut sets = Vec::new();
    let mut placed: BTreeSet<&str> = BTreeSet::new();
    for (&name, reaches) in &reached {
        if placed.contains(name) {
            continue;
        }
        let set: Vec<&str> = reaches
            .iter()
            .copied()
            .filter(|other| reached.get(other).is_some_and(|back| back.contains(name)))
            .collect();
        placed.extend(&set);
        if set.len() > 1 {
            sets.push(Set {
                name: common_name(&set, &sources, &groups),
                packages: set.into_iter().map(str::to_owned).collect(),
            });
        }
    }
    sets
}

/// What each update needs of the others, those it is built from the same source
/// as or released together with among them.
pub(crate) fn together(graph: &Graph<'_>, rules: &Rules, needs: &Needs) -> Needs {
    let groups = release_groups(graph, rules);
    let mut together = needs.clone();
    let mut tie = |key: String, name: &str, first: &mut HashMap<String, String>| {
        let first = first.entry(key).or_insert_with(|| name.to_owned());
        if first != name {
            together
                .entry(name.to_owned())
                .or_default()
                .insert(first.clone());
            together
                .entry(first.clone())
                .or_default()
                .insert(name.to_owned());
        }
    };
    let mut first = HashMap::new();
    for node in graph.nodes() {
        tie(format!("source {}", node.base()), node.name(), &mut first);
        for group in &groups[node.name()] {
            tie(format!("group {group}"), node.name(), &mut first);
        }
    }
    together
}

/// The groups each update is released in.
fn release_groups<'g>(graph: &'g Graph<'_>, rules: &Rules) -> BTreeMap<&'g str, Vec<&'g str>> {
    graph
        .nodes()
        .map(|node| {
            let groups = node.offer().relations.groups.iter().map(String::as_str);
            let released = groups.filter(|group| rules.is_release_group(group));
            (node.name(), released.collect())
        })
        .collect()
}

/// `start` and everything it needs, and what that needs.
fn reached_from<'n>(start: &'n str, needs: &'n Needs) -> BTreeSet<&'n str> {
    let mut reached = BTreeSet::from([start]);
    let mut queue = vec![start];
    while let Some(name) = queue.pop() {
        for needed in needs.get(name).into_iter().flatten() {
            if reached.insert(needed) {
                queue.push(needed);
            }
        }
    }
    reached
}

/// What the packages of `set` are all built from, a 32-bit build of it
/// counting as the same, or the group they are all released in.
fn common_name(
    set: &[&str],
    sources: &BTreeMap<&str, &str>,
    groups: &BTreeMap<&str, Vec<&str>>,
) -> Option<String> {
    let source = |name: &str| {
        let source = sources.get(name).copied()?;
        Some(source.strip_prefix("lib32-").unwrap_or(source))
    };
    let first = source(set[0])?;
    if set.iter().all(|name| source(name) == Some(first)) {
        return Some(first.to_owned());
    }
    let released_in = |group: &&&str| {
        set.iter().all(|name| {
            groups
                .get(name)
                .is_some_and(|groups| groups.contains(group))
        })
    };
    let group = groups.get(set[0])?.iter().find(released_in)?;
    Some((*group).to_owned())
}
