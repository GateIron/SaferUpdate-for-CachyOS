// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeping the builds of what starts the machine, and of the modules made for
//! its kernels, while they wait: each is downloaded the night it is first
//! offered, and deleted once it can install no more.

use super::handle::Handle;
use super::preflight::Room;
use super::{Run, Stopped, now, watch};
use crate::Error;
use crate::kept::{Kept, KeptBuild, Standing, file_of};
use crate::offered::FirstOffered;
use crate::pacman::{configured_alpm, kernel_files};
use crate::plan::{ArchivedBuild, Status};
use pacmanconf::Config;
use std::path::Path;
use std::time::{Duration, Instant};

/// The longest a night's downloads may take, so that they are over before
/// the scheduled update; what is left is downloaded the next night.
const KEEPING_LIMIT: Duration = Duration::from_secs(45 * 60);

impl Run<'_> {
    /// Deletes the builds kept that can install no more, and returns the
    /// rest.
    pub(super) fn prune_kept(&self, config: &Config) -> Result<Kept, Error> {
        let dir = self.target.kept();
        let mut kept = Kept::load(&dir);
        let alpm = configured_alpm(config, &self.target.databases())?;
        let offered = FirstOffered::load(&self.target.first_offered());
        let now = i64::try_from(now()).unwrap_or(i64::MAX);
        let files = alpm
            .localdb()
            .pkgs()
            .iter()
            .map(|package| kernel_files(package));
        let kernels: Vec<_> = files.filter(|files| files.kernel.is_some()).collect();
        kept.prune(
            |name| {
                let offering = |db: &alpm::Db| Some(db.pkg(name).ok()?.version().to_string());
                Some(Standing {
                    installed: alpm.localdb().pkg(name).ok()?.version().to_string(),
                    offered: alpm.syncdbs().iter().find_map(offering)?,
                })
            },
            |build| self.rules.boot_wait_is_over(build, &offered, now),
            &kernels,
        );
        self.save_kept(&kept)?;
        Ok(kept)
    }

    /// Deletes each build kept that the plan installs and whose file libalpm
    /// refuses, at the signature level it installs the build at, and says
    /// whether there was one.
    pub(super) fn drop_damaged(&self, config: &Config) -> Result<bool, Error> {
        let Some(plan) = &self.plan else {
            return Ok(false);
        };
        let handle = self.open_handle(config)?;
        let alpm = handle.alpm();
        let level = |build: &ArchivedBuild| {
            let is_it = |name: &str, version: &str| build.name == name && build.version == version;
            let mut older = plan.archived().iter().map(|entry| &entry.build);
            if older.any(|older| is_it(&older.name, &older.version)) {
                return Some(alpm.remote_file_siglevel());
            }
            let mut installs = plan.packages().iter();
            installs.find(|entry| {
                entry.status == Status::Install
                    && is_it(&entry.package.name, &entry.package.version)
            })?;
            let mut dbs = alpm.syncdbs().iter();
            Some(dbs.find(|db| db.name() == build.repository)?.siglevel())
        };
        let kept = Kept::without_damaged(&self.target.kept(), |KeptBuild { build, .. }, path| {
            let Some(level) = level(build) else {
                return true;
            };
            let loaded = alpm.pkg_load(path.to_string_lossy().as_ref(), true, level);
            loaded
                .inspect_err(|error| {
                    eprintln!("{} {} is kept no more: {error}", build.name, build.version);
                })
                .is_ok()
        });
        if let Some(kept) = &kept {
            self.save_kept(kept)?;
        }
        Ok(kept.is_some())
    }

    /// Downloads the builds the plan found worth keeping that are not kept
    /// yet. One that cannot be downloaded is tried again the next night.
    pub(super) fn keep_waiting(&self, config: &Config) -> Result<(), Error> {
        let mut kept = self.prune_kept(config)?;
        let missing: Vec<&KeptBuild> = self
            .worth_keeping
            .iter()
            .filter(|kept_build| !kept.has(&kept_build.build.name, &kept_build.build.version))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let dir = self.target.kept();
        let mut handle = self.open_handle(config)?;
        handle
            .alpm_mut()
            .set_cachedirs([format!("{}/", dir.to_string_lossy())].iter())
            .map_err(Error::Transaction)?;
        let until = Instant::now() + KEEPING_LIMIT;
        for waiting in missing {
            let build = &waiting.build;
            let Some((size, urls)) = addresses(&handle, waiting) else {
                continue;
            };
            let mut room = Room::new(self.rules.btrfs_unallocated());
            room.need(&dir, size.saturating_add(self.rules.spare_root()));
            if let Err(refusal) = room.check() {
                eprintln!(
                    "{} {} is not kept while it waits: {refusal}",
                    build.name, build.version
                );
                return Ok(());
            }
            let mut last = None;
            for url in urls {
                let (fetched, stopped) = watch(
                    self.cancel,
                    handle.download_user(),
                    || Instant::now() > until,
                    || handle.fetch(&[&url]),
                );
                self.stop_if_asked()?;
                if stopped == Stopped::Early {
                    return Ok(());
                }
                match fetched.and_then(|paths| self.checked(&handle, waiting, &url, &paths)) {
                    Ok(downloaded) => {
                        kept.add(downloaded);
                        last = None;
                        break;
                    }
                    Err(error) => last = Some(error),
                }
            }
            // Also deletes what a failed download left.
            self.save_kept(&kept)?;
            if let Some(error) = last {
                eprintln!(
                    "cannot keep {} {} while it waits: {error}",
                    build.name, build.version
                );
            }
        }
        Ok(())
    }

    /// `waiting`, downloaded from `url` to the one path in `paths`, once
    /// libalpm accepts the file's signature and it holds that build.
    fn checked(
        &self,
        handle: &Handle,
        waiting: &KeptBuild,
        url: &str,
        paths: &[String],
    ) -> Result<KeptBuild, alpm::Error> {
        let path = self.target.kept().join(file_of(url));
        if paths != [path.to_string_lossy()] {
            return Err(alpm::Error::PkgNotFound);
        }
        let alpm = handle.alpm();
        let package = alpm.pkg_load(paths[0].as_str(), true, alpm.remote_file_siglevel())?;
        let build = &waiting.build;
        if package.name() != build.name || package.version().as_str() != build.version {
            return Err(alpm::Error::PkgInvalid);
        }
        let mut kept = waiting.clone();
        url.clone_into(&mut kept.build.url);
        kept.kernels = kernel_files(&package);
        kept.build.size = Some(path.metadata().map_err(|_| alpm::Error::System)?.len());
        Ok(kept)
    }

    fn save_kept(&self, kept: &Kept) -> Result<(), Error> {
        kept.save().map_err(|source| Error::State {
            path: self.target.kept(),
            source,
        })
    }
}

/// How much `waiting` downloads, and from where, the first mirror first, if
/// its repository still offers it.
fn addresses(handle: &Handle, waiting: &KeptBuild) -> Option<(u64, Vec<String>)> {
    let build = &waiting.build;
    let db = handle
        .alpm()
        .syncdbs()
        .iter()
        .find(|db| db.name() == build.repository)?;
    let package = db.pkg(build.name.as_str()).ok()?;
    if package.version().as_str() != build.version {
        return None;
    }
    let file = package
        .filename()
        .filter(|file| Path::new(file).file_name().is_some())?;
    let urls = db
        .servers()
        .iter()
        .map(|server| format!("{}/{file}", server.trim_end_matches('/')))
        .collect();
    Some((package.size().try_into().ok()?, urls))
}
