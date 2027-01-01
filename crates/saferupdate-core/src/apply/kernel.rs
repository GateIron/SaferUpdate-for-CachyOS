// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! A kernel that an installed package from the AUR has a module for: all else
//! installs first, the module is built against the new kernel's files, which
//! are not installed yet, and only then do both install, together. Should the
//! module not build, the kernel is never installed without it.

use super::handle::Handle;
use super::links;
use super::verify::Expected;
use super::{BuildError, Builds, Made, Run};
use crate::Error;
use crate::modules::{Kernels, lacking, served};
use crate::pacman::{installed_kernels, kernel_release};
use crate::plan::{ForeignUpdate, HoldReason, Plan, Rebuild, Status};
use crate::record::Held;
use crate::sources::{Aur, FailedBuild, Maintainers};
use alpm::{Depend, TransFlag};
use pacmanconf::Config;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BSDTAR: &str = "/usr/bin/bsdtar";
const MODULES: &str = "usr/lib/modules";
const SOURCES: &str = "usr/src";

/// A plan in the two parts it installs in.
pub(super) struct Parts {
    /// What installs before the modules are built.
    pub(super) first: Plan,
    /// The kernels, and what installs only with them.
    kernels: Plan,
    /// The packages of the kernels and what is built from the same sources,
    /// their headers among it, downloaded.
    files: Vec<links::Installing>,
    /// The kernels installed that these replace.
    replaced: Kernels,
}

/// How a plan installs.
pub(super) enum Parted {
    /// As one: it builds no module for a kernel.
    Whole,
    InTwo(Box<Parts>),
    /// It would in two, and cannot: these kernels wait, by name, and why.
    Never(BTreeMap<String, HoldReason>),
}

impl Parts {
    /// `order` in three: what is built and installed before the modules, the
    /// modules, and what needs either them or a kernel.
    pub(super) fn phases<'u>(&self, order: Vec<&'u ForeignUpdate>) -> [Vec<&'u ForeignUpdate>; 3] {
        let modules: BTreeSet<&str> = order
            .iter()
            .filter(|update| kernel_of(update).is_some())
            .map(|update| update.base.as_str())
            .collect();
        let mut phases = [Vec::new(), Vec::new(), Vec::new()];
        let mut after: BTreeSet<&str> = installing(&self.kernels).map(|(name, _)| name).collect();
        for update in order {
            let needs_these = || {
                missing_for(update).is_some_and(|kernel| after.contains(kernel))
                    || update
                        .needs()
                        .any(|need| after.contains(Depend::new(need.as_str()).name()))
            };
            let phase = if modules.contains(update.base.as_str()) {
                1
            } else if needs_these() {
                2
            } else {
                0
            };
            if phase > 0 {
                after.insert(&update.name);
            }
            phases[phase].push(update);
        }
        phases
    }
}

fn kernel_of(update: &ForeignUpdate) -> Option<&str> {
    update.rebuild.as_ref().and_then(Rebuild::kernel)
}

fn missing_for(update: &ForeignUpdate) -> Option<&str> {
    update.rebuild.as_ref().and_then(Rebuild::missing_for)
}

fn installing(plan: &Plan) -> impl Iterator<Item = (&str, &str)> {
    plan.packages()
        .iter()
        .filter(|entry| entry.status == Status::Install)
        .map(|entry| (entry.package.name.as_str(), entry.package.version.as_str()))
}

impl Run<'_> {
    /// Parts `plan`, whose packages are the `downloads`, if it builds a module
    /// for a kernel.
    pub(super) fn part(
        &self,
        config: &Config,
        plan: &Plan,
        downloads: &[links::Installing],
    ) -> Result<Parted, Error> {
        let kernels: BTreeMap<&str, &str> = plan
            .builds()
            .filter_map(|update| Some((kernel_of(update)?, update.name.as_str())))
            .collect();
        let Some(&module) = kernels.values().next() else {
            return Ok(Parted::Whole);
        };
        let mut handle = self.open_handle(config)?;
        let source = |name: &str| {
            let databases = handle.alpm().syncdbs();
            let package = databases.iter().find_map(|db| db.pkg(name).ok())?;
            Some(package.base().unwrap_or(name).to_owned())
        };
        let sources: BTreeSet<String> =
            kernels.keys().filter_map(|kernel| source(kernel)).collect();
        let beside: BTreeSet<&str> = installing(plan)
            .map(|(name, _)| name)
            .filter(|name| source(name).is_some_and(|source| sources.contains(&source)))
            .collect();
        let mut later = plan.needing_kernels().clone();
        later.extend(beside.iter().map(|&name| name.to_owned()));
        let files = downloads
            .iter()
            .filter(|package| beside.contains(package.name.as_str()))
            .cloned()
            .collect();
        let mut replaced = installed_kernels(handle.alpm().localdb());
        replaced.retain(|_, kernel| beside.contains(kernel.as_str()));
        let (first, kernels_only) = plan.split(&later, module);

        let before: Vec<links::Installing> = downloads
            .iter()
            .filter(|package| !later.contains(&package.name))
            .cloned()
            .collect();
        if self.stands_alone(config, &mut handle, &first, &before)? {
            return Ok(Parted::InTwo(Box::new(Parts {
                first,
                kernels: kernels_only,
                files,
                replaced,
            })));
        }
        let waits = kernels.into_iter().map(|(kernel, module)| {
            let waits_for = module.to_owned();
            (kernel.to_owned(), HoldReason::NeedsModule { waits_for })
        });
        Ok(Parted::Never(waits.collect()))
    }

    /// Whether `first` leaves a machine that works, should what comes after
    /// never install.
    fn stands_alone(
        &self,
        config: &Config,
        handle: &mut Handle,
        first: &Plan,
        downloads: &[links::Installing],
    ) -> Result<bool, Error> {
        let expected = Expected::of(first);
        if expected.is_empty() {
            return Ok(true);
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
                Ok(lacked.is_empty() && conflicts.is_empty())
            }
            Err(Error::Refused(_)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Builds `modules`, and installs them with the kernels they are for, or
    /// neither.
    pub(super) fn build_modules<'p>(
        &mut self,
        builds: &mut Builds<'p>,
        parts: &Parts,
        modules: &[&'p ForeignUpdate],
        aur: &mut dyn Aur,
    ) {
        let result = self.make_modules(builds, parts, modules, aur);
        let dir = self.target.kernel_files();
        if let Err(error) = remove_if_there(&dir) {
            eprintln!("{}: {error}", dir.display());
        }
        let Err((failed, error)) = result else {
            return;
        };
        builds.undone.extend(modules);
        if self.cancel.is_requested() {
            return;
        }
        let waits = installing(&parts.kernels).map(|(name, version)| Held {
            name: name.to_owned(),
            version: version.to_owned(),
            reason: HoldReason::NeedsModule {
                waits_for: failed.name.clone(),
            },
        });
        self.late_holds.extend(waits);
        match error {
            BuildError::Held(reason) => self.late_holds.push(Held {
                name: failed.name.clone(),
                version: failed.version.clone(),
                reason,
            }),
            BuildError::Failed(error) => self.note_failure(builds, &[failed], error),
        }
    }

    /// The error comes with the module it is about.
    fn make_modules<'p>(
        &mut self,
        builds: &mut Builds<'p>,
        parts: &Parts,
        modules: &[&'p ForeignUpdate],
        aur: &mut dyn Aur,
    ) -> Result<(), (&'p ForeignUpdate, BuildError)> {
        let first = modules[0];
        let root = PathBuf::from(&builds.config.root_dir);
        let dir = self.target.kernel_files();
        let tree = Handle::open(
            builds.config,
            Path::new(&builds.config.db_path),
            &self.shared,
        )
        .and_then(|handle| {
            KernelTree::unpack(&handle, &root, &dir, parts).map_err(|source| Error::State {
                path: dir.clone(),
                source,
            })
        })
        .map_err(|error| (first, BuildError::Failed(error)))?;
        let mut made = Vec::new();
        let mut packages = Vec::new();
        for base in bases(modules) {
            // The others are only built with it.
            let module = base.iter().find(|update| kernel_of(update).is_some());
            let module = *module.unwrap_or(&base[0]);
            if self.cancel.is_requested() {
                return Err((module, BuildError::Failed(Error::Cancelled)));
            }
            if let Some(reason) = builds.needs_undone(&base) {
                return Err((module, BuildError::Held(reason)));
            }
            let built = self
                .build_base(builds, &base, Some(&tree), aur)
                .and_then(|built| {
                    self.has_modules(builds, &tree, &base, &built)
                        .map_err(BuildError::Failed)?;
                    Ok(built)
                })
                .map_err(|error| (module, error))?;
            packages.extend(built.packages.iter().cloned());
            made.push((base, built));
        }
        if self.cancel.is_requested() {
            return Err((first, BuildError::Failed(Error::Cancelled)));
        }
        let expected = Expected::of(&parts.kernels).with(Expected::built(modules.iter().copied()));
        self.install(
            builds.config,
            &parts.kernels,
            expected,
            (modules, &packages),
        )
        .map_err(|error| (first, BuildError::Failed(error)))?;
        for (base, built) in made {
            // The module and its kernel have installed all the same.
            if let Err(error) = self.note_built(&base, &built) {
                builds.errors.push(error);
            }
        }
        Ok(())
    }

    /// Refuses what was `built` for `base` without a module for each kernel
    /// it is for: a build can miss the new kernel and say nothing of it.
    fn has_modules(
        &self,
        builds: &Builds<'_>,
        tree: &KernelTree,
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

    /// Notes that building `base` failed with `error`. A build for a kernel
    /// that failed the same way before was told of then, and only waits now.
    pub(super) fn note_failure(
        &mut self,
        builds: &mut Builds<'_>,
        base: &[&ForeignUpdate],
        error: Error,
    ) {
        if !matches!(error, Error::Build { .. }) {
            builds.errors.push(error);
            return;
        }
        let for_kernels: Vec<&ForeignUpdate> = base
            .iter()
            .copied()
            .filter(|update| kernel_of(update).or(missing_for(update)).is_some())
            .collect();
        let repeated: Vec<Held> = for_kernels
            .iter()
            .filter_map(|update| {
                Some(Held {
                    name: update.name.clone(),
                    version: update.version.clone(),
                    reason: self.remember_failure(update)?,
                })
            })
            .collect();
        if repeated.is_empty() || repeated.len() < for_kernels.len() {
            builds.errors.push(error);
        } else {
            self.late_holds.extend(repeated);
        }
    }

    /// Has the next plans hold the kernel or the build, rather than fail the
    /// same way each time, until it is worth trying again. Gives why it waits
    /// if the same build failed before.
    fn remember_failure(&self, update: &ForeignUpdate) -> Option<HoldReason> {
        let path = self.target.maintainers();
        let mut maintainers = Maintainers::load(&path);
        let seen = maintainers.packages.get_mut(&update.name)?;
        let (version, cause) = (update.version.clone(), update.rebuild.as_ref()?.cause());
        let before = seen
            .failed
            .as_ref()
            .filter(|failed| failed.version == version && failed.cause == cause)
            .map_or(0, |failed| failed.times);
        let at = self.started.try_into().unwrap_or(i64::MAX);
        let failed = FailedBuild {
            version,
            cause,
            at,
            times: before.saturating_add(1),
        };
        let again = failed.again(at);
        seen.failed = Some(failed);
        // Unkept, the next update tries again.
        if let Err(error) = maintainers.save(&path) {
            eprintln!("{}: {error}", path.display());
        }
        (before > 0).then_some(HoldReason::BuildFailed { again })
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

/// The files of kernels to install, for a build to find where they will be.
pub(super) struct KernelTree {
    /// The folder with them.
    dir: PathBuf,
    /// The kernels to install.
    new: Kernels,
    /// The kernels installed that those replace.
    replaced: Kernels,
    /// The other releases installed, which stay.
    others: BTreeSet<String>,
}

impl KernelTree {
    /// Unpacks the kernels of `parts` into `dir`, with a place for each other
    /// release under `root`.
    fn unpack(handle: &Handle, root: &Path, dir: &Path, parts: &Parts) -> io::Result<Self> {
        remove_if_there(dir)?;
        let modules = dir.join(MODULES);
        let sources = dir.join(SOURCES);
        fs::create_dir_all(&modules)?;
        fs::create_dir_all(&sources)?;
        let mut new = Kernels::new();
        for links::Installing { name, path, .. } in &parts.files {
            let files = handle
                .files_in(path)
                .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
            let releases = files.iter().filter_map(|file| kernel_release(file));
            new.extend(releases.map(|release| (release.to_owned(), name.clone())));
            // bsdtar fails for a folder the package does not have.
            let has = |folder: &&str| files.iter().any(|file| Path::new(file).starts_with(folder));
            let folders: Vec<&str> = [MODULES, SOURCES].into_iter().filter(has).collect();
            if folders.is_empty() {
                continue;
            }
            let status = Command::new(BSDTAR)
                .args(["-x", "-p", "-f"])
                .arg(path)
                .arg("-C")
                .arg(dir)
                .args(folders)
                .stdin(Stdio::null())
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "bsdtar ended with {status} on {}",
                    path.display()
                )));
            }
        }
        let mut others = releases(&root.join(MODULES))?;
        others
            .retain(|release| !new.contains_key(release) && !parts.replaced.contains_key(release));
        for release in &others {
            fs::create_dir(modules.join(release))?;
        }
        // Such as /usr/src/linux-lts, which leads to that kernel's headers.
        for entry in fs::read_dir(root.join(SOURCES)).into_iter().flatten() {
            let entry = entry?;
            let link = sources.join(entry.file_name());
            if entry.file_type()?.is_symlink() && fs::symlink_metadata(&link).is_err() {
                symlink(fs::read_link(entry.path())?, link)?;
            }
        }
        Ok(Self {
            dir: dir.to_owned(),
            new,
            replaced: parts.replaced.clone(),
            others,
        })
    }

    /// What puts the files in their places for a build under systemd, as its
    /// properties.
    pub(super) fn mounts(&self) -> Vec<String> {
        let over = [MODULES, SOURCES].map(|folder| {
            format!(
                "BindReadOnlyPaths={}:/{folder}",
                self.dir.join(folder).display()
            )
        });
        let others = self
            .others
            .iter()
            .map(|release| format!("BindReadOnlyPaths=/{MODULES}/{release}"));
        over.into_iter().chain(others).collect()
    }

    /// The first release that a package with the files `built` has no module
    /// for, though it should: each that installs in place of one that the
    /// package's `installed` files have a module for, and each other such one.
    pub(super) fn lacks(&self, built: &[String], installed: &[String]) -> Option<&str> {
        let (built, installed) = (served(built), served(installed));
        let replaced = self.replaced.iter();
        let kernels: BTreeSet<&String> = replaced
            .filter(|(release, _)| installed.contains(release.as_str()))
            .map(|(_, kernel)| kernel)
            .collect();
        let new = self.new.iter();
        new.filter(|(_, kernel)| kernels.contains(kernel))
            .map(|(release, _)| release.as_str())
            .chain(
                self.others
                    .iter()
                    .map(String::as_str)
                    .filter(|other| installed.contains(other)),
            )
            .find(|release| !built.contains(release))
    }
}

/// The releases of the kernels whose files are in `modules`.
fn releases(modules: &Path) -> io::Result<BTreeSet<String>> {
    let mut releases = BTreeSet::new();
    let entries = match fs::read_dir(modules) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(releases),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if entry.path().join("pkgbase").is_file() {
            releases.extend(entry.file_name().into_string());
        }
    }
    Ok(releases)
}

fn remove_if_there(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
