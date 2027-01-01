// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! SaferUpdate updating itself before anything else, so that its newest build
//! decides what the rest of the update does. It installs alone, from its
//! signed release, when it needs nothing that is not installed; else it
//! installs with the rest. While pacman waits with its old library, and the
//! release is built for the new one, the release's build for the old one
//! installs instead. Temporary, with the rules' `[gateiron]`.

use super::handle::Handle;
use super::interrupted::Installing;
use super::verify::Expected;
use super::{Progress, Run, RunLock, Step, Update, links};
use crate::Error;
use crate::gateiron::{self, OWN};
use crate::plan::{ForeignUpdate, Unsigned};
use crate::sources::{Release, Releases};
use alpm_utils::DbListExt;
use pacmanconf::Config;
use std::collections::BTreeSet;
use std::path::Path;

impl Update<'_> {
    /// SaferUpdate's newest release, when it is newer than the build
    /// installed and nothing known keeps it from installing by itself. Once
    /// its file is kept, that takes in what the file says, so that one that
    /// has to wait is not offered again and again.
    ///
    /// # Errors
    ///
    /// When pacman's configuration or databases cannot be read, or the
    /// release cannot be.
    pub fn newer_itself(&self, releases: &mut dyn Releases) -> Result<Option<Release>, Error> {
        let run = Run::new(self);
        let config = self.target.config()?;
        // A run cut short is finished first, and what an update refuses to
        // run on is said by the update.
        if Installing::path(&self.target.state_dir).exists() || run.preflight(&config).is_err() {
            return Ok(None);
        }
        let handle = Handle::open(&config, Path::new(&config.db_path), &run.shared)?;
        let Some(installed) = installed(&handle) else {
            return Ok(None);
        };
        let newer = gateiron::newer(OWN, &installed, self.rules, releases);
        let Some(release) = newer.map_err(|why| Error::Itself { why })? else {
            return Ok(None);
        };
        // Known before anything is downloaded, and of every release.
        let unsigned = if self.rules.gateiron_keys().is_empty() {
            Some(Unsigned::NoKey)
        } else {
            handle
                .requires_signed_files()
                .then_some(Unsigned::KeyringRequired)
        };
        if let Some(unsigned) = unsigned {
            let why = unsigned.to_string();
            return Err(Error::Itself { why });
        }
        if releases.keeps(&release) {
            run.itself(&handle, &installed, &release, releases)?;
        }
        Ok(Some(release))
    }

    /// Installs `release`, which [`Update::newer_itself`] gave, and nothing
    /// else, and says whether it did: not when that release or a newer one
    /// was installed meanwhile. No record is kept: the run it goes before
    /// keeps its own.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when a run is going, [`Error::Itself`] when the
    /// release has to wait, and any error installing meets.
    pub fn update_itself(
        &self,
        release: &Release,
        releases: &mut dyn Releases,
    ) -> Result<bool, Error> {
        let run = Run::new(self);
        let _lock = RunLock::take(&self.target.state_dir)?;
        let config = self.target.config()?;
        self.reporter.send(Progress::Step(Step::Downloading));
        let mut handle = Handle::open(&config, Path::new(&config.db_path), &run.shared)?;
        let is_older = |installed: &String| release.is_newer_than(installed);
        let Some(installed) = installed(&handle).filter(is_older) else {
            return Ok(false);
        };
        let update = run.itself(&handle, &installed, release, releases)?;
        run.stop_if_asked()?;
        run.install_itself(&config, &mut handle, &update)?;
        Ok(true)
    }
}

impl Run<'_> {
    /// The update to SaferUpdate from `release`, or from its build for the
    /// libalpm in use when that one does not run on what is installed. The
    /// error is why the first has to wait.
    fn itself(
        &self,
        handle: &Handle,
        installed: &str,
        release: &Release,
        releases: &mut dyn Releases,
    ) -> Result<ForeignUpdate, Error> {
        let newest = self.signed(handle, installed, release, releases)?;
        let waits = match runs_here(handle, newest) {
            Ok(update) => return Ok(update),
            Err(waits) => waits,
        };
        let build = release.for_libalpm(alpm::version());
        let fits = self
            .signed(handle, installed, &build, releases)
            .and_then(|update| runs_here(handle, update))
            .and_then(|update| {
                // Else the release could never take its place.
                if release.is_newer_than(&update.version) {
                    return Ok(update);
                }
                let why = format!("{} is not older than the release", update.version);
                Err(Error::Itself { why })
            });
        fits.map_err(|why| {
            eprintln!("{}: {why}", build.url);
            waits
        })
    }

    /// The update to SaferUpdate from `release`, downloaded unless it is
    /// kept, and checked to be signed.
    fn signed(
        &self,
        handle: &Handle,
        installed: &str,
        release: &Release,
        releases: &mut dyn Releases,
    ) -> Result<ForeignUpdate, Error> {
        let signed_files = handle.requires_signed_files();
        let (update, unsigned) =
            gateiron::released(OWN, installed, release, signed_files, self.rules, releases)
                .map_err(|why| Error::Itself { why })?;
        match unsigned {
            Some(unsigned) => Err(Error::Itself {
                why: unsigned.to_string(),
            }),
            None => Ok(update),
        }
    }

    fn install_itself(
        &self,
        config: &Config,
        handle: &mut Handle,
        update: &ForeignUpdate,
    ) -> Result<(), Error> {
        self.report(Progress::Step(Step::Installing));
        let _inhibitor = self.inhibit();
        handle.log("Running 'saferupdate update', SaferUpdate itself first");
        let mut transaction = handle.begin_alone()?;
        transaction.add_built([update.name.as_str()], update.file.as_slice())?;
        transaction.prepare(&Expected::built([update]))?;
        self.room(config, &transaction)
            .check()
            .map_err(Error::Refused)?;
        self.commit(&mut transaction, &[], None)
    }
}

/// The version of SaferUpdate installed, when it updates from its releases:
/// not where a repository has it, nor where pacman's configuration holds it.
fn installed(handle: &Handle) -> Option<String> {
    let alpm = handle.alpm();
    let package = alpm.localdb().pkg(OWN).ok()?;
    (!package.should_ignore() && alpm.syncdbs().pkg(OWN).is_err())
        .then(|| package.version().to_string())
}

/// `update`, when it runs on what is installed.
fn runs_here(handle: &Handle, update: ForeignUpdate) -> Result<ForeignUpdate, Error> {
    let waits = |why: String| Error::Itself { why };
    let local = handle.alpm().localdb().pkgs();
    if let Some(unmet) = update
        .depends
        .iter()
        .find(|dependency| local.find_satisfier(dependency.as_str()).is_none())
    {
        return Err(waits(format!("it needs {unmet}")));
    }
    let installing: Vec<links::Installing> = update
        .file
        .iter()
        .map(|file| links::Installing {
            name: update.name.clone(),
            version: update.version.clone(),
            path: file.clone(),
            depends: Vec::new(),
            built_elsewhere: true,
            archived: false,
        })
        .collect();
    let installed = links::Installed::read(handle.alpm(), &BTreeSet::new(), &BTreeSet::new());
    let contents = links::read(&installing)?;
    let lacked = links::check(&installing, &contents, &BTreeSet::new(), &installed)?;
    match lacked.first() {
        Some(lacked) => Err(waits(lacked.to_string())),
        None => Ok(update),
    }
}
