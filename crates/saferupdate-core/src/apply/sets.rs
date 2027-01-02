// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What installs together or not at all, as installed programs from the AUR
//! are built again for it: a library whose new build drops what they link, a
//! language's next version, or a kernel they have modules for. All else
//! installs first. The programs are then built against the new packages' files,
//! which are not installed yet, and only when every one is built does the set
//! install, in one transaction. Should one not build, all of the set stays as
//! it is, unless it fixes a flaw under attack.

use super::handle::Handle;
use super::preflight::Room;
use super::tree::{Tree, remove_if_there};
use super::verify::Expected;
use super::{BuildError, Builds, Made, Run, build_only, links};
use crate::Error;
use crate::conflicts::FileConflict;
use crate::failed_build::FailedBuild;
use crate::modules::{lacking, served};
use crate::pacman::installed_kernels;
use crate::plan::{
    Change, Dependents, ForeignUpdate, HoldReason, Plan, PlanEntry, Rebuild, Status,
};
use crate::record::Held;
use crate::sources::{Aur, Maintainers};
use alpm::{Dep, Depend, TransFlag};
use alpm_utils::depends::{satisfies_dep, satisfies_provide};
use pacmanconf::Config;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// A plan in the parts it installs in.
pub(super) struct Parts {
    /// What installs before anything is built.
    pub(super) first: Plan,
    pub(super) sets: Vec<Set>,
}

/// What installs in one transaction with the programs built for it.
pub(super) struct Set {
    plan: Plan,
    names: Dependents,
    /// The set's packages from the repositories, downloaded, and those that
    /// only building its programs needs, which never install.
    files: Vec<links::Installing>,
    only_building: BTreeSet<String>,
}

/// How a plan installs.
pub(super) enum Parted {
    /// As one: nothing it builds is for what it installs.
    Whole,
    InParts(Box<Parts>),
    /// It would in parts, and cannot: these packages wait, by name, and why.
    Never(BTreeMap<String, HoldReason>),
    /// Not as planned: what installs first would lack what was now learned.
    Learned,
}

/// Whether what installs first works without the rest.
enum Alone {
    Stands,
    Lacks(Vec<links::Unprovided>),
    Conflicts(Vec<FileConflict>),
    Refused,
}

impl Set {
    /// The updates in `order` that are built for this.
    pub(super) fn programs<'u>(&self, order: &[&'u ForeignUpdate]) -> Vec<&'u ForeignUpdate> {
        let built = order.iter().copied();
        built
            .filter(|update| self.names.programs.contains(&update.name))
            .collect()
    }

    /// Whether `update` installs, and is not only for building the others.
    fn installs(&self, update: &ForeignUpdate) -> bool {
        !self.only_building.contains(&update.name)
    }
}

/// The packages of a set that wait, by name, and why, when `programs` of it
/// cannot be built.
fn waits<'u>(
    packages: &BTreeSet<String>,
    programs: impl IntoIterator<Item = &'u ForeignUpdate>,
) -> BTreeMap<String, HoldReason> {
    let mut waits: BTreeMap<String, HoldReason> = BTreeMap::new();
    for program in programs {
        for (package, reason) in program.rebuilds().filter_map(|r| r.held_for(&program.name)) {
            waits.entry(package.to_owned()).or_insert(reason);
        }
    }
    let Some(first) = waits.keys().next().cloned() else {
        return waits;
    };
    for package in packages {
        waits
            .entry(package.clone())
            .or_insert_with(|| HoldReason::DependsOnHeld {
                waits_for: first.clone(),
                dependency: first.clone(),
            });
    }
    waits
}

fn installing(plan: &Plan) -> impl Iterator<Item = &PlanEntry> {
    let entries = plan.packages().iter();
    entries.filter(|entry| entry.status == Status::Install)
}

/// The name and version of each package `plan` installs that is not built here.
fn installing_made(plan: &Plan) -> impl Iterator<Item = (&String, &String)> {
    let packages = installing(plan).map(|entry| (&entry.package.name, &entry.package.version));
    packages.chain(plan.gateiron_installs().map(|u| (&u.name, &u.version)))
}

/// Those of `programs`, each after those it needs, that go unbuilt as `failed`
/// does.
fn needing<'u>(failed: &ForeignUpdate, programs: &[&'u ForeignUpdate]) -> Vec<&'u ForeignUpdate> {
    let mut unbuilt: Vec<&ForeignUpdate> = Vec::new();
    for &program in programs {
        let mut needs = program.needs().map(|need| Depend::new(need.as_str()));
        if program.base == failed.base
            || needs.any(|need| unbuilt.iter().any(|update| update.answers(&need)))
        {
            unbuilt.push(program);
        }
    }
    unbuilt
}

/// Those of them that are built again.
fn unbuilt_with<'u>(
    failed: &'u ForeignUpdate,
    programs: &[&'u ForeignUpdate],
) -> Vec<&'u ForeignUpdate> {
    if failed.rebuild.is_some() {
        return vec![failed];
    }
    let mut unbuilt = needing(failed, programs);
    unbuilt.retain(|update| update.rebuild.is_some());
    unbuilt
}

/// What `update` is built again for, or else the first of `programs` that needs
/// it.
fn built_again_for<'u>(
    update: &'u ForeignUpdate,
    programs: &[&'u ForeignUpdate],
) -> Option<&'u Rebuild> {
    unbuilt_with(update, programs).first()?.rebuild.as_ref()
}

impl Run<'_> {
    /// Parts `plan`, whose packages are the `downloads`, if it builds programs
    /// for what it installs.
    pub(super) fn part(
        &self,
        config: &Config,
        plan: &Plan,
        downloads: &[links::Installing],
    ) -> Result<Parted, Error> {
        let mut sets = plan.dependents().to_vec();
        if sets.is_empty() {
            return Ok(Parted::Whole);
        }
        let mut handle = self.open_handle(config)?;
        for set in &mut sets {
            add_new(&handle, plan, set, downloads);
        }
        let programs = |set: &Dependents| {
            let programs = set.programs.clone();
            plan.builds().filter(move |u| programs.contains(&u.name))
        };
        let later: BTreeMap<String, HoldReason> = sets
            .iter()
            .flat_map(|set| waits(&set.packages, programs(set)))
            .collect();
        let mut first = plan.part(|name| !later.contains_key(name), &later);
        let before: Vec<links::Installing> = downloads
            .iter()
            .filter(|package| !later.contains_key(&package.name))
            .cloned()
            .collect();
        let alone = self.stands_alone(config, &mut handle, &first, &before)?;
        if let Alone::Lacks(lacked) = &alone
            && self.learn(lacked)?
        {
            return Ok(Parted::Learned);
        }
        if let Alone::Conflicts(found) = &alone
            && self.note_conflicts(found.clone())?
        {
            return Ok(Parted::Learned);
        }
        if !matches!(alone, Alone::Stands) {
            let (urgent, others): (Vec<_>, Vec<_>) = sets.into_iter().partition(|set| set.urgent);
            if !others.is_empty() {
                let causes = others.iter();
                let causes = causes.flat_map(|set| waits(&BTreeSet::new(), programs(set)));
                return Ok(Parted::Never(causes.collect()));
            }
            // All of it then installs with the fix for a flaw under attack.
            first = plan.part(|_| false, &later);
            sets = vec![Dependents {
                packages: installing_made(plan)
                    .map(|(name, _)| name.clone())
                    .collect(),
                programs: urgent.into_iter().flat_map(|set| set.programs).collect(),
                urgent: true,
            }];
        }
        let for_building = build_only(plan, &[]);
        let sets = sets
            .into_iter()
            .map(|names| {
                let is_in = |name: &str| names.packages.contains(name);
                let installs = |name: &str| is_in(name) && !for_building.contains(name);
                let named = names.packages.iter().chain(&names.programs);
                Set {
                    plan: plan.part(installs, &later),
                    files: downloads
                        .iter()
                        .filter(|package| is_in(&package.name))
                        .cloned()
                        .collect(),
                    only_building: named
                        .filter(|name| for_building.contains(*name))
                        .cloned()
                        .collect(),
                    names,
                }
            })
            .collect();
        Ok(Parted::InParts(Box::new(Parts { first, sets })))
    }

    /// Whether `first` leaves a machine that works, should what comes after
    /// never install.
    fn stands_alone(
        &self,
        config: &Config,
        handle: &mut Handle,
        first: &Plan,
        downloads: &[links::Installing],
    ) -> Result<Alone, Error> {
        let expected = Expected::of(first);
        if expected.is_empty() {
            return Ok(Alone::Stands);
        }
        let archived = self.fetch_archived(handle, first)?;
        let mut transaction = handle.begin(TransFlag::DOWNLOAD_ONLY, first)?;
        let accepted = transaction
            .add_plan(first, &archived)
            .and_then(|()| transaction.prepare(&expected));
        drop(transaction);
        match accepted {
            Ok(()) => {
                let (lacked, conflicts) = self.check_files(config, first, downloads)?;
                Ok(if !lacked.is_empty() {
                    Alone::Lacks(lacked)
                } else if conflicts.is_empty() {
                    Alone::Stands
                } else {
                    Alone::Conflicts(conflicts)
                })
            }
            Err(Error::Refused(_)) => Ok(Alone::Refused),
            Err(error) => Err(error),
        }
    }

    /// Builds the `programs` of `set`, and installs them with it. Should one not
    /// build, nothing of the set installs, unless it is urgent: then all does
    /// but what was not built.
    pub(super) fn build_set<'p>(
        &mut self,
        builds: &mut Builds<'p>,
        set: &Set,
        programs: &[&'p ForeignUpdate],
        aur: &mut dyn Aur,
    ) {
        let mut failed = Vec::new();
        let mut made = self.make_programs(builds, set, programs, aur, &mut failed);
        let tree = self.target.tree();
        if let Err(error) = remove_if_there(&tree) {
            eprintln!("{}: {error}", tree.display());
        }
        if self.cancel.is_requested() {
            builds.undone.extend(programs);
            return;
        }
        let mut is_installed = false;
        while !is_installed && (failed.is_empty() || set.names.urgent) {
            let Err((blamed, error)) = self.install_set(builds, set, programs, &made) else {
                is_installed = true;
                break;
            };
            failed.push((blamed, error));
            let tried = made.len();
            made.retain(|(base, _)| !base.iter().any(|update| update.name == blamed.name));
            if made.len() == tried || self.is_unfinished() || self.cancel.is_requested() {
                break;
            }
        }
        if !is_installed {
            if self.cancel.is_requested() {
                builds.undone.extend(programs);
                return;
            }
            made.clear();
        }
        for (base, built) in &made {
            // It has installed all the same.
            if let Err(error) = self.note_built(base, built) {
                builds.errors.push(error);
            }
        }
        let is_made = |update: &ForeignUpdate| {
            let mut built = made.iter().flat_map(|(base, _)| base);
            built.any(|other| other.name == update.name)
        };
        let undone = programs.iter().copied().filter(|update| !is_made(update));
        builds.undone.extend(undone);
        if !is_installed && !self.is_unfinished() {
            self.hold_set(set, programs, failed[0].0);
            self.drop_unreadable(builds, set);
        }
        for (program, error) in failed {
            match error {
                BuildError::Held(reason) => self.late_holds.push(Held {
                    name: program.name.clone(),
                    version: program.version.clone(),
                    reason,
                }),
                BuildError::Failed(error) => {
                    let mut unbuilt = unbuilt_with(program, programs);
                    if unbuilt.is_empty() {
                        unbuilt.extend(programs.iter().find(|u| u.rebuild.is_some()));
                    }
                    if program.rebuild.is_none() {
                        unbuilt.push(program);
                    }
                    self.note_failure(builds, &unbuilt, programs, error);
                }
            }
        }
    }

    /// Has all of `set` wait, as `failed` of its `programs` was not built.
    fn hold_set(&mut self, set: &Set, programs: &[&ForeignUpdate], failed: &ForeignUpdate) {
        let programs = [failed].into_iter().chain(programs.iter().copied());
        let mut waits_for = waits(&set.names.packages, programs);
        let held = installing_made(&set.plan).filter_map(|(name, version)| {
            Some(Held {
                name: name.clone(),
                version: version.clone(),
                reason: waits_for.remove(name)?,
            })
        });
        self.late_holds.extend(held);
    }

    /// Deletes each file of `set` that was damaged since it was downloaded, for
    /// the next run to download again: libalpm would fail all of that run over
    /// it. One kept is for [`Self::drop_damaged`].
    fn drop_unreadable(&self, builds: &Builds<'_>, set: &Set) {
        let Ok(handle) = self.open_handle(builds.config) else {
            return;
        };
        let kept = self.target.kept();
        for links::Installing { path, .. } in &set.files {
            if path.starts_with(&kept) || handle.files_in(path).is_ok() {
                continue;
            }
            if let Err(error) = fs::remove_file(path) {
                eprintln!("{}: {error}", path.display());
            }
        }
    }

    /// Builds the `programs` of `set` against it, each after those it needs,
    /// until one fails: those of one that is urgent all have their turn. Each
    /// that fails goes among the `failed`, and why.
    fn make_programs<'p>(
        &mut self,
        builds: &mut Builds<'p>,
        set: &Set,
        programs: &[&'p ForeignUpdate],
        aur: &mut dyn Aur,
        failed: &mut Vec<(&'p ForeignUpdate, BuildError)>,
    ) -> Vec<(Vec<&'p ForeignUpdate>, Made)> {
        let mut made = Vec::new();
        let (handle, tree) = match self.unpack(builds, set, programs) {
            Ok(unpacked) => unpacked,
            Err(error) => {
                failed.push((programs[0], BuildError::Failed(error)));
                return made;
            }
        };
        let undone = builds.undone.len();
        for base in bases(programs) {
            if self.cancel.is_requested() || !(failed.is_empty() || set.names.urgent) {
                break;
            }
            let result = match builds.needs_undone(&base) {
                Some(reason) => Err(BuildError::Held(reason)),
                None => self
                    .build_base(builds, &base, Some(&tree), aur)
                    .and_then(|built| {
                        builds.is_as_planned(&handle, &base, &built)?;
                        self.has_modules(builds, &tree, &base, &built)?;
                        for package in &built.packages {
                            let added = tree.add(&handle, package);
                            added.map_err(|error| builds.no_tree(&self.target.tree(), &error))?;
                        }
                        Ok(built)
                    }),
            };
            match result {
                Ok(built) => made.push((base, built)),
                Err(error) => {
                    // The others are only built with it.
                    let again = base.iter().find(|update| update.rebuild.is_some());
                    failed.push((*again.unwrap_or(&base[0]), error));
                    builds.undone.extend(base);
                }
            }
        }
        builds.undone.truncate(undone);
        made
    }

    /// Makes the tree that the `programs` of `set` are built against.
    fn unpack(
        &self,
        builds: &Builds<'_>,
        set: &Set,
        programs: &[&ForeignUpdate],
    ) -> Result<(Handle, Tree), Error> {
        let dir = self.target.tree();
        let handle = Handle::open(
            builds.config,
            Path::new(&builds.config.db_path),
            &self.shared,
        )?;
        let system = Path::new(&builds.config.root_dir);
        let for_kernels = |update: &&ForeignUpdate| {
            let mut built_for = update.rebuilds().filter(|r| r.built_for().is_some());
            built_for.all(|rebuild| rebuild.kernel().is_some())
        };
        let is_kernel_s = |package: &links::Installing| {
            let files = handle.files_in(&package.path).unwrap_or_default();
            files
                .iter()
                .any(|file| file.starts_with("usr/lib/modules/"))
        };
        let only_building =
            |package: &&links::Installing| set.only_building.contains(&package.name);
        let is_system = !programs.iter().all(for_kernels)
            || !set.files.iter().filter(only_building).all(is_kernel_s);
        let mut room = Room::new(self.rules.btrfs_unallocated());
        for package in &set.files {
            let size = handle.size_of(&package.path).map_err(Error::Install)?;
            room.need(&dir, size);
        }
        room.need(system, self.rules.spare_root());
        room.check().map_err(|why| builds.failed(&why))?;
        let replaced = installing(&set.plan).flat_map(|entry| &entry.package.replaces);
        let removed = set.plan.removals().iter().map(|removal| &removal.name);
        let goes: Vec<&String> = replaced.chain(removed).collect();
        let tree = Tree::unpack(&handle, system, &dir, &set.files, &goes, is_system)
            .map_err(|error| builds.no_tree(&dir, &error))?;
        Ok((handle, tree))
    }

    /// Installs `set` with what was `made` for it of its `programs`, unless that
    /// would lack a library once installed, or has a file of another package.
    /// The error comes with the program it is about.
    fn install_set<'p>(
        &mut self,
        builds: &Builds<'_>,
        set: &Set,
        programs: &[&'p ForeignUpdate],
        made: &[(Vec<&'p ForeignUpdate>, Made)],
    ) -> Result<(), (&'p ForeignUpdate, BuildError)> {
        let updates: Vec<&'p ForeignUpdate> = made
            .iter()
            .flat_map(|(base, _)| base.iter().copied())
            .filter(|update| set.installs(update))
            .collect();
        let packages: Vec<PathBuf> = made
            .iter()
            .flat_map(|(_, built)| built.packages.iter().cloned())
            .collect();
        let any = *updates.first().unwrap_or(&programs[0]);
        let named = |name: &str| updates.iter().find(|update| update.name == name);
        let failed = |error| (any, BuildError::Failed(error));
        if !updates.is_empty() {
            let (lacked, conflicts) = self
                .check_set(builds, set, &updates, &packages)
                .map_err(failed)?;
            if let Some(lacked) = lacked.first() {
                let program = named(&lacked.learned.package).unwrap_or(&any);
                return Err((program, builds.not_planned(lacked).into()));
            }
            if let Some(conflict) = conflicts.first() {
                let program = named(&conflict.package).or_else(|| named(&conflict.with));
                let [(_, reason), _] = conflict.sides();
                self.note_conflicts(conflicts).map_err(failed)?;
                return Err((program.unwrap_or(&any), BuildError::Held(reason)));
            }
        }
        if self.cancel.is_requested() {
            return Err(failed(Error::Cancelled));
        }
        let expected = Expected::of(&set.plan).with(Expected::built(updates.iter().copied()));
        let plan = set.plan.clone().with_built(&updates);
        self.install(builds.config, &plan, expected, (&updates, &packages))
            .map_err(failed)
    }

    /// What `set` would lack once installed with the `updates` built for it as
    /// `packages`, and which files it has of other packages.
    fn check_set(
        &self,
        builds: &Builds<'_>,
        set: &Set,
        updates: &[&ForeignUpdate],
        packages: &[PathBuf],
    ) -> Result<(Vec<links::Unprovided>, Vec<FileConflict>), Error> {
        let handle = self.open_handle(builds.config)?;
        let mut files = handle.read_built(packages).map_err(Error::Install)?;
        files.retain(|built| updates.iter().any(|update| update.name == built.name));
        let installs = |package: &&links::Installing| !set.only_building.contains(&package.name);
        files.extend(set.files.iter().filter(installs).cloned());
        self.check_files(builds.config, &set.plan, &files)
    }

    /// Refuses what was `built` for `base` without a module for each kernel
    /// it is for: a build can miss the new kernel and say nothing of it.
    fn has_modules(
        &self,
        builds: &Builds<'_>,
        tree: &Tree,
        base: &[&ForeignUpdate],
        built: &Made,
    ) -> Result<(), Error> {
        let handle = Handle::open(
            builds.config,
            Path::new(&builds.config.db_path),
            &self.shared,
        )?;
        let installed: Vec<String> = base
            .iter()
            .flat_map(|update| handle.installed_files(&update.name))
            .collect();
        let files = handle.files_in_all(&built.packages)?;
        match tree.lacks(&files, &installed) {
            None => Ok(()),
            Some(release) => Err(builds.no_module(&base[0].name, release)),
        }
    }

    /// Refuses what was `built` again for `base` only to have a module for the
    /// kernel installed, unless it has it, and all it has for other kernels.
    pub(super) fn has_missing_module(
        &self,
        builds: &Builds<'_>,
        base: &[&ForeignUpdate],
        built: &Made,
    ) -> Result<(), Error> {
        // A new version installs all the same: it may have no modules now.
        let again: Vec<&ForeignUpdate> = base
            .iter()
            .copied()
            .filter(|update| missing_for(update).is_some())
            .filter(|update| update.installed() == Some(update.version.as_str()))
            .collect();
        if again.is_empty() {
            return Ok(());
        }
        let handle = Handle::open(
            builds.config,
            Path::new(&builds.config.db_path),
            &self.shared,
        )?;
        let kernels = installed_kernels(handle.alpm().localdb());
        let files = handle.files_in_all(&built.packages)?;
        let has = served(&files);
        for update in again {
            let installed = handle.installed_files(&update.name);
            let mut needs = lacking(&installed, &kernels);
            needs.extend(
                served(&installed)
                    .into_iter()
                    .filter(|release| kernels.contains_key(*release)),
            );
            if let Some(release) = needs.into_iter().find(|release| !has.contains(release)) {
                return Err(builds.no_module(&update.name, release));
            }
        }
        Ok(())
    }

    /// Notes that building `base`, of the `programs`, failed with `error`. What
    /// failed the same way before was told of then, and only waits now.
    pub(super) fn note_failure(
        &mut self,
        builds: &mut Builds<'_>,
        base: &[&ForeignUpdate],
        programs: &[&ForeignUpdate],
        error: Error,
    ) {
        let is_build = matches!(error, Error::Build { .. });
        let error = self.of_module(base, error);
        if !is_build {
            builds.errors.push(error);
            return;
        }
        // One new to the machine is not kept a record of, so what needs it is.
        let needing = base
            .iter()
            .filter(|update| update.installed().is_none())
            .flat_map(|update| needing(update, programs));
        let mut unbuilt: Vec<&ForeignUpdate> = Vec::new();
        for update in base.iter().copied().chain(needing) {
            if update.installed().is_some() && !unbuilt.iter().any(|u| u.name == update.name) {
                unbuilt.push(update);
            }
        }
        let repeated: Vec<Held> = unbuilt
            .iter()
            .filter_map(|update| {
                Some(Held {
                    name: update.name.clone(),
                    version: update.version.clone(),
                    reason: self.remember_failure(update, built_again_for(update, programs))?,
                })
            })
            .collect();
        if repeated.is_empty() || repeated.len() < unbuilt.len() {
            builds.errors.push(error);
        } else {
            self.late_holds.extend(repeated);
        }
    }

    /// The `error` that `base` failed with, naming the package of `base` that
    /// the kernel a restart starts has no module of, if there is one.
    fn of_module(&self, base: &[&ForeignUpdate], error: Error) -> Error {
        let lacks = |update: &&&ForeignUpdate| {
            let kernel = update.rebuild.as_ref().and_then(Rebuild::missing_for);
            kernel.is_some_and(|kernel| {
                // Unknown, the restart is not offered over it.
                self.target.restarts_into(kernel).unwrap_or(true)
            })
        };
        match base.iter().find(lacks) {
            Some(update) => Error::Module {
                name: update.name.clone(),
                source: Box::new(error),
            },
            None => error,
        }
    }

    /// Has the next plans hold the set or the build, rather than fail the
    /// same way each time, until it is worth trying again. Gives why it waits
    /// if the same build failed before.
    fn remember_failure(
        &self,
        update: &ForeignUpdate,
        rebuild: Option<&Rebuild>,
    ) -> Option<HoldReason> {
        let path = self.target.maintainers();
        let mut maintainers = Maintainers::load(&path);
        let seen = maintainers.packages.get_mut(&update.name)?;
        let at = self.started.try_into().unwrap_or(i64::MAX);
        let (failed, waits) = FailedBuild::after(seen.failed.as_ref(), update, rebuild, at);
        seen.failed = Some(failed);
        // Unkept, the next update tries again.
        if let Err(error) = maintainers.save(&path) {
            eprintln!("{}: {error}", path.display());
        }
        waits
    }
}

impl Builds<'_> {
    /// Refuses what was `built` for `base` unless it is each of its packages, at
    /// the version planned.
    fn is_as_planned(
        &self,
        handle: &Handle,
        base: &[&ForeignUpdate],
        built: &Made,
    ) -> Result<(), Error> {
        let packages = handle.read_built(&built.packages).map_err(Error::Install)?;
        let is_built = |update: &&ForeignUpdate| {
            packages
                .iter()
                .any(|built| built.name == update.name && built.version == update.version)
        };
        match base.iter().find(|update| !is_built(update)) {
            None => Ok(()),
            Some(update) => Err(self.not_planned(&format_args!(
                "there is no {} {}",
                update.name, update.version
            ))),
        }
    }
}

/// The `updates` built together, in order.
pub(super) fn bases<'u>(updates: &[&'u ForeignUpdate]) -> Vec<Vec<&'u ForeignUpdate>> {
    let mut bases: Vec<Vec<&ForeignUpdate>> = Vec::new();
    for &update in updates {
        match bases.iter_mut().find(|base| base[0].base == update.base) {
            Some(base) => base.push(update),
            None => bases.push(vec![update]),
        }
    }
    bases
}

/// Adds to `set` the packages that `plan` adds to the machine only for what is
/// in it, of the `downloads`.
fn add_new(handle: &Handle, plan: &Plan, set: &mut Dependents, downloads: &[links::Installing]) {
    let new: Vec<(&str, &str)> = installing(plan)
        .filter_map(|entry| match &entry.package.change {
            Change::Dependency(need) => Some((entry.package.name.as_str(), &*need.needed_by)),
            _ => None,
        })
        .collect();
    let mut added = BTreeSet::new();
    while let Some((name, _)) = new.iter().find(|(name, needed_by)| {
        let is_in = |name: &str| {
            set.packages.contains(name) || set.programs.contains(name) || added.contains(name)
        };
        !is_in(name) && is_in(needed_by)
    }) {
        added.insert(*name);
    }
    let databases = handle.alpm().syncdbs();
    let answers = |name: &str, dependency: &Dep| {
        let package = databases.iter().find_map(|db| db.pkg(name).ok());
        package.is_some_and(|package| {
            let mut provides = package.provides().iter();
            satisfies_dep(dependency, name, package.version())
                || provides.any(|provide| satisfies_provide(dependency, provide))
        })
    };
    // Each is added for the first that needs it, and others may.
    let needed_outside = |name: &str, added: &BTreeSet<&str>| {
        let is_out = |other: &str| !set.packages.contains(other) && !added.contains(other);
        let others = downloads.iter().filter(|other| is_out(&other.name));
        let built = plan.builds().filter(|u| !set.programs.contains(&u.name));
        others
            .flat_map(|other| &other.depends)
            .chain(built.flat_map(ForeignUpdate::needs))
            .any(|need| answers(name, &Depend::new(need.as_str())))
    };
    while let Some(name) = added.iter().find(|name| needed_outside(name, &added)) {
        let name = *name;
        added.remove(name);
    }
    set.packages.extend(added.into_iter().map(str::to_owned));
}

fn missing_for(update: &ForeignUpdate) -> Option<&str> {
    update.rebuild.as_ref().and_then(Rebuild::missing_for)
}
