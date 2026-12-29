// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! SaferUpdate updating itself before anything else, so that its newest
//! build decides what the rest of the update does. It installs alone, from
//! its signed release, and only where what is installed already does for it:
//! one that needs more installs with the rest, as any update.
//! Temporary, with the rules' `[gateiron]`.

use super::handle::Handle;
use super::interrupted::Installing;
use super::verify::Expected;
use super::{Progress, Run, RunLock, Step, Update, links};
use crate::Error;
use crate::gateiron::{self, OWN};
use crate::plan::ForeignUpdate;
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
        if releases.keeps(&release) {
            run.itself(&handle, &installed, &release, releases)?;
        }
        Ok(Some(release))
    }

    /// Installs `release`, which [`Update::newer_itself`] gave, and nothing
    /// else. No record is kept: the run it goes before keeps its own.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when a run is going, [`Error::Itself`] when the
    /// release has to wait, and any error installing meets.
    pub fn update_itself(
        &self,
        release: &Release,
        releases: &mut dyn Releases,
    ) -> Result<(), Error> {
        let run = Run::new(self);
        let _lock = RunLock::take(&self.target.state_dir)?;
        let config = self.target.config()?;
        self.reporter.send(Progress::Step(Step::Downloading));
        let mut handle = Handle::open(&config, Path::new(&config.db_path), &run.shared)?;
        let Some(installed) = installed(&handle) else {
            return Ok(());
        };
        let update = run.itself(&handle, &installed, release, releases)?;
        self.stop_if_asked()?;
        run.install_itself(&config, &mut handle, &update)
    }
}

impl Run<'_> {
    /// The update to SaferUpdate from `release`, downloaded unless it is
    /// kept, and checked to be signed and to run on what is installed.
    fn itself(
        &self,
        handle: &Handle,
        installed: &str,
        release: &Release,
        releases: &mut dyn Releases,
    ) -> Result<ForeignUpdate, Error> {
        let waits = |why: String| Error::Itself { why };
        let signed_files = handle.requires_signed_files();
        let (update, unsigned) =
            gateiron::released(OWN, installed, release, signed_files, self.rules, releases)
                .map_err(waits)?;
        if let Some(unsigned) = unsigned {
            return Err(waits(unsigned.to_string()));
        }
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
                built_elsewhere: true,
            })
            .collect();
        let installed = links::Installed::read(handle.alpm(), &BTreeSet::new());
        let lacked = links::check(&installing, &BTreeSet::new(), &installed)?;
        match lacked.first() {
            Some(lacked) => Err(waits(lacked.to_string())),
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
