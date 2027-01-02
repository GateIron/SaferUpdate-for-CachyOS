// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! libalpm, set up to download and install a plan: the transaction it
//! builds from the plan, what that transaction needs, and its commit.

use super::Refusal;
use super::cancel::uid_of;
use super::images::Triggers;
use super::interrupted::{Add, Boot, Checked, FileId, Installing, Process, Removal, Source};
use super::links;
use super::progress::{Meter, Progress, Reporter};
use super::verify::{Build, Difference, Expected};
use crate::Error;
use crate::pacman::{Ignored, configured_alpm, installs_kernel, requires_signed_files};
use crate::plan::{self, Change, Plan, PlanEntry, Status};
use alpm::{
    Alpm, Depend, Event, LogLevel, Package, PackageFrom, PackageOperation, PackageReason, Pkg,
    PrepareData, Progress as AlpmProgress, SigLevel, TransFlag,
};
use pacmanconf::Config;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// What libalpm's callbacks share with the run.
#[derive(Debug)]
pub(super) struct Shared {
    pub(super) meter: Meter,
    pub(super) reporter: Reporter,
    /// Whether libalpm has started changing packages: from then on nothing
    /// can be put back.
    pub(super) installing: bool,
    /// How many packages libalpm has started changing, in every commit.
    pub(super) begun: usize,
    changing: Option<String>,
    /// The package or hook whose work libalpm is doing, scriptlets included.
    subject: Option<String>,
    /// What the run's record gives as errors: those libalpm logged, and what
    /// else a person is told.
    pub(super) errors: Vec<String>,
    /// Those of them that came once libalpm had started changing packages.
    pub(super) faults: Vec<String>,
    /// The services that could not be started again.
    pub(super) stopped: Vec<String>,
}

impl Shared {
    pub(super) fn new(reporter: Reporter) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            meter: Meter::new(0, 0),
            reporter,
            installing: false,
            begun: 0,
            changing: None,
            subject: None,
            errors: Vec::new(),
            faults: Vec::new(),
            stopped: Vec::new(),
        }))
    }

    /// Takes what libalpm says failed.
    fn fail(&mut self, message: String) {
        let error = self.about_subject(message);
        if self.installing {
            self.faults.push(error.clone());
        }
        self.errors.push(error);
    }

    /// `message`, naming the package or hook it is about.
    fn about_subject(&self, message: String) -> String {
        match &self.subject {
            Some(subject) if !names(&message, subject) => format!("{subject}: {message}"),
            _ => message,
        }
    }
}

/// Whether `message` has the package's or hook's `name` as a word of its own.
fn names(message: &str, name: &str) -> bool {
    message
        .split(|c: char| !c.is_ascii_alphanumeric() && !"@._+-".contains(c))
        .any(|word| word == name)
}

/// What a line a hook or a package's script printed says failed, without the
/// marks before it. DKMS's hook exits 0 whatever failed, so only its lines
/// tell: one names the command that failed and its status, 77 for a module not
/// made for that kernel. Other warnings, such as mkinitcpio's of missing
/// firmware, come on computers that start well.
fn failure(line: &str) -> Option<&str> {
    let line = line.trim();
    line.strip_prefix("==> ERROR: ").or_else(|| {
        line.strip_prefix("==> WARNING: ").filter(|said| {
            said.starts_with('`') && said.contains("' exited ") && !said.ends_with("' exited 77")
        })
    })
}

fn subject_of(operation: &PackageOperation<'_>) -> String {
    let (PackageOperation::Install(package)
    | PackageOperation::Upgrade(package, _)
    | PackageOperation::Reinstall(package, _)
    | PackageOperation::Downgrade(package, _)
    | PackageOperation::Remove(package)) = operation;
    package.name().to_owned()
}

/// Locks what the callbacks share. A callback that panicked leaves nothing
/// half done that matters here.
pub(super) fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// libalpm on the databases in one database path, set up as pacman's
/// configuration says, answering its questions as the plan needs.
pub(super) struct Handle {
    alpm: Alpm,
    configured: Ignored,
    download_user: Option<u32>,
}

impl Handle {
    pub(super) fn open(
        config: &Config,
        db_path: &Path,
        shared: &Arc<Mutex<Shared>>,
    ) -> Result<Self, Error> {
        let alpm = configured_alpm(config, db_path)?;
        // A package that failed part way is never reported as done.
        lock(shared).subject = None;
        let downloads = Arc::clone(shared);
        alpm.set_dl_cb((), move |file, event, ()| {
            let mut shared = lock(&downloads);
            if let Some(downloaded) = shared.meter.event(file, &event.event()) {
                shared.reporter.send(Progress::Download(downloaded));
            }
        });
        let packages = Arc::clone(shared);
        alpm.set_progress_cb((), move |progress, name, percent, total, done, ()| {
            let changes = matches!(
                progress,
                AlpmProgress::AddStart
                    | AlpmProgress::UpgradeStart
                    | AlpmProgress::DowngradeStart
                    | AlpmProgress::ReinstallStart
                    | AlpmProgress::RemoveStart
            );
            if !changes {
                return;
            }
            let mut shared = lock(&packages);
            // A large package is at 0 percent for many of its files, so its
            // name tells whether it has just started.
            if percent == 100 {
                shared.changing = None;
            } else if shared.changing.as_deref() != Some(name) {
                shared.changing = Some(name.to_owned());
                shared.installing = true;
                shared.begun += 1;
                shared.reporter.send(Progress::Package {
                    name: name.to_owned(),
                    done,
                    total,
                });
            }
        });
        let subjects = Arc::clone(shared);
        alpm.set_event_cb((), move |event, ()| {
            let subject = match event.event() {
                Event::PackageOperationStart(event) => Some(subject_of(&event.operation())),
                Event::HookRunStart(hook) => Some(hook.name().to_owned()),
                Event::PackageOperationDone(_) | Event::HookRunDone(_) => None,
                Event::ScriptletInfo(output) => {
                    if let Some(failure) = failure(output.line()) {
                        let mut shared = lock(&subjects);
                        let error = shared.about_subject(failure.to_owned());
                        if !shared.errors.contains(&error) {
                            shared.fail(failure.to_owned());
                        }
                    }
                    return;
                }
                _ => return,
            };
            lock(&subjects).subject = subject;
        });
        let log = Arc::clone(shared);
        alpm.set_log_cb((), move |level, message, ()| {
            let message = message.trim_end().to_owned();
            let mut shared = lock(&log);
            if level.contains(LogLevel::ERROR) {
                shared.fail(message);
            } else if level.contains(LogLevel::WARNING) {
                shared.reporter.send(Progress::Noted(message));
            }
        });
        Ok(Self {
            alpm,
            configured: Ignored::configured(config),
            download_user: config.download_user.as_deref().and_then(uid_of),
        })
    }

    /// What pacman's configuration ignores.
    pub(super) fn configured(&self) -> &Ignored {
        &self.configured
    }

    pub(super) fn download_user(&self) -> Option<u32> {
        self.download_user
    }

    /// Writes a line to pacman's log, as pacman writes the command it runs.
    pub(super) fn log(&self, line: &str) {
        let _ = self.alpm.log_action("SAFERUPDATE", format!("{line}\n"));
    }

    /// Starts a transaction that ignores what the plan holds back or removes,
    /// and what pacman's configuration ignores, but for what a person
    /// unlocked, taking the lock in the database path.
    pub(super) fn begin(
        &mut self,
        flags: TransFlag,
        plan: &Plan,
    ) -> Result<Transaction<'_>, Error> {
        let left = plan.left_ignored().cloned();
        let ignored = left.unwrap_or_else(|| self.configured.clone());
        let (installs, held): (Vec<&PlanEntry>, Vec<&PlanEntry>) = plan
            .packages()
            .iter()
            .partition(|entry| entry.status == Status::Install);
        let held = held.iter().map(|entry| entry.package.name.clone());
        let removed = plan.removals().iter().map(|removal| removal.name.clone());
        let ignored = ignored.with(held.chain(removed), |name| {
            installs.iter().any(|entry| entry.package.name == name)
        });
        self.begin_with(flags, &ignored, &plan.assumed())
    }

    /// Starts a transaction that installs one package's file, whatever else
    /// waits.
    pub(super) fn begin_alone(&mut self) -> Result<Transaction<'_>, Error> {
        let ignored = self.configured.clone();
        self.begin_with(TransFlag::NONE, &ignored, &[])
    }

    /// Whether pacman refuses a file it is handed unless signed by a key in
    /// its keyring.
    pub(super) fn requires_signed_files(&self) -> bool {
        requires_signed_files(&self.alpm)
    }

    pub(super) fn begin_again(
        &mut self,
        installing: &Installing,
    ) -> Result<Transaction<'_>, Error> {
        let ignored = self.configured.clone();
        self.begin_with(TransFlag::NONE, &ignored, &installing.assumed)
    }

    /// Starts a transaction with what is `ignored`, and takes the sonames
    /// `assumed` as installed.
    pub(super) fn begin_with(
        &mut self,
        flags: TransFlag,
        ignored: &Ignored,
        assumed: &[String],
    ) -> Result<Transaction<'_>, Error> {
        ignored.apply(&mut self.alpm).map_err(Error::Transaction)?;
        let assumed: Vec<Depend> = assumed
            .iter()
            .map(|soname| Depend::new(soname.as_str()))
            .collect();
        self.alpm
            .set_assume_installed(assumed.iter())
            .map_err(Error::Transaction)?;
        match self.alpm.trans_init(flags) {
            Ok(()) => Ok(Transaction {
                alpm: &mut self.alpm,
                loaded: Vec::new(),
            }),
            Err(alpm::Error::HandleLock) => Err(Error::Refused(Refusal::Locked(
                Path::new(self.alpm.dbpath()).join("db.lck"),
            ))),
            Err(error) => Err(Error::Transaction(error)),
        }
    }

    /// Downloads packages from these addresses into the cache, unless they
    /// are there already, with their signatures, and returns their paths.
    pub(super) fn fetch(&self, urls: &[&str]) -> Result<Vec<String>, alpm::Error> {
        if urls.is_empty() {
            return Ok(Vec::new());
        }
        Ok(self
            .alpm
            .fetch_pkgurl(urls.iter().copied())?
            .iter()
            .map(str::to_owned)
            .collect())
    }

    /// The files an installed package has, relative to the root.
    pub(super) fn installed_files(&self, package: &str) -> Vec<String> {
        let installed = self.alpm.localdb().pkg(package);
        installed.map_or_else(|_| Vec::new(), |package| file_names(package))
    }

    /// The files the package at `path` installs, relative to the root.
    pub(super) fn files_in(&self, path: &Path) -> Result<Vec<String>, alpm::Error> {
        let package = self
            .alpm
            .pkg_load(path.to_string_lossy().as_ref(), true, SigLevel::NONE)?;
        Ok(file_names(package.pkg()))
    }

    /// Bytes the package at `path` takes once installed.
    pub(super) fn size_of(&self, path: &Path) -> Result<u64, alpm::Error> {
        let path = path.to_string_lossy();
        let package = self.alpm.pkg_load(&*path, false, SigLevel::NONE)?;
        Ok(u64::try_from(package.pkg().isize()).unwrap_or(0))
    }

    /// The packages in the files `built` here.
    pub(super) fn read_built(
        &self,
        built: &[PathBuf],
    ) -> Result<Vec<links::Installing>, alpm::Error> {
        let read = |path: &PathBuf| {
            let file = path.to_string_lossy();
            let package = self.alpm.pkg_load(&*file, false, SigLevel::NONE)?;
            let package = package.pkg();
            Ok(links::Installing {
                name: package.name().to_owned(),
                version: package.version().to_string(),
                path: path.clone(),
                depends: package.depends().iter().map(ToString::to_string).collect(),
                built_elsewhere: true,
                archived: false,
            })
        };
        built.iter().map(read).collect()
    }

    /// The files all of `packages` install.
    pub(super) fn files_in_all(&self, packages: &[PathBuf]) -> Result<Vec<String>, Error> {
        let mut files = Vec::new();
        for package in packages {
            files.extend(self.files_in(package).map_err(Error::Install)?);
        }
        Ok(files)
    }

    pub(super) fn alpm(&self) -> &Alpm {
        &self.alpm
    }

    pub(super) fn alpm_mut(&mut self) -> &mut Alpm {
        &mut self.alpm
    }
}

fn file_names(package: &Pkg) -> Vec<String> {
    let files = package.files();
    files
        .files()
        .iter()
        .map(|file| String::from_utf8_lossy(file.name()).into_owned())
        .collect()
}

/// Released however it ends, which also gives up the lock.
pub(super) struct Transaction<'a> {
    alpm: &'a mut Alpm,
    /// The packages added from files of their own, by path, and the level
    /// each was checked at.
    loaded: Vec<(String, Checked)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Sizes {
    /// Bytes to download.
    pub(super) download: u64,
    /// Files to download.
    pub(super) files: usize,
    /// Bytes the installed packages grow by.
    pub(super) growth: u64,
    /// The installed kernels it installs again.
    pub(super) kernels: Vec<String>,
    /// The installed kernels whose boot images it builds again beside that,
    /// one after the other.
    pub(super) rebuilt: Vec<String>,
}

#[derive(Clone, Debug)]
pub(super) struct Added {
    pub(super) name: String,
    pub(super) version: String,
    /// The file's path when loaded from one, else its name in the cache.
    pub(super) file: String,
    pub(super) repository: Option<String>,
    pub(super) download_size: u64,
    /// What it says it needs.
    pub(super) depends: Vec<String>,
}

impl Transaction<'_> {
    /// Adds what the plan installs, with the archived builds and GateIron's
    /// releases from their files, and removes what the plan removes.
    pub(super) fn add_plan(&mut self, plan: &Plan, archived: &[String]) -> Result<(), Error> {
        self.sync_sysupgrade(false).map_err(Error::Transaction)?;
        let added: Vec<String> = plan
            .packages()
            .iter()
            .filter(|entry| {
                entry.status == Status::Install
                    && matches!(entry.package.change, Change::Dependency(_))
            })
            .map(|entry| entry.package.name.clone())
            .collect();
        self.add_named(&added)?;
        self.remove_planned(plan)?;
        for path in archived {
            self.add_file(path, Checked::Remote)
                .map_err(Error::Download)?;
        }
        // Loaded as pacman -U loads a file: its signature, by GateIron's own
        // key, which pacman's keyring has no reason to hold, was checked while
        // planning.
        for path in plan
            .gateiron_installs()
            .filter_map(|update| update.file.as_ref())
        {
            self.add_file(&path.to_string_lossy(), Checked::Local)
                .map_err(Error::Download)?;
        }
        Ok(())
    }

    /// Removes what the plan removes, at the versions it was planned for:
    /// another may be needed where that one was not.
    fn remove_planned(&self, plan: &Plan) -> Result<(), Error> {
        for removal in plan.removals() {
            let Ok(package) = self.localdb().pkg(removal.name.as_str()) else {
                let difference = Difference::NotRemoved(removal.name.clone());
                return Err(Error::Refused(Refusal::PlanMoved(vec![difference])));
            };
            if package.version().as_str() != removal.version {
                let difference = Difference::OtherRemoved {
                    name: removal.name.clone(),
                    planned: removal.version.clone(),
                    found: package.version().to_string(),
                };
                return Err(Error::Refused(Refusal::PlanMoved(vec![difference])));
            }
            self.trans_remove_pkg(package).map_err(Error::Transaction)?;
        }
        Ok(())
    }

    fn add_file(&mut self, path: &str, checked: Checked) -> Result<(), alpm::Error> {
        let level = match checked {
            Checked::Remote => self.remote_file_siglevel(),
            Checked::Local => self.local_file_siglevel(),
        };
        let package = self.alpm.pkg_load(path, true, level)?;
        self.alpm
            .trans_add_pkg(package)
            .map_err(|refused| refused.error)?;
        self.loaded.push((path.to_owned(), checked));
        Ok(())
    }

    /// Adds the packages among the files `built` that are named among
    /// `names`, and refuses one whose file names another.
    pub(super) fn add_built<'n>(
        &mut self,
        names: impl IntoIterator<Item = &'n str>,
        built: &[PathBuf],
    ) -> Result<(), Error> {
        let names: Vec<&str> = names.into_iter().collect();
        let level = self.local_file_siglevel();
        for path in built {
            let file = path.to_string_lossy();
            let package = self
                .alpm
                .pkg_load(&*file, true, level)
                .map_err(Error::Install)?;
            // makepkg's debug packages, and split packages not installed.
            if !names.contains(&package.name()) {
                continue;
            }
            self.alpm
                .trans_add_pkg(package)
                .map_err(|refused| Error::Transaction(refused.error))?;
            self.loaded.push((file.into_owned(), Checked::Local));
        }
        Ok(())
    }

    /// Adds and removes again what `installing` was doing when it was cut
    /// short, each package at the same version and from where it came. One
    /// from a repository downloads again if its file is gone from the cache,
    /// where libalpm deletes one it finds damaged. The error says why it
    /// cannot.
    pub(super) fn add_again(&mut self, installing: &Installing) -> Result<(), String> {
        for add in &installing.adds {
            if let Source::File { path, checked } = &add.source {
                let file = path.to_string_lossy();
                if !path.exists() {
                    return Err(format!("{file} is gone"));
                }
                self.add_file(&file, *checked)
                    .map_err(|error| format!("{file}: {error}"))?;
            }
        }
        self.add_offered(installing)?;
        for removal in &installing.removes {
            if let Ok(package) = self.localdb().pkg(removal.name.as_str())
                && package.version().as_str() == removal.version
            {
                self.trans_remove_pkg(package)
                    .map_err(|error| error.to_string())?;
            }
        }
        let overwritten = self.left_behind(installing);
        self.set_overwrite_files(overwritten.iter().map(String::as_str))
            .map_err(|error| error.to_string())
    }

    /// Adds those that come from a repository: whether there are any.
    pub(super) fn add_offered(&self, installing: &Installing) -> Result<bool, String> {
        let mut any = false;
        for add in &installing.adds {
            if let Source::Repository { name: repository } = &add.source {
                let package = self
                    .syncdbs()
                    .iter()
                    .find(|db| db.name() == repository)
                    .and_then(|db| db.pkg(add.name.as_str()).ok())
                    .filter(|package| package.version().as_str() == add.version)
                    .ok_or_else(|| {
                        format!("{repository} no longer has {} {}", add.name, add.version)
                    })?;
                self.trans_add_pkg(package)
                    .map_err(|refused| refused.error.to_string())?;
                any = true;
            }
        }
        Ok(any)
    }

    /// The files of the packages `installing` adds that the database no
    /// longer lists, as patterns that match each alone, that are on disk
    /// and owned by no package installed. libalpm checked before the commit
    /// that no such file was there, so each is one the commit itself wrote
    /// before it was cut short.
    fn left_behind(&self, installing: &Installing) -> Vec<String> {
        let local = self.localdb();
        let owned: HashSet<&[u8]> = local
            .pkgs()
            .iter()
            .flat_map(|package| package.files().files().iter().map(alpm::File::name))
            .collect();
        let root = Path::new(self.root());
        let mut left = Vec::new();
        for add in installing
            .adds
            .iter()
            .filter(|add| local.pkg(add.name.as_str()).is_err())
        {
            let file = match &add.source {
                Source::File { path, .. } => Some(path.clone()),
                Source::Repository { .. } => self
                    .trans_add()
                    .iter()
                    .find(|package| package.name() == add.name)
                    .and_then(|package| cached(self, package.filename().unwrap_or_default())),
            };
            // Read for its list of files alone: it is checked as it installs.
            let Some(package) = file.and_then(|file| {
                self.pkg_load(file.to_string_lossy().as_ref(), true, alpm::SigLevel::NONE)
                    .ok()
            }) else {
                continue;
            };
            left.extend(
                package
                    .files()
                    .files()
                    .iter()
                    .map(alpm::File::name)
                    .filter(|name| !owned.contains(name))
                    // A name that is not UTF-8 cannot be given to libalpm
                    // here, and conflicts: the commit then refuses.
                    .filter_map(|name| std::str::from_utf8(name).ok())
                    .filter(|name| !name.ends_with('/'))
                    .filter(|name| root.join(name).symlink_metadata().is_ok())
                    .map(literal),
            );
        }
        left
    }

    pub(super) fn remove_named(&self, names: &[String]) -> Result<(), Error> {
        for name in names {
            let package = self
                .localdb()
                .pkg(name.as_str())
                .map_err(Error::Transaction)?;
            self.trans_remove_pkg(package).map_err(Error::Transaction)?;
        }
        Ok(())
    }

    /// Adds packages by name, each from the first repository that has it.
    pub(super) fn add_named(&self, names: &[String]) -> Result<(), Error> {
        for name in names {
            let package = self
                .syncdbs()
                .iter()
                .find_map(|db| db.pkg(name.as_str()).ok())
                .ok_or_else(|| {
                    Error::Refused(Refusal::Unprepared(format!("no repository has {name}")))
                })?;
            self.trans_add_pkg(package)
                .map_err(|refused| Error::Transaction(refused.error))?;
        }
        Ok(())
    }

    /// Prepares the transaction, and then refuses unless it is the plan.
    pub(super) fn prepare(&mut self, expected: &Expected) -> Result<(), Error> {
        if let Err(error) = self.trans_prepare() {
            let reasons: Vec<String> = match error.data() {
                Some(PrepareData::UnsatisfiedDeps(missing)) => missing
                    .iter()
                    .map(|missing| format!("{} needs {}", missing.target(), missing.depend()))
                    .collect(),
                Some(PrepareData::ConflictingDeps(conflicts)) => conflicts
                    .iter()
                    .map(|conflict| {
                        format!(
                            "{} conflicts with {}",
                            conflict.package1().name(),
                            conflict.package2().name()
                        )
                    })
                    .collect(),
                _ => vec![error.error().to_string()],
            };
            return Err(Error::Refused(Refusal::Unprepared(reasons.join("; "))));
        }
        let differences = expected.differences(
            self.trans_add().iter().map(|package| {
                let build = Build {
                    version: package.version().to_string(),
                    repository: repository(package),
                };
                (package.name(), build)
            }),
            self.trans_remove().iter().map(|package| package.name()),
        );
        if differences.is_empty() {
            Ok(())
        } else {
            Err(Error::Refused(Refusal::PlanMoved(differences)))
        }
    }

    /// What the prepared transaction needs. Every kernel's boot images build
    /// again for a package `boot_packages` names, and for one that sets off a
    /// hook that builds them, by the files of the version installed: a
    /// repository does not list those of the next.
    pub(super) fn sizes(&self, boot_packages: &[String]) -> Sizes {
        let localdb = self.localdb();
        let mut sizes = Sizes::default();
        let mut grows: i64 = 0;
        let images = Triggers::read(self.hookdirs().iter().map(Path::new));
        let builds_images = |package: &Package| {
            let files = package.files();
            images.set_off_by(package.name(), files.files().iter().map(alpm::File::name))
        };
        let mut every_kernel = false;
        for package in self.trans_add() {
            let download = u64::try_from(package.download_size()).unwrap_or(0);
            sizes.download += download;
            sizes.files += usize::from(download > 0);
            grows += package.isize();
            every_kernel = every_kernel
                || boot_packages.iter().any(|name| name == package.name())
                || builds_images(package);
            if let Ok(installed) = localdb.pkg(package.name()) {
                grows -= installed.isize();
                every_kernel = every_kernel || builds_images(installed);
                if installs_kernel(installed) {
                    sizes.kernels.push(package.name().to_owned());
                }
            }
        }
        for package in self.trans_remove() {
            grows -= package.isize();
            every_kernel = every_kernel || builds_images(package);
        }
        if every_kernel {
            sizes.rebuilt = localdb
                .pkgs()
                .iter()
                .filter(|package| installs_kernel(package))
                .map(|package| package.name().to_owned())
                .collect();
        }
        sizes.growth = u64::try_from(grows).unwrap_or(0);
        sizes
    }

    pub(super) fn added(&self) -> Vec<Added> {
        self.trans_add()
            .iter()
            .map(|package| Added {
                name: package.name().to_owned(),
                version: package.version().to_string(),
                file: package.filename().unwrap_or_default().to_owned(),
                repository: repository(package),
                download_size: u64::try_from(package.download_size()).unwrap_or(0),
                depends: package.depends().iter().map(ToString::to_string).collect(),
            })
            .collect()
    }

    /// What the prepared transaction is to do, to keep while it commits from
    /// `started`. `dependencies` names those it adds that are marked as
    /// dependencies after.
    pub(super) fn installing(
        &self,
        dependencies: &[String],
        planned: &[plan::Removal],
        build_only: BTreeSet<String>,
        started: u64,
    ) -> std::io::Result<Installing> {
        let local = self.localdb();
        let (lock, _) = FileId::of(&Path::new(self.dbpath()).join("db.lck"))
            .ok_or_else(|| std::io::Error::other("pacman's lock is gone"))?;
        let adds = self
            .trans_add()
            .iter()
            .map(|package| {
                let installed = local.pkg(package.name()).ok();
                let source = if let Some(name) = repository(package) {
                    Source::Repository { name }
                } else {
                    let path = package.filename().unwrap_or_default();
                    let checked = self
                        .loaded
                        .iter()
                        .find(|(loaded, _)| loaded == path)
                        .map_or(Checked::Local, |(_, checked)| *checked);
                    Source::File {
                        path: PathBuf::from(path),
                        checked,
                    }
                };
                let dependency = installed.map_or_else(
                    || {
                        package.reason() == PackageReason::Depend
                            || dependencies.iter().any(|name| name == package.name())
                    },
                    |installed| installed.reason() == PackageReason::Depend,
                );
                Add {
                    name: package.name().to_owned(),
                    version: package.version().to_string(),
                    from: installed.map(|installed| installed.version().to_string()),
                    source,
                    dependency,
                }
            })
            .collect();
        let removes = self
            .trans_remove()
            .iter()
            .map(|package| Removal {
                name: package.name().to_owned(),
                version: package.version().to_string(),
                because: planned
                    .iter()
                    .find(|removal| removal.name == package.name())
                    .map(|removal| removal.because.clone()),
            })
            .collect();
        Ok(Installing {
            started,
            boot: Boot::current()?.id,
            process: Process::current()?,
            lock,
            adds,
            removes,
            assumed: self
                .assume_installed()
                .iter()
                .map(ToString::to_string)
                .collect(),
            build_only,
            done: false,
            cleared: false,
        })
    }

    /// Marks each package `installing` adds as a dependency or not, as it was
    /// to be.
    pub(super) fn keep_reasons(&self, installing: &Installing) -> Result<(), alpm::Error> {
        for add in &installing.adds {
            let reason = if add.dependency {
                PackageReason::Depend
            } else {
                PackageReason::Explicit
            };
            let package = self.localdb().pkg(add.name.as_str())?;
            if package.reason() != reason {
                package.set_reason(reason)?;
            }
        }
        Ok(())
    }

    /// Commits it. Before its download libalpm checks nothing; after it,
    /// every checksum and signature, then the files, then installs.
    pub(super) fn commit(&mut self) -> Result<(), alpm::Error> {
        self.trans_commit().map_err(|error| error.error())
    }

    /// Why its commit failed with `error`, naming the packages when files
    /// are in the way. Found again here: alpm 5.0.2 gives the files libalpm
    /// found as conflicts between packages, which they are not.
    pub(super) fn failed(&self, error: alpm::Error) -> Error {
        if error != alpm::Error::FileConflicts {
            return Error::Install(error);
        }
        let root = Path::new(self.root());
        let said: Vec<String> = self
            .trans_add()
            .iter()
            .filter_map(|package| {
                let files = package.files();
                let own = self.localdb().pkg(package.name()).ok();
                files
                    .files()
                    .iter()
                    .filter_map(|file| std::str::from_utf8(file.name()).ok())
                    .find(|name| {
                        !name.ends_with('/')
                            && root.join(name).symlink_metadata().is_ok()
                            && own.is_none_or(|own| own.files().contains(*name).is_none())
                    })
                    .map(|name| in_the_way(package.name(), name, self.owner(name)))
            })
            .collect();
        if said.is_empty() {
            Error::Install(error)
        } else {
            Error::FileConflict(said.join(" "))
        }
    }

    fn owner(&self, name: &str) -> Option<&str> {
        self.localdb()
            .pkgs()
            .iter()
            .find(|package| package.files().contains(name).is_some())
            .map(|package| package.name())
    }

    /// Marks packages installed as dependencies, as libalpm marks those it
    /// pulls in itself: naming a package makes it explicit.
    pub(super) fn mark_dependencies(&self, names: &[String]) -> Result<(), alpm::Error> {
        for name in names {
            self.localdb()
                .pkg(name.as_str())?
                .set_reason(PackageReason::Depend)?;
        }
        Ok(())
    }
}

/// `owner` is the installed package that has `file`, if one does.
fn in_the_way(package: &str, file: &str, owner: Option<&str>) -> String {
    match owner {
        Some(owner) => format!(
            "{package} could not be updated because it conflicts with {owner}, which is also \
             installed. Remove the one you don't want, then update again."
        ),
        None => format!(
            "{package} could not be updated because /{file} already exists, and no package put it \
             there. Move it somewhere else, then update again."
        ),
    }
}

impl Deref for Transaction<'_> {
    type Target = Alpm;

    fn deref(&self) -> &Alpm {
        self.alpm
    }
}

impl DerefMut for Transaction<'_> {
    fn deref_mut(&mut self) -> &mut Alpm {
        self.alpm
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        let _ = self.alpm.trans_release();
    }
}

fn cached(alpm: &Alpm, name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    alpm.cachedirs()
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.exists())
}

/// A pattern, as libalpm's `--overwrite` matches with fnmatch, that matches
/// the path `name` and nothing else.
fn literal(name: &str) -> String {
    let mut pattern = String::with_capacity(name.len());
    for character in name.chars() {
        if matches!(character, '\\' | '*' | '?' | '[') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern
}

/// The repository a package comes from: none for one loaded from its file.
fn repository(package: &Package) -> Option<String> {
    (package.origin() == PackageFrom::SyncDb)
        .then(|| package.db().map(|db| db.name().to_owned()))
        .flatten()
}

/// Where each added package's file is: its own path, or the first cache
/// directory that has it.
pub(super) fn located(alpm: &Alpm, added: &[Added]) -> Vec<(Added, PathBuf)> {
    added
        .iter()
        .filter_map(|target| {
            let path = Path::new(&target.file);
            let path = if path.is_absolute() {
                path.to_owned()
            } else {
                alpm.cachedirs()
                    .iter()
                    .map(|dir| Path::new(dir).join(path))
                    .find(|path| path.exists())?
            };
            Some((target.clone(), path))
        })
        .collect()
}
