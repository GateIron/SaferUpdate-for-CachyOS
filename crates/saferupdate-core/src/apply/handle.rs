// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! libalpm, set up to download and install a plan: the transaction it
//! builds from the plan, what that transaction needs, and its commit.

use super::Refusal;
use super::cancel::uid_of;
use super::progress::{Meter, Progress, Reporter};
use super::verify::{Build, Expected};
use crate::Error;
use crate::pacman::{configured_alpm, installs_kernel};
use crate::plan::{Change, Plan, Status};
use alpm::{
    Alpm, Depend, LogLevel, Package, PackageFrom, PackageReason, PrepareData,
    Progress as AlpmProgress, TransFlag,
};
use pacmanconf::Config;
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
    /// The errors libalpm logged, for the record.
    pub(super) errors: Vec<String>,
}

impl Shared {
    pub(super) fn new(reporter: Reporter) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            meter: Meter::new(0, 0),
            reporter,
            installing: false,
            errors: Vec::new(),
        }))
    }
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
    ignored: Vec<String>,
    download_user: Option<u32>,
}

impl Handle {
    pub(super) fn open(
        config: &Config,
        db_path: &Path,
        shared: &Arc<Mutex<Shared>>,
    ) -> Result<Self, Error> {
        let alpm = configured_alpm(config, db_path)?;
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
            if changes && percent == 0 {
                let mut shared = lock(&packages);
                shared.installing = true;
                shared.reporter.send(Progress::Package {
                    name: name.to_owned(),
                    done,
                    total,
                });
            }
        });
        let log = Arc::clone(shared);
        alpm.set_log_cb((), move |level, message, ()| {
            let message = message.trim_end().to_owned();
            let mut shared = lock(&log);
            if level.contains(LogLevel::ERROR) {
                shared.errors.push(message);
            } else if level.contains(LogLevel::WARNING) {
                shared.reporter.send(Progress::Warning(message));
            }
        });
        Ok(Self {
            alpm,
            ignored: config.ignore_pkg.clone(),
            download_user: config.download_user.as_deref().and_then(uid_of),
        })
    }

    /// The user pacman downloads as, if any.
    pub(super) fn download_user(&self) -> Option<u32> {
        self.download_user
    }

    /// Writes a line to pacman's log, as pacman writes the command it runs.
    pub(super) fn log(&self, line: &str) {
        let _ = self.alpm.log_action("SAFERUPDATE", format!("{line}\n"));
    }

    /// Starts a transaction that ignores what pacman's configuration
    /// ignores and what the plan holds back, taking the lock in the
    /// database path.
    pub(super) fn begin(
        &mut self,
        flags: TransFlag,
        plan: &Plan,
    ) -> Result<Transaction<'_>, Error> {
        let held = plan
            .packages()
            .iter()
            .filter(|entry| entry.status != Status::Install)
            .map(|entry| entry.package.name.clone());
        let ignored: Vec<String> = self.ignored.iter().cloned().chain(held).collect();
        self.alpm
            .set_ignorepkgs(ignored.iter())
            .map_err(Error::Transaction)?;
        let assumed: Vec<Depend> = plan
            .assumed()
            .iter()
            .map(|soname| Depend::new(soname.as_str()))
            .collect();
        self.alpm
            .set_assume_installed(assumed.iter())
            .map_err(Error::Transaction)?;
        match self.alpm.trans_init(flags) {
            Ok(()) => Ok(Transaction(&mut self.alpm)),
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

    pub(super) fn alpm(&self) -> &Alpm {
        &self.alpm
    }

    pub(super) fn alpm_mut(&mut self) -> &mut Alpm {
        &mut self.alpm
    }
}

/// A transaction, released however it ends, which also takes out the lock.
pub(super) struct Transaction<'a>(&'a mut Alpm);

/// What a prepared transaction needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Sizes {
    /// Bytes to download.
    pub(super) download: u64,
    /// Files to download.
    pub(super) files: usize,
    /// Bytes the installed packages grow by.
    pub(super) growth: u64,
    /// The installed kernels whose boot images it rebuilds.
    pub(super) kernels: Vec<String>,
}

/// A package the transaction installs, and where it will be once
/// downloaded.
#[derive(Clone, Debug)]
pub(super) struct Added {
    pub(super) name: String,
    pub(super) depends: Vec<String>,
    /// The file's path when loaded from one, else its name in the cache.
    pub(super) file: String,
    pub(super) repository: Option<String>,
    pub(super) download_size: u64,
}

impl Transaction<'_> {
    /// Adds what the plan installs: the upgrade, the packages it adds, and
    /// the archived builds and GateIron's releases, from their files.
    pub(super) fn add_plan(&self, plan: &Plan, archived: &[String]) -> Result<(), Error> {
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
        let level = self.remote_file_siglevel();
        for path in archived {
            let package = self
                .pkg_load(path.as_str(), true, level)
                .map_err(Error::Download)?;
            self.trans_add_pkg(package)
                .map_err(|refused| Error::Transaction(refused.error))?;
        }
        // Downloaded from a release, but loaded as pacman -U loads a file:
        // its signature by GateIron's own key, which pacman's keyring has
        // no reason to hold, was checked while planning.
        let level = self.local_file_siglevel();
        for path in plan
            .gateiron_installs()
            .filter_map(|update| update.file.as_ref())
        {
            let file = path.to_string_lossy();
            let package = self
                .pkg_load(&*file, true, level)
                .map_err(Error::Download)?;
            self.trans_add_pkg(package)
                .map_err(|refused| Error::Transaction(refused.error))?;
        }
        Ok(())
    }

    /// Adds the packages among the files `built` that are named among
    /// `names`, and refuses one whose file names another.
    pub(super) fn add_built<'n>(
        &self,
        names: impl IntoIterator<Item = &'n str>,
        built: &[PathBuf],
    ) -> Result<(), Error> {
        let names: Vec<&str> = names.into_iter().collect();
        let level = self.local_file_siglevel();
        for path in built {
            let file = path.to_string_lossy();
            let package = self.pkg_load(&*file, true, level).map_err(Error::Install)?;
            // makepkg's debug packages, and split packages not installed.
            if !names.contains(&package.name()) {
                continue;
            }
            self.trans_add_pkg(package)
                .map_err(|refused| Error::Transaction(refused.error))?;
        }
        Ok(())
    }

    /// Removes the installed packages `names`.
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

    /// What the prepared transaction needs, with `boot_packages` naming the
    /// packages that rebuild every kernel's boot images.
    pub(super) fn sizes(&self, boot_packages: &[String]) -> Sizes {
        let localdb = self.localdb();
        let mut sizes = Sizes::default();
        let mut grows: i64 = 0;
        let mut every_kernel = false;
        for package in self.trans_add() {
            let download = u64::try_from(package.download_size()).unwrap_or(0);
            sizes.download += download;
            sizes.files += usize::from(download > 0);
            grows += package.isize();
            every_kernel |= boot_packages.iter().any(|name| name == package.name());
            if let Ok(installed) = localdb.pkg(package.name()) {
                grows -= installed.isize();
                if installs_kernel(installed) {
                    sizes.kernels.push(package.name().to_owned());
                }
            }
        }
        for package in self.trans_remove() {
            grows -= package.isize();
        }
        if every_kernel {
            sizes.kernels = localdb
                .pkgs()
                .iter()
                .filter(|package| installs_kernel(package))
                .map(|package| package.name().to_owned())
                .collect();
        }
        sizes.growth = u64::try_from(grows).unwrap_or(0);
        sizes
    }

    /// The packages it installs.
    pub(super) fn added(&self) -> Vec<Added> {
        self.trans_add()
            .iter()
            .map(|package| Added {
                name: package.name().to_owned(),
                depends: package.depends().iter().map(ToString::to_string).collect(),
                file: package.filename().unwrap_or_default().to_owned(),
                repository: repository(package),
                download_size: u64::try_from(package.download_size()).unwrap_or(0),
            })
            .collect()
    }

    /// Commits it. Before its download libalpm checks nothing; after it,
    /// every checksum and signature, then the files, then installs.
    pub(super) fn commit(&mut self) -> Result<(), alpm::Error> {
        self.trans_commit().map_err(|error| error.error())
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

impl Deref for Transaction<'_> {
    type Target = Alpm;

    fn deref(&self) -> &Alpm {
        self.0
    }
}

impl DerefMut for Transaction<'_> {
    fn deref_mut(&mut self) -> &mut Alpm {
        self.0
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        let _ = self.0.trans_release();
    }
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
