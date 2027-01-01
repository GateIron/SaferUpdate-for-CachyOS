// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The packages an upgrade offers and the installed ones it keeps, with their
//! relations read as libalpm reads them, and what waits with a package that
//! waits.

use super::Deciding;
use crate::kept::Kept as KeptBuilds;
use crate::offered::Release;
use crate::plan::HoldReason;
use crate::planner::{InstalledBuild, Kept, KernelFiles, Offer, Relations};
use alpm::{Dep, DepModVer, Depend, Version};
use alpm_utils::depends::satisfies;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::iter;

/// What an upgrade offers, in order of name, and the installed packages it
/// keeps as they are.
pub(crate) struct Graph<'a> {
    nodes: Vec<Node<'a>>,
    kept: Vec<(&'a str, Build)>,
    /// Those of `kept` with modules of an installed kernel.
    kept_modules: Vec<(&'a Kept, Build)>,
    /// Those that a repository has.
    ready_built: Vec<ReadyBuilt<'a>>,
    /// What is offered that goes with those: they, and what requires them, or
    /// what they require, at an exact version.
    parts: BTreeSet<&'a str>,
    /// Who answers to each name, by its own or by one it provides.
    providers: HashMap<String, Vec<Provider>>,
}

/// An index in `nodes`, for a new build, or in `kept`.
#[derive(Clone, Copy)]
enum Provider {
    Offered(usize),
    Kept(usize),
}

pub(super) struct Node<'a> {
    offer: &'a Offer,
    offered: Build,
    installed: Option<Build>,
}

/// What waits with a package that waits, of what depends on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ties {
    /// What is built on it, as [`Graph::ties`] tells.
    BuiltOn,
    /// Only what says it needs the new build.
    Needing,
}

/// The builds packages that wait keep in place of their installed ones, by
/// name: older builds from the archive.
pub(super) type Keeps<'b> = HashMap<&'b str, &'b Build>;

#[derive(Clone)]
pub(super) struct Build {
    version: Version,
    depends: Vec<Depend>,
    provides: Vec<Depend>,
    conflicts: Vec<Depend>,
    kernels: KernelFiles,
}

/// An installed package with ready-built modules of installed kernels that it
/// needs at no version, as Arch's `nvidia-open` needs `linux`, though each
/// build of it is made for one build of its kernel: only its files tell which.
pub(super) struct ReadyBuilt<'a> {
    pub(super) name: &'a str,
    /// The packages of those kernels, but for one offered in the same version
    /// from the same source, which is made with it.
    pub(super) kernels: Vec<&'a str>,
}

impl ReadyBuilt<'_> {
    /// Whether it is `module`, with modules for `kernel`.
    fn ties(&self, module: &str, kernel: &str) -> bool {
        self.name == module && self.kernels.contains(&kernel)
    }
}

impl<'a> Graph<'a> {
    /// `waiting` says what of the builds offered was downloaded already, which
    /// tells the kernels they are for: a repository does not.
    pub(crate) fn new(offers: &'a [Offer], kept: &'a [Kept], waiting: &KeptBuilds) -> Self {
        let mut nodes: Vec<Node<'a>> = offers
            .iter()
            .map(|offer| Node::new(offer, waiting))
            .collect();
        nodes.sort_by(|a, b| a.name().cmp(b.name()));
        let kept_modules = kept
            .iter()
            .filter(|kept| !kept.modules.is_empty())
            .map(|kept| (kept, Build::installed(&kept.build)))
            .collect();
        let kept: Vec<(&'a str, Build)> = kept
            .iter()
            .map(|kept| (kept.name.as_str(), Build::installed(&kept.build)))
            .collect();
        let mut providers: HashMap<String, Vec<Provider>> = HashMap::new();
        let offered = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.name(), &node.offered, Provider::Offered(index)));
        let installed = kept
            .iter()
            .enumerate()
            .map(|(index, (name, build))| (*name, build, Provider::Kept(index)));
        for (name, build, provider) in offered.chain(installed) {
            for answers_to in build.names(name) {
                providers
                    .entry(answers_to.to_owned())
                    .or_default()
                    .push(provider);
            }
        }
        let mut graph = Self {
            nodes,
            kept,
            kept_modules,
            ready_built: Vec::new(),
            parts: BTreeSet::new(),
            providers,
        };
        graph.ready_built = graph.find_ready_built();
        graph.parts = graph.find_parts();
        graph
    }

    pub(super) fn nodes(&self) -> impl Iterator<Item = &Node<'a>> {
        self.nodes.iter()
    }

    pub(super) fn node(&self, package: &str) -> Option<&Node<'a>> {
        let found = self
            .nodes
            .binary_search_by(|node| node.name().cmp(package))
            .ok()?;
        Some(&self.nodes[found])
    }

    /// The installed build of `package`.
    fn installed(&self, package: &str) -> Option<&Build> {
        if let Some(node) = self.node(package) {
            return node.installed();
        }
        let mut kept = self.kept();
        kept.find(|(name, _)| *name == package)
            .map(|(_, build)| build)
    }

    /// The build of `package` there is once the upgrade is done, with `holds`
    /// waiting: the one it keeps, from `keeps` or else the installed one, if
    /// it waits.
    pub(super) fn after<'b>(
        &'b self,
        package: &str,
        holds: &BTreeMap<String, HoldReason>,
        keeps: &Keeps<'b>,
    ) -> Option<&'b Build> {
        if let Some(kept) = keeps.get(package) {
            return Some(kept);
        }
        match self.node(package) {
            Some(node) if !holds.contains_key(package) => Some(node.offered()),
            _ => self.installed(package),
        }
    }

    /// `node`, then the other packages offered from its source.
    pub(super) fn built_together<'g>(&'g self, node: &'g Node<'a>) -> Vec<&'g Node<'a>> {
        let siblings = self
            .nodes()
            .filter(|other| other.base() == node.base() && other.name() != node.name());
        std::iter::once(node).chain(siblings).collect()
    }

    /// Whether what waits in `holds` was built with something that does not
    /// wait, and does when nobody picks.
    pub(crate) fn splits_a_source(
        &self,
        holds: &BTreeMap<String, HoldReason>,
        deciding: Deciding<'_>,
    ) -> bool {
        let (waits, installs): (Vec<_>, Vec<_>) = self
            .nodes()
            .partition(|node| holds.contains_key(node.name()));
        let mut waiting: HashMap<&str, Vec<&Node<'a>>> = HashMap::new();
        for node in waits {
            waiting.entry(node.base()).or_default().push(node);
        }
        installs.into_iter().any(|node| {
            let mut others = waiting.get(node.base()).into_iter().flatten();
            others.any(|other| !deciding.leaves(node.name(), other.name()))
        })
    }

    pub(super) fn kept(&self) -> impl Iterator<Item = (&'a str, &Build)> {
        self.kept.iter().map(|(name, build)| (*name, build))
    }

    /// Holds each kernel with an installed module built for the build of it
    /// installed now, until the module has a new build too, and what would
    /// leave a ready-built module that does not load. One no repository has
    /// holds none here: what is to be built again is found with the updates
    /// from the AUR.
    fn hold_for_modules(&self, holds: &mut BTreeMap<String, HoldReason>, keeps: &Keeps<'_>) {
        for module in &self.ready_built {
            let parted = self.parted(module, holds, keeps);
            holds.extend(parted.map(|(node, reason)| (node.name().to_owned(), reason)));
        }
        for (module, build) in &self.kept_modules {
            if module.foreign {
                continue;
            }
            for kernel in self.nodes().filter(|node| node.offer.kernel) {
                let is_ready_built = self.is_ready_built_for(&module.name, kernel.name());
                if build.needs_any(kernel.name()) && !is_ready_built {
                    holds.entry(kernel.name().to_owned()).or_insert_with(|| {
                        HoldReason::NeededByHeld {
                            waits_for: module.name.clone(),
                            dependency: kernel.name().to_owned(),
                        }
                    });
                }
            }
        }
    }

    /// Whether an installed package that no repository has gives `kernel` a
    /// module. It need not say that it needs that kernel.
    pub(super) fn has_foreign_module(&self, kernel: &str) -> bool {
        self.kept_modules
            .iter()
            .any(|(module, _)| module.foreign && module.modules.contains(kernel))
    }

    /// The installed packages of ready-built modules that a repository has.
    pub(super) fn ready_built(&self) -> &[ReadyBuilt<'a>] {
        &self.ready_built
    }

    pub(super) fn is_ready_built(&self, package: &str) -> bool {
        self.ready_built.iter().any(|module| module.name == package)
    }

    /// Whether `package` is offered and installs only as one of a set with
    /// ready-built modules. What is built with a kernel goes by that.
    pub(super) fn is_part(&self, package: &str) -> bool {
        self.parts.contains(package)
    }

    fn find_parts(&self) -> BTreeSet<&'a str> {
        let modules = self.ready_built.iter().map(|module| module.name);
        let mut tied: BTreeSet<&str> = modules.clone().collect();
        for module in modules {
            let builds = [self.installed(module), self.node(module).map(Node::offered)];
            tied.extend(builds.into_iter().flatten().flat_map(Build::pinned));
        }
        let parts = self.nodes().filter(|node| {
            self.is_ready_built(node.name())
                || node.offered().pinned().any(|name| tied.contains(name))
                    && !self
                        .built_together(node)
                        .iter()
                        .any(|other| other.offer.kernel)
        });
        parts.map(Node::name).collect()
    }

    fn is_ready_built_for(&self, module: &str, kernel: &str) -> bool {
        self.ready_built
            .iter()
            .any(|ready| ready.ties(module, kernel))
    }

    fn find_ready_built(&self) -> Vec<ReadyBuilt<'a>> {
        let foreign = self.kept_modules.iter().filter(|(kept, _)| kept.foreign);
        let foreign: BTreeSet<&str> = foreign.map(|(kept, _)| kept.name.as_str()).collect();
        let installed: Vec<(&'a str, &Build)> = self
            .nodes()
            .filter_map(|node| Some((node.name(), node.installed()?)))
            .chain(self.kept())
            .filter(|(name, _)| !foreign.contains(name))
            .collect();
        let made_together = |module: &str, kernel: &str| {
            let offers = self.node(module).zip(self.node(kernel));
            offers.is_some_and(|(module, kernel)| {
                let version = |node: &Node<'a>| &node.offer().package.version;
                module.base() == kernel.base() && version(module) == version(kernel)
            })
        };
        let is_made_for = |(module, build): (&str, &Build), (kernel, of_kernel): (&str, &Build)| {
            of_kernel.kernels.kernel.is_some()
                && !build.pins(kernel)
                && (build.needs_any(kernel) || build.kernels.fit(&of_kernel.kernels))
                && !made_together(module, kernel)
        };
        installed
            .iter()
            .filter(|(_, build)| !build.kernels.modules.is_empty())
            .filter_map(|&module| {
                let kernels = installed
                    .iter()
                    .filter(|&&kernel| is_made_for(module, kernel));
                let kernels: Vec<&'a str> = kernels.map(|&(kernel, _)| kernel).collect();
                let name = module.0;
                (!kernels.is_empty()).then_some(ReadyBuilt { name, kernels })
            })
            .collect()
    }

    /// Whether `module` loads with each of its kernels once the upgrade is
    /// done, with `holds` waiting and the older builds in `keeps`. Where
    /// neither it nor they change, the upgrade has no part in it. A build whose
    /// file was not read fits none.
    pub(super) fn loads(
        &self,
        module: &ReadyBuilt<'a>,
        holds: &BTreeMap<String, HoldReason>,
        keeps: &Keeps<'_>,
    ) -> bool {
        let changes = |name: &&str| {
            keeps.contains_key(name) || self.offers(name) && !holds.contains_key(*name)
        };
        if !std::iter::once(&module.name)
            .chain(&module.kernels)
            .any(changes)
        {
            return true;
        }
        let build = self.after(module.name, holds, keeps);
        build.is_some_and(|build| self.has_modules_for(build, module, holds, keeps))
    }

    /// Whether `build`, of `module`, loads with each of its kernels once the
    /// upgrade is done.
    pub(super) fn has_modules_for(
        &self,
        build: &Build,
        module: &ReadyBuilt<'a>,
        holds: &BTreeMap<String, HoldReason>,
        keeps: &Keeps<'_>,
    ) -> bool {
        module.kernels.iter().all(|kernel| {
            let kernel = self.after(kernel, holds, keeps);
            kernel.is_some_and(|kernel| build.kernels.fit(&kernel.kernels))
        })
    }

    /// What has to wait, with why, for `module` to load: it or its kernels,
    /// where the one offered loads with what the other has now, or else all of
    /// them.
    fn parted(
        &self,
        module: &ReadyBuilt<'a>,
        holds: &BTreeMap<String, HoldReason>,
        keeps: &Keeps<'_>,
    ) -> impl Iterator<Item = (&Node<'a>, HoldReason)> + use<'_, 'a> {
        let installing = |name: &str| self.node(name).filter(|_| !holds.contains_key(name));
        let itself = installing(module.name).map(|node| {
            let held = module
                .kernels
                .iter()
                .find(|name| holds.contains_key(**name));
            let kernel = held.unwrap_or(&module.kernels[0]);
            let reason = HoldReason::DependsOnHeld {
                waits_for: (*kernel).to_owned(),
                dependency: (*kernel).to_owned(),
            };
            (node, reason)
        });
        let kernels = module.kernels.iter().filter_map(|name| installing(name));
        let kernels = kernels.map(|node| {
            let reason = HoldReason::NeededByHeld {
                waits_for: module.name.to_owned(),
                dependency: node.name().to_owned(),
            };
            (node, reason)
        });
        let itself: Vec<_> = itself.into_iter().collect();
        let kernels: Vec<_> = kernels.collect();
        let all: Vec<_> = itself.iter().chain(&kernels).cloned().collect();
        let loads_without = |waiting: &[(&Node<'a>, HoldReason)]| {
            let mut holds = holds.clone();
            let waiting = waiting.iter();
            holds.extend(waiting.map(|(node, reason)| (node.name().to_owned(), reason.clone())));
            self.loads(module, &holds, keeps)
        };
        let enough = [Vec::new(), itself, kernels].into_iter();
        let mut enough = enough.filter(|waiting| loads_without(waiting));
        enough.next().unwrap_or(all).into_iter()
    }

    /// Each package offered with modules for a kernel that is offered too,
    /// and that kernel: the modules of one build load only with the kernel
    /// of the same time, though they need it at no version.
    pub(super) fn modules(&self) -> impl Iterator<Item = (&Node<'a>, &Node<'a>)> {
        let modules = self.nodes().filter(|node| node.offer.modules);
        modules.flat_map(|module| {
            self.nodes()
                .filter(|kernel| module.is_built_for(kernel))
                .map(move |kernel| (module, kernel))
        })
    }

    /// Those of [`Self::modules`] whose files do not tell which build of the
    /// kernel they are for.
    fn untold_modules(&self) -> Vec<(&Node<'a>, &Node<'a>)> {
        self.modules()
            .filter(|(module, kernel)| !self.is_ready_built_for(module.name(), kernel.name()))
            .collect()
    }

    /// Holds every package that does not wait yet, for `reason`.
    pub(super) fn hold_all(
        &self,
        holds: &mut BTreeMap<String, HoldReason>,
        reason: impl Fn(&Node<'a>) -> HoldReason,
    ) {
        for node in &self.nodes {
            holds
                .entry(node.name().to_owned())
                .or_insert_with(|| reason(node));
        }
    }

    /// Adds to `holds` what waits with each package in it, until nothing more
    /// does: the rest of its release (built from the same source, or in the
    /// same release group), a module with the kernel it is built for, every
    /// package whose new build is built on it, as `deciding` counts them, and every
    /// package whose upgrade the build it keeps, from `keeps` or else the
    /// installed one, would no longer fit. Each names the package it waits for.
    /// What the package manager cannot install may wait for good, so the rest
    /// of its release group does not wait with it.
    /// What is ignored may never install, so of what is built on it only what
    /// needs its new build waits. A kernel waits, too, while a module for it
    /// has no new build.
    pub(super) fn expand(
        &self,
        holds: &mut BTreeMap<String, HoldReason>,
        keeps: &Keeps<'_>,
        deciding: Deciding<'_>,
        is_release_group: impl Fn(&str) -> bool,
    ) {
        self.hold_for_modules(holds, keeps);
        let mut by_base: HashMap<&str, Vec<&Node<'a>>> = HashMap::new();
        let mut by_group: HashMap<&str, Vec<&Node<'a>>> = HashMap::new();
        let mut by_name: HashMap<&str, &Node<'a>> = HashMap::new();
        let mut dependents: HashMap<&str, Vec<(&Node<'a>, &Depend)>> = HashMap::new();
        for node in &self.nodes {
            by_base.entry(node.base()).or_default().push(node);
            for group in &node.offer.relations.groups {
                by_group.entry(group).or_default().push(node);
            }
            by_name.insert(node.name(), node);
            for dependency in &node.offered.depends {
                dependents
                    .entry(dependency.name())
                    .or_default()
                    .push((node, dependency));
            }
        }
        let modules = self.untold_modules();
        let reason = |name: &str| holds.get(name);
        let (mut refused, mut queue): (VecDeque<_>, VecDeque<_>) = self
            .nodes
            .iter()
            .filter(|node| holds.contains_key(node.name()))
            .partition(|node| HoldReason::comes_of_refusal(node.name(), reason));
        loop {
            // The others first, as more waits with them.
            let is_refused = queue.is_empty();
            let Some(held) = queue.pop_front().or_else(|| refused.pop_front()) else {
                break;
            };
            let waits_for = || held.name().to_owned();
            let is_ignored = holds.get(held.name()) == Some(&HoldReason::Ignored);
            let same_source = by_base[held.base()].iter().map(|&node| {
                let reason = HoldReason::SameSource {
                    waits_for: waits_for(),
                };
                (node, reason)
            });
            let same_group = held
                .offer
                .relations
                .groups
                .iter()
                .filter(|group| !is_refused && is_release_group(group))
                .flat_map(|group| {
                    by_group[group.as_str()].iter().map(|&node| {
                        let reason = HoldReason::SameGroup {
                            waits_for: waits_for(),
                            group: group.clone(),
                        };
                        (node, reason)
                    })
                });
            let built_on_it = held
                .offered
                .names(held.name())
                .filter_map(|name| dependents.get(name))
                .flatten()
                // A module waits with its kernel where it would not load.
                .filter(|(node, _)| !self.is_ready_built_for(node.name(), held.name()))
                .filter(|(_, dependency)| match deciding.ties() {
                    Ties::BuiltOn if !is_ignored => self.ties(held, dependency, holds, keeps),
                    _ => self.needs_new_build(held, dependency, holds, keeps),
                })
                .map(|&(node, dependency)| {
                    let reason = HoldReason::DependsOnHeld {
                        waits_for: waits_for(),
                        dependency: dependency.to_string(),
                    };
                    (node, reason)
                });
            let with_ready_built = self
                .ready_built
                .iter()
                .filter(|module| {
                    module.name == held.name() || module.kernels.contains(&held.name())
                })
                .flat_map(|module| self.parted(module, holds, keeps));
            let kept = keeps.get(held.name()).copied().or(held.installed());
            let kept_needs = needed_by_kept(held, kept, &by_name);
            let released_with_it = same_source
                .chain(same_group)
                .filter(|(node, _)| !deciding.leaves(node.name(), held.name()));
            let links: Vec<_> = released_with_it
                .chain(with_modules(held, &modules))
                .chain(with_ready_built)
                .chain(built_on_it)
                .chain(kept_needs)
                .collect();
            for (node, reason) in links {
                if !holds.contains_key(node.name()) {
                    holds.insert(node.name().to_owned(), reason);
                    let queue = if is_refused { &mut refused } else { &mut queue };
                    queue.push_back(node);
                }
            }
        }
    }

    /// Whether a package with `dependency` is built on `held`'s new build,
    /// and so waits with it.
    ///
    /// It reaches the package by name, or through something it provides at a
    /// version, such as a soname: a provide named with no version is a virtual
    /// package that others answer to as well, such as a graphics driver.
    ///
    /// A pin by name to an exact version that the build it keeps, from `keeps`
    /// or else the installed one, also satisfies is no tie: with no release in
    /// it, it fits either build, as every NVIDIA module requires its driver's
    /// version. A soname is no such pin: it keeps its number while a release
    /// adds symbols that a dependent built against it may use. Nor is there a
    /// tie when what stays on the machine satisfies the dependency anyway.
    pub(super) fn ties(
        &self,
        held: &Node<'a>,
        dependency: &Dep,
        holds: &BTreeMap<String, HoldReason>,
        keeps: &Keeps<'_>,
    ) -> bool {
        let by_name = dependency.name() == held.name();
        let modifier = dependency.depmodver();
        let pinned = by_name && matches!(modifier, DepModVer::Eq(_));
        (by_name || !matches!(modifier, DepModVer::Any))
            && held.offered_satisfies(dependency)
            && !(pinned && held.kept_satisfies(dependency, keeps))
            && !self.satisfied_without(held, dependency, holds)
    }

    /// The packages offered that something with `dependency` is built on, but
    /// for those in `holds`.
    pub(super) fn built_on(
        &self,
        dependency: &Dep,
        holds: &BTreeMap<String, HoldReason>,
    ) -> impl Iterator<Item = &'a str> {
        let answering = self.providers.get(dependency.name()).into_iter().flatten();
        answering
            .filter_map(|&provider| match provider {
                Provider::Offered(index) => Some(&self.nodes[index]),
                Provider::Kept(_) => None,
            })
            .filter(move |node| {
                !holds.contains_key(node.name())
                    && self.ties(node, dependency, holds, &Keeps::new())
            })
            .map(Node::name)
    }

    /// Whether `dependency` needs `held`'s new build: neither the build it
    /// keeps, from `keeps` or else the installed one, nor anything else that
    /// stays satisfies it.
    pub(super) fn needs_new_build(
        &self,
        held: &Node<'a>,
        dependency: &Dep,
        holds: &BTreeMap<String, HoldReason>,
        keeps: &Keeps<'_>,
    ) -> bool {
        held.offered_satisfies(dependency)
            && !held.kept_satisfies(dependency, keeps)
            && !self.satisfied_without(held, dependency, holds)
    }

    /// The installed packages that satisfy any of `dependencies`.
    pub(crate) fn installed_for(&self, dependencies: &[Depend]) -> BTreeSet<String> {
        let offered = self
            .nodes
            .iter()
            .filter_map(|node| Some((node.name(), node.installed()?)));
        self.kept()
            .chain(offered)
            .filter(|(name, build)| {
                dependencies
                    .iter()
                    .any(|dependency| build.satisfies(name, dependency))
            })
            .map(|(name, _)| name.to_owned())
            .collect()
    }

    /// Whether anything in the upgrade answers `dependency`: an installed
    /// package it keeps, or either build of one it offers.
    pub(crate) fn answers(&self, dependency: &Dep) -> bool {
        self.kept
            .iter()
            .any(|(name, build)| build.satisfies(name, dependency))
            || self.nodes.iter().any(|node| {
                node.offered_satisfies(dependency) || node.installed_satisfies(dependency)
            })
    }

    pub(super) fn offers(&self, package: &str) -> bool {
        self.node(package).is_some()
    }

    /// The package offered whose new build satisfies `dependency`: the one
    /// of that name before one that provides it.
    pub(super) fn offered_for(&self, dependency: &Dep) -> Option<&'a str> {
        let mut answering = self
            .providers
            .get(dependency.name())?
            .iter()
            .filter_map(|&provider| match provider {
                Provider::Offered(index) => Some(&self.nodes[index]),
                Provider::Kept(_) => None,
            })
            .filter(|node| node.offered_satisfies(dependency))
            .map(Node::name);
        let first = answering.next()?;
        if first == dependency.name() {
            return Some(first);
        }
        let named = answering.find(|name| *name == dependency.name());
        Some(named.unwrap_or(first))
    }

    /// Whether a package other than `held` satisfies `dependency` with what
    /// stays: an installed package the upgrade keeps, or the new build of
    /// an upgrade that does not wait.
    fn satisfied_without(
        &self,
        held: &Node<'a>,
        dependency: &Dep,
        holds: &BTreeMap<String, HoldReason>,
    ) -> bool {
        let Some(providers) = self.providers.get(dependency.name()) else {
            return false;
        };
        providers.iter().any(|&provider| match provider {
            Provider::Kept(index) => {
                let (name, build) = &self.kept[index];
                build.satisfies(name, dependency)
            }
            Provider::Offered(index) => {
                let node = &self.nodes[index];
                node.name() != held.name()
                    && !holds.contains_key(node.name())
                    && node.offered_satisfies(dependency)
            }
        })
    }
}

/// Every package whose new build `kept`, the build `held` keeps, no longer
/// fits, with why it waits.
fn needed_by_kept<'g, 'a>(
    held: &Node<'a>,
    kept: Option<&'g Build>,
    by_name: &HashMap<&str, &'g Node<'a>>,
) -> Vec<(&'g Node<'a>, HoldReason)> {
    kept.into_iter()
        .flat_map(Build::depends)
        .filter_map(|dependency| {
            let node = *by_name.get(dependency.name())?;
            let breaks =
                node.installed_satisfies(dependency) && !node.offered_satisfies(dependency);
            breaks.then(|| {
                let reason = HoldReason::NeededByHeld {
                    waits_for: held.name().to_owned(),
                    dependency: dependency.to_string(),
                };
                (node, reason)
            })
        })
        .collect()
}

/// What waits with `held` among `modules` and the kernels they are for.
fn with_modules<'g, 'a>(
    held: &Node<'a>,
    modules: &[(&'g Node<'a>, &'g Node<'a>)],
) -> impl Iterator<Item = (&'g Node<'a>, HoldReason)> {
    modules.iter().filter_map(move |&(module, kernel)| {
        let waits_for = held.name().to_owned();
        let dependency = kernel.name().to_owned();
        if kernel.name() == held.name() {
            let reason = HoldReason::DependsOnHeld {
                waits_for,
                dependency,
            };
            return Some((module, reason));
        }
        (module.name() == held.name()).then(|| {
            let reason = HoldReason::NeededByHeld {
                waits_for,
                dependency,
            };
            (kernel, reason)
        })
    })
}

impl<'a> Node<'a> {
    fn new(offer: &'a Offer, waiting: &KeptBuilds) -> Self {
        let package = &offer.package;
        let kernels = waiting.kernels(&package.repository, &package.name, &package.version);
        let kernels = kernels.cloned().unwrap_or_default();
        Self {
            offer,
            offered: Build::offered(&package.version, &offer.relations).with(kernels),
            installed: offer.installed.as_ref().map(Build::installed),
        }
    }

    pub(super) fn offer(&self) -> &'a Offer {
        self.offer
    }

    pub(super) fn name(&self) -> &'a str {
        &self.offer.package.name
    }

    /// Whether it has modules built for `kernel`, which it needs at no
    /// version.
    fn is_built_for(&self, kernel: &Node<'_>) -> bool {
        self.offer.modules && kernel.offer.kernel && self.offered.needs_any(kernel.name())
    }

    /// The source package it is built from.
    pub(super) fn base(&self) -> &'a str {
        &self.offer.relations.base
    }

    pub(super) fn release(&self) -> Release {
        let package = &self.offer().package;
        Release {
            package: package.name.clone(),
            name: package.version.clone(),
            built: package.build_date,
            published: self.offer().published,
        }
    }

    /// Its own name, and those of the installed packages it replaces.
    pub(super) fn stands_for(&self) -> impl Iterator<Item = &'a str> {
        let replaced = self.replaces().iter().map(String::as_str);
        iter::once(self.name()).chain(replaced)
    }

    /// None when the package is new to the machine.
    pub(super) fn installed_version(&self) -> Option<&'a str> {
        self.offer
            .installed
            .as_ref()
            .map(|installed| installed.version.as_str())
    }

    /// The build on the machine once the upgrade is done: the one installed
    /// if it waits, else the new one.
    pub(super) fn after(&self, waits: bool) -> Option<&Build> {
        if waits {
            self.installed.as_ref()
        } else {
            Some(&self.offered)
        }
    }

    /// The installed packages it replaces.
    pub(super) fn replaces(&self) -> &'a [String] {
        &self.offer.package.replaces
    }

    /// None when the package is new to the machine.
    pub(super) fn installed(&self) -> Option<&Build> {
        self.installed.as_ref()
    }

    pub(super) fn offered(&self) -> &Build {
        &self.offered
    }

    fn offered_satisfies(&self, dependency: &Dep) -> bool {
        self.offered.satisfies(self.name(), dependency)
    }

    /// Whether the build that stays while this one waits, from `keeps` or
    /// else the installed one, satisfies `dependency`.
    fn kept_satisfies(&self, dependency: &Dep, keeps: &Keeps<'_>) -> bool {
        match keeps.get(self.name()) {
            Some(kept) => kept.satisfies(self.name(), dependency),
            None => self.installed_satisfies(dependency),
        }
    }

    fn installed_satisfies(&self, dependency: &Dep) -> bool {
        self.installed
            .as_ref()
            .is_some_and(|installed| installed.satisfies(self.name(), dependency))
    }
}

impl Build {
    fn new(version: &str, [depends, provides, conflicts]: [&[String]; 3]) -> Self {
        let parse = |list: &[String]| list.iter().map(|item| Depend::new(item.as_str())).collect();
        Self {
            version: Version::new(version),
            depends: parse(depends),
            provides: parse(provides),
            conflicts: parse(conflicts),
            kernels: KernelFiles::default(),
        }
    }

    fn installed(build: &InstalledBuild) -> Self {
        Self::new(
            &build.version,
            [&build.depends, &build.provides, &build.conflicts],
        )
        .with(build.kernels.clone())
    }

    /// The build of a repository or an archive.
    pub(super) fn offered(version: &str, relations: &Relations) -> Self {
        Self::new(
            version,
            [
                &relations.depends,
                &relations.provides,
                &relations.conflicts,
            ],
        )
    }

    /// With what its file has of kernels.
    pub(super) fn with(mut self, kernels: KernelFiles) -> Self {
        self.kernels = kernels;
        self
    }

    /// What it has of kernels: nothing when its file was not read.
    pub(super) fn kernels(&self) -> &KernelFiles {
        &self.kernels
    }

    /// Whether this build says that it conflicts with `build` of `other`.
    pub(super) fn conflicts_with(&self, other: &str, build: &Self) -> bool {
        let mut conflicts = self.conflicts.iter();
        conflicts.any(|conflict| build.satisfies(other, conflict))
    }

    pub(super) fn depends(&self) -> &[Depend] {
        &self.depends
    }

    pub(super) fn provides(&self) -> &[Depend] {
        &self.provides
    }

    /// The names a dependency can reach this build of `name` by: its own,
    /// and each it provides.
    pub(super) fn names<'s>(&'s self, name: &'s str) -> impl Iterator<Item = &'s str> {
        std::iter::once(name).chain(self.provides.iter().map(|provided| provided.name()))
    }

    /// Whether every pin this build has to an exact version of `name` is met
    /// by `build` of it.
    pub(super) fn pins_fit(&self, name: &str, build: &Self) -> bool {
        self.depends
            .iter()
            .filter(|dependency| {
                dependency.name() == name && matches!(dependency.depmodver(), DepModVer::Eq(_))
            })
            .all(|dependency| build.satisfies(name, dependency))
    }

    /// Whether this build requires `name` at no exact version.
    pub(super) fn needs_any(&self, name: &str) -> bool {
        self.depends.iter().any(|dependency| {
            dependency.name() == name && !matches!(dependency.depmodver(), DepModVer::Eq(_))
        })
    }

    /// What this build requires an exact version of, by name.
    pub(super) fn pinned(&self) -> impl Iterator<Item = &str> {
        let pins = self.depends.iter();
        let pins = pins.filter(|need| matches!(need.depmodver(), DepModVer::Eq(_)));
        pins.map(|need| need.name())
    }

    /// Whether this build requires an exact version of `name`.
    pub(super) fn pins(&self, name: &str) -> bool {
        self.pinned().any(|pinned| pinned == name)
    }

    pub(super) fn satisfies(&self, name: &str, dependency: &Dep) -> bool {
        satisfies(dependency, name, &self.version, self.provides.iter())
    }
}
