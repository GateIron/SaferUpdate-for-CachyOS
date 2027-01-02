// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Installing again what a run cut short was installing, from the files it had
//! downloaded, and from new copies of those the cut damaged.

use super::handle::{Handle, Transaction};
use super::interrupted::{Boot, Checked, FileId, Installing, Process, Source};
use super::verify::Expected;
use super::{Progress, Refusal, Run, Step, lock, progress, watch};
use crate::Error;
use alpm::TransFlag;
use pacmanconf::Config;
use std::fs;
use std::io;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

/// How long sign-in waits for the network, which may come up after the start
/// has begun to finish the run.
const NETWORK: Duration = Duration::from_secs(60);
/// How long from when there is a route until names resolve.
const SETTLING: Duration = Duration::from_secs(3);
/// libalpm deletes the files it finds damaged, and not always all at once.
const TRIES: usize = 3;

impl Run<'_> {
    pub(super) fn again(&self, config: &Config, installing: &Installing) -> Result<(), Error> {
        let _inhibitor = self.inhibit();
        let said = lock(&self.shared).errors.len();
        let Err(error) = self.install_again(config, installing) else {
            return Ok(());
        };
        if lock(&self.shared).installing || matches!(error, Error::Refused(Refusal::Locked(_))) {
            return Err(error);
        }
        let mut installing = installing.clone();
        self.download_again(config, &mut installing)?;
        // What was wrong with the files is put right.
        lock(&self.shared).errors.truncate(said);
        self.install_again(config, &installing)
    }

    fn install_again(&self, config: &Config, installing: &Installing) -> Result<(), Error> {
        let mut handle = Handle::open(config, Path::new(&config.db_path), &self.shared)?;
        let local = handle.alpm().localdb();
        let expected = Expected::again(installing, |name, version| {
            local
                .pkg(name)
                .is_ok_and(|package| package.version().as_str() == version)
        });
        self.report(Progress::Step(Step::Installing));
        handle.log("Running 'saferupdate finish'");
        let mut transaction = handle.begin_again(installing)?;
        transaction.add_again(installing).map_err(unprepared)?;
        transaction.prepare(&expected)?;
        let dependencies: Vec<String> = installing
            .adds
            .iter()
            .filter(|add| add.dependency)
            .map(|add| add.name.clone())
            .collect();
        self.commit(&mut transaction, &dependencies, Some(installing))?;
        if let Err(error) = transaction.keep_reasons(installing) {
            self.report(Progress::Warning(format!(
                "cannot mark the packages installed again as they were: {error}"
            )));
        }
        Ok(())
    }

    /// Downloads each file of `installing` that is damaged or gone, from
    /// CachyOS's archive where the mirrors have it no more. libalpm checks
    /// each as it does any it downloads.
    fn download_again(&self, config: &Config, installing: &mut Installing) -> Result<(), Error> {
        self.report(Progress::Step(Step::Downloading));
        let mut tries = 0;
        loop {
            let online = has_route();
            let Err(error) = self.try_to_download(config, installing) else {
                return Ok(());
            };
            self.stop_if_asked()?;
            match error {
                Error::Download(alpm::Error::Retrieve) if online => return Err(error),
                Error::Download(alpm::Error::Retrieve) => {
                    if !wait_for_route() {
                        return Err(error);
                    }
                }
                Error::Download(_) if tries + 1 < TRIES => tries += 1,
                _ => return Err(error),
            }
        }
    }

    fn try_to_download(&self, config: &Config, installing: &mut Installing) -> Result<(), Error> {
        let mut handle = Handle::open(config, Path::new(&config.db_path), &self.shared)?;
        let archive = self.target.archive.as_deref();
        let archive = archive.unwrap_or_else(|| self.rules.archive_url());
        let folders: Vec<(&String, String)> = self
            .rules
            .archive_repositories()
            .iter()
            .map(|repository| (repository, format!("{archive}{repository}")))
            .collect();
        for add in &mut installing.adds {
            let Source::File {
                path,
                checked: Checked::Remote,
            } = &mut add.source
            else {
                continue;
            };
            if handle.is_whole(path) {
                continue;
            }
            let Some(file) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let signature = path.with_file_name(format!("{file}.sig"));
            let urls: Vec<String> = folders
                .iter()
                .map(|(_, folder)| format!("{folder}/{file}"))
                .collect();
            // libalpm would take it from the cache as it is.
            for damaged in [&*path, &signature] {
                let _ = fs::remove_file(damaged);
            }
            let fetched = urls
                .iter()
                .find_map(|url| handle.fetch(&[url]).ok()?.into_iter().next());
            let fetched = fetched.ok_or(Error::Download(alpm::Error::Retrieve))?;
            *path = fetched.into();
        }
        for (repository, folder) in &folders {
            handle.add_server(repository, folder)?;
        }
        let user = handle.download_user();
        let mut transaction = handle.begin_downloading()?;
        if !transaction.add_offered(installing).map_err(unprepared)? {
            return Ok(());
        }
        transaction
            .trans_prepare()
            .map_err(|error| Error::Transaction(error.error()))?;
        self.keep_locked(config, installing)?;
        let sizes = transaction.sizes(self.rules.boot_packages());
        lock(&self.shared).meter = progress::Meter::new(sizes.download, sizes.files);
        let (committed, _) = watch(self.cancel, user, || false, || transaction.commit());
        committed.map_err(Error::Download)
    }

    /// Keeps `installing` as what pacman's lock, taken just now, is for, so
    /// that the next start knows it should this be cut short too.
    fn keep_locked(&self, config: &Config, installing: &Installing) -> Result<(), Error> {
        let path = Installing::path(&self.target.state_dir);
        let locked = || {
            let (lock, _) = FileId::of(&Path::new(&config.db_path).join("db.lck"))
                .ok_or_else(|| io::Error::other("pacman's lock is gone"))?;
            Ok(Installing {
                boot: Boot::current()?.id,
                process: Process::current()?,
                lock,
                ..installing.clone()
            })
        };
        let locked = locked().map_err(|source| Error::State {
            path: path.clone(),
            source,
        })?;
        locked.keep(&path)
    }
}

impl Handle {
    /// Whether the file at `path`, downloaded from an address of its own, is
    /// whole and its signature good.
    fn is_whole(&self, path: &Path) -> bool {
        let level = self.alpm().remote_file_siglevel();
        let file = path.to_string_lossy();
        self.alpm().pkg_load(&*file, true, level).is_ok()
    }

    /// Has what `repository`'s mirrors do not have come from `server`.
    fn add_server(&mut self, repository: &str, server: &str) -> Result<(), Error> {
        let mut databases = self.alpm_mut().syncdbs_mut().iter();
        match databases.find(|db| db.name() == repository) {
            Some(db) => db.add_server(server).map_err(Error::Transaction),
            None => Ok(()),
        }
    }

    /// Starts a transaction that only downloads, whatever its packages need.
    fn begin_downloading(&mut self) -> Result<Transaction<'_>, Error> {
        let ignored = self.configured().clone();
        self.begin_with(TransFlag::DOWNLOAD_ONLY | TransFlag::NO_DEPS, &ignored, &[])
    }
}

fn unprepared(why: String) -> Error {
    Error::Refused(Refusal::Unprepared(why))
}

/// Whether there is a route to the internet, as the kernel lists them.
fn has_route() -> bool {
    let has = |path, is_default: fn(&[&str]) -> bool| {
        fs::read_to_string(path).is_ok_and(|routes| {
            let mut routes = routes.lines();
            routes.any(|route| is_default(&route.split_whitespace().collect::<Vec<_>>()))
        })
    };
    has("/proc/net/route", |route| {
        route.get(1) == Some(&"00000000") && route.get(7) == Some(&"00000000")
    }) || has("/proc/net/ipv6_route", |route| {
        // The kernel keeps one to nowhere on the loopback device.
        route.get(1) == Some(&"00")
            && route[0].bytes().all(|digit| digit == b'0')
            && route.last() != Some(&"lo")
    })
}

/// Waits for a route: whether there is one.
fn wait_for_route() -> bool {
    let started = Instant::now();
    while !has_route() {
        if started.elapsed() > NETWORK {
            return false;
        }
        thread::sleep(Duration::from_millis(500));
    }
    thread::sleep(SETTLING);
    true
}
