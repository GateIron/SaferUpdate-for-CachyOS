// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Applying an update: exactly the plan, made on a private copy of the sync
//! databases, or nothing.
//!
//! A run checks first that it can go ahead, then plans. It downloads what
//! installs with libalpm on the private copy, into pacman's cache, testing
//! the mirrors when the download is slow, and checks what it downloaded.
//! Only then does it take pacman's lock, make the private copy's databases
//! the system's, and install, through libalpm as pacman does: its lock,
//! hooks, scriptlets, signature checks and log stay in charge. Each
//! transaction is checked against the plan before it commits. Until a
//! package installs, a refusal, a failure or a request to stop leaves the
//! system as it was. The run ends with its record.

mod cancel;
mod handle;
mod inhibit;
mod mirrors;
mod preflight;
mod progress;
mod qt;
mod sync;
mod verify;

pub use cancel::Cancel;
pub use mirrors::SpeedHistory;
pub use progress::{Downloaded, MirrorReport, Progress, Step};
pub use qt::QtMismatch;
pub use verify::Difference;

use crate::Error;
use crate::pacman::{Pacman, cache_servers, configured_alpm, link_local_db};
use crate::plan::{Change, Plan, PlanEntry, Status};
use crate::planner;
use crate::record::{self, Changes, Held, LastRun, Outcome};
use crate::rules::Rules;
use crate::sources::Sources;
use alpm::TransFlag;
use cancel::{Stopped, watch};
use handle::{Handle, Shared, Transaction, lock};
use inhibit::Inhibitor;
use mirrors::{Candidate, Pace};
use pacmanconf::Config;
use preflight::Room;
use progress::Reporter;
use rustix::fs::{FlockOperation, flock};
use rustix::process::{Pid, Signal, kill_process_group};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sync::{BareLock, Replaced, Swap};
use verify::Expected;

/// Where a run finds the system it updates and keeps its own state. Tests
/// point all of it into a sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// pacman's configuration, which says where pacman keeps everything:
    /// the root, the databases, the cache, the log and the keyring.
    pub pacman_conf: PathBuf,
    /// Where SaferUpdate keeps its state: the private copy of the sync
    /// databases, download speeds, and the last run's record.
    pub state_dir: PathBuf,
    /// The mounts this process sees, as the kernel lists them.
    pub mountinfo: PathBuf,
    /// The power supplies, as the kernel lists them.
    pub power_supplies: PathBuf,
}

impl Default for Target {
    /// This machine.
    fn default() -> Self {
        Self {
            pacman_conf: PathBuf::from("/etc/pacman.conf"),
            state_dir: PathBuf::from("/var/lib/saferupdate"),
            mountinfo: PathBuf::from("/proc/self/mountinfo"),
            power_supplies: PathBuf::from("/sys/class/power_supply"),
        }
    }
}

impl Target {
    /// The private copy's database path: its `local` is the system's, and
    /// its sync databases the ones plans are made on.
    #[must_use]
    pub fn databases(&self) -> PathBuf {
        self.state_dir.join("databases")
    }

    /// Where the last run's record is kept.
    #[must_use]
    pub fn last_run(&self) -> PathBuf {
        self.state_dir.join("last-run.json")
    }

    /// Where the last plan is kept.
    #[must_use]
    pub fn plan(&self) -> PathBuf {
        self.state_dir.join("plan.json")
    }

    fn config(&self) -> Result<Config, Error> {
        Config::with_opts(None, Some(self.pacman_conf.as_os_str()), None).map_err(Error::Config)
    }
}

/// Why a run did not go ahead. Nothing was changed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// The system was started from this snapshot from the boot menu, so
    /// nothing done in it would last.
    Snapshot(u64),
    /// The machine is on a battery charged below the minimum.
    LowBattery {
        /// Its charge, in percent.
        charge: u8,
        /// The least it may have, in percent.
        minimum: u8,
    },
    /// A filesystem has too little room.
    NoRoom {
        /// A path on it.
        path: PathBuf,
        /// Bytes needed.
        needed: u64,
        /// Bytes free.
        free: u64,
    },
    /// A filesystem the update writes to is read-only.
    ReadOnly {
        /// A path on it.
        path: PathBuf,
    },
    /// A btrfs filesystem the update writes to has too little left to
    /// allocate.
    Unallocated {
        /// A path on it.
        path: PathBuf,
        /// Bytes left to allocate.
        unallocated: u64,
    },
    /// pacman's configuration downloads with an `XferCommand`, which
    /// libalpm cannot run in SaferUpdate.
    XferCommand,
    /// libalpm cannot prepare the plan as it stands now.
    Unprepared(String),
    /// libalpm would not do exactly what the plan does: the mirrors moved
    /// since it was made.
    PlanMoved(Vec<Difference>),
    /// Programs that install need a newer Qt than would be installed.
    Qt(Vec<QtMismatch>),
    /// pacman's database is locked, by this lock file: another package
    /// manager is running, or one stopped without removing it.
    Locked(PathBuf),
    /// Another run of SaferUpdate is going.
    Running,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Snapshot(number) => write!(
                f,
                "this is snapshot {number}, started from the boot menu: nothing done here would \
                 last. Run  sudo limine-snapper-restore  to make it the system, restart, then \
                 update"
            ),
            Self::LowBattery { charge, minimum } => write!(
                f,
                "the battery is at {charge}%: plug the machine in, or charge it to {minimum}%"
            ),
            Self::NoRoom { path, needed, free } => write!(
                f,
                "{} has {} free and the update needs {}",
                path.display(),
                mib_down(*free),
                mib_up(*needed)
            ),
            Self::ReadOnly { path } => write!(f, "{} is read-only", path.display()),
            Self::Unallocated { path, unallocated } => write!(
                f,
                "{} is on btrfs with {} left to allocate, and writes fail once that runs out: \
                 free some space first",
                path.display(),
                mib_down(*unallocated)
            ),
            Self::XferCommand => write!(
                f,
                "pacman.conf downloads with XferCommand, which SaferUpdate cannot run: take it \
                 out to update with SaferUpdate"
            ),
            Self::Unprepared(reason) => write!(f, "the plan cannot be installed: {reason}"),
            Self::PlanMoved(differences) => {
                write!(f, "libalpm would not do exactly what the plan does: ")?;
                join(f, differences)
            }
            Self::Qt(mismatches) => join(f, mismatches),
            Self::Locked(lock) => write!(
                f,
                "pacman's database is locked: another package manager is running, or one \
                 stopped without removing {}",
                lock.display()
            ),
            Self::Running => write!(f, "another update is running"),
        }
    }
}

/// Bytes needed, in MiB rounded up, and bytes there are, rounded down, so
/// that what is needed never reads as what there is.
fn mib_up(bytes: u64) -> String {
    format!("{} MiB", bytes.div_ceil(1024 * 1024))
}

fn mib_down(bytes: u64) -> String {
    format!("{} MiB", bytes / (1024 * 1024))
}

fn join<T: fmt::Display>(f: &mut fmt::Formatter<'_>, items: &[T]) -> fmt::Result {
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            write!(f, "; ")?;
        }
        write!(f, "{item}")?;
    }
    Ok(())
}

/// An update, run by the rules.
pub struct Update<'a> {
    target: Target,
    rules: &'a Rules,
    cancel: Cancel,
    reporter: Reporter,
}

impl<'a> Update<'a> {
    /// An update of `target` by `rules`.
    #[must_use]
    pub fn new(target: Target, rules: &'a Rules) -> Self {
        Self {
            target,
            rules,
            cancel: Cancel::new(),
            reporter: Reporter::default(),
        }
    }

    /// Reports progress to `sender` as the run goes.
    #[must_use]
    pub fn with_progress(mut self, sender: Sender<Progress>) -> Self {
        self.reporter = Reporter::new(Some(sender));
        self
    }

    /// Stops for `cancel` rather than one of its own.
    #[must_use]
    pub fn with_cancel(mut self, cancel: Cancel) -> Self {
        self.cancel = cancel;
        self
    }

    /// What stops the run, from another thread or from the program's
    /// signal handling, which must pass SIGINT on: see [`Cancel`].
    #[must_use]
    pub fn cancel(&self) -> Cancel {
        self.cancel.clone()
    }

    /// Plans with `sources`, then applies the plan, and returns the run's
    /// record, which it also keeps in [`Target::last_run`].
    #[must_use = "the record says how the run ended"]
    pub fn run(&self, sources: Sources<'_>) -> LastRun {
        let started = now();
        let mut run = Run::new(&self.target, self.rules, &self.cancel, &self.reporter);
        let result = run.apply(sources);
        let record = run.record(started, &result);
        if let Err(error) = fs::create_dir_all(&self.target.state_dir)
            .and_then(|()| record.write(&self.target.last_run()))
        {
            self.reporter.send(Progress::Warning(format!(
                "cannot keep the record in {}: {error}",
                self.target.last_run().display()
            )));
        }
        record
    }

    /// Plans with `sources` on the private copy, refreshed first, and
    /// downloads and installs nothing: what a run would install now.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when a run is going, and any error planning meets.
    pub fn plan(&self, sources: Sources<'_>) -> Result<Plan, Error> {
        let mut run = Run::new(&self.target, self.rules, &self.cancel, &self.reporter);
        let config = self.target.config()?;
        let _lock = RunLock::take(&self.target.state_dir)?;
        run.plan(&config, sources)
    }

    /// Plans with `sources`, then tests the mirrors with packages the plan
    /// installs, downloading them into pacman's cache, keeps the best speed
    /// reached as one of this connection's, and prefers a clearly faster
    /// mirror from then on. This is the test a timer runs now and then
    /// whatever the speed, so that one slow but steady mirror cannot set
    /// good enough too low ever to start a test.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when a run is going, any error planning meets,
    /// and when the plan does not prepare or the test is stopped.
    pub fn test_mirrors(&self, sources: Sources<'_>) -> Result<MirrorReport, Error> {
        let mut run = Run::new(&self.target, self.rules, &self.cancel, &self.reporter);
        let config = self.target.config()?;
        let _lock = RunLock::take(&self.target.state_dir)?;
        let plan = run.plan(&config, sources)?;
        let mut handle = run.open_handle(&config)?;
        let mut history = SpeedHistory::load(&run.speeds());
        let (report, _) = run.test_mirrors(&mut handle, &plan, &[], &history)?;
        history.record(report.best());
        run.save_speeds(&history);
        Ok(report)
    }

    /// Ranks the mirrors for the runs to come with CachyOS's ranking, which
    /// rewrites the mirror lists. Without it, the lists stay as they are,
    /// with a warning: testing them in its place would download real
    /// packages every night, and the monthly test covers them.
    ///
    /// # Errors
    ///
    /// When CachyOS's ranking fails, runs too long or is stopped.
    pub fn rank_mirrors(&self) -> Result<(), Error> {
        let ranker = Path::new(RANKER);
        if !ranker.is_file() {
            self.reporter.send(Progress::Warning(format!(
                "{RANKER} is not installed, so the mirrors are left as they are"
            )));
            return Ok(());
        }
        self.reporter.send(Progress::Step(Step::RankingMirrors));
        let _lock = RunLock::take(&self.target.state_dir)?;
        let failed = |source| Error::Ranking { source };
        // A group of its own, so that what it starts stops with it.
        let mut child = Command::new(ranker)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        let said = child
            .stderr
            .take()
            .map(|stderr| std::thread::spawn(|| last_line(stderr)));
        let deadline = Instant::now() + RANKING_LIMIT;
        let status = loop {
            if let Some(status) = child.try_wait().map_err(failed)? {
                break status;
            }
            if self.cancel.is_requested() || Instant::now() > deadline {
                if let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
                    let _ = kill_process_group(group, Signal::KILL);
                }
                let _ = child.wait();
                self.stop_if_asked()?;
                return Err(failed(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "it ran too long",
                )));
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        if !status.success() {
            let said = said
                .and_then(|said| said.join().ok())
                .filter(|line| !line.is_empty())
                .map_or_else(String::new, |line| format!(": {line}"));
            return Err(failed(io::Error::other(format!(
                "it ended with {status}{said}"
            ))));
        }
        mirrors::Preferred::forget(&self.target.state_dir).map_err(|source| Error::State {
            path: self.target.state_dir.clone(),
            source,
        })?;
        Ok(())
    }

    fn stop_if_asked(&self) -> Result<(), Error> {
        if self.cancel.is_requested() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// CachyOS's ranking of the mirror lists.
const RANKER: &str = "/usr/bin/cachyos-rate-mirrors";

/// How long the ranking may run: it fetches from every mirror.
const RANKING_LIMIT: Duration = Duration::from_secs(600);

/// The last line that is not blank of what `stream` says, kept to the end.
fn last_line(stream: impl Read) -> String {
    io::BufReader::new(stream)
        .lines()
        .map_while(Result::ok)
        .filter(|line| !line.trim().is_empty())
        .last()
        .map(|line| line.trim().to_owned())
        .unwrap_or_default()
}

/// One run's working state.
struct Run<'u> {
    target: &'u Target,
    rules: &'u Rules,
    cancel: &'u Cancel,
    reporter: &'u Reporter,
    shared: Arc<Mutex<Shared>>,
    /// The plan, once made.
    plan: Option<Plan>,
    /// Where pacman's log was when the run started, and the log.
    log: Option<(PathBuf, u64)>,
    /// The package the running kernel came from.
    running_kernel: Option<String>,
}

impl<'u> Run<'u> {
    fn new(
        target: &'u Target,
        rules: &'u Rules,
        cancel: &'u Cancel,
        reporter: &'u Reporter,
    ) -> Self {
        Self {
            target,
            rules,
            cancel,
            reporter,
            shared: Shared::new(reporter.clone()),
            plan: None,
            log: None,
            running_kernel: None,
        }
    }

    fn report(&self, progress: Progress) {
        self.reporter.send(progress);
    }

    /// libalpm on the private copy, each repository starting on the mirror
    /// a test preferred.
    fn open_handle(&self, config: &Config) -> Result<Handle, Error> {
        let mut handle = Handle::open(config, &self.target.databases(), &self.shared)?;
        let preferred = mirrors::Preferred::load(&self.target.state_dir);
        for db in handle.alpm_mut().syncdbs_mut() {
            let mut servers: Vec<String> = db.servers().iter().map(str::to_owned).collect();
            if let Some(first) = preferred.among(&servers).filter(|&at| at > 0) {
                let server = servers.remove(first);
                servers.insert(0, server);
                db.set_servers(servers.iter()).map_err(Error::Transaction)?;
            }
        }
        Ok(handle)
    }

    fn stop_if_asked(&self) -> Result<(), Error> {
        if self.cancel.is_requested() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Checks what can be checked before planning.
    fn preflight(&self, config: &Config) -> Result<(), Refusal> {
        let target = self.target;
        let mountinfo = fs::read_to_string(&target.mountinfo).unwrap_or_default();
        if let Some(number) = preflight::booted_snapshot(&mountinfo) {
            return Err(Refusal::Snapshot(number));
        }
        if !config.xfer_command.is_empty() {
            return Err(Refusal::XferCommand);
        }
        let minimum = self.rules.min_battery();
        if let Some(charge) = preflight::low_battery(&target.power_supplies, minimum) {
            return Err(Refusal::LowBattery { charge, minimum });
        }
        Ok(())
    }

    /// Plans on the private copy, refreshed first. The run's lock must be
    /// held.
    fn plan(&mut self, config: &Config, sources: Sources<'_>) -> Result<Plan, Error> {
        let target = self.target;
        let rules = self.rules;
        self.report(Progress::Step(Step::Planning));
        let databases = target.databases();
        link_local_db(Path::new(&config.db_path), &databases).map_err(|source| {
            Error::PrivateCopy {
                path: databases.clone(),
                source,
            }
        })?;
        let mut pacman = Pacman::open_fresh_copy(config, &databases)?;
        let mut plan = planner::plan(&mut pacman, rules, sources, Vec::new(), SystemTime::now())?;
        for (repository, server) in cache_servers(&target.pacman_conf) {
            plan.warn(format!(
                "{repository} names the cache server {server}, which is not used: \
                 downloads come from its mirrors"
            ));
        }
        self.plan = Some(plan.clone());
        self.stop_if_asked()?;
        Ok(plan)
    }

    fn apply(&mut self, sources: Sources<'_>) -> Result<Outcome, Error> {
        let target = self.target;
        fs::create_dir_all(&target.state_dir).map_err(|source| Error::State {
            path: target.state_dir.clone(),
            source,
        })?;
        let _lock = RunLock::take(&target.state_dir)?;
        let config = target.config()?;
        let log = PathBuf::from(&config.log_file);
        let start = file_length(&log);
        self.log = Some((log, start));
        self.running_kernel = running_kernel(Path::new(&config.root_dir));
        self.preflight(&config).map_err(Error::Refused)?;
        let plan = self.plan(&config, sources)?;
        let expected = Expected::of(&plan);
        if expected.is_empty() {
            return Ok(Outcome::NothingToInstall);
        }
        let downloads = self.download(&config, &plan, &expected)?;
        self.stop_if_asked()?;
        self.report(Progress::Step(Step::Checking));
        let mismatches = qt::check(&downloads, Path::new(&config.root_dir))?;
        if !mismatches.is_empty() {
            return Err(Error::Refused(Refusal::Qt(mismatches)));
        }
        self.stop_if_asked()?;
        self.install(&config, &plan, expected)?;
        Ok(Outcome::Installed)
    }

    /// Downloads what the plan installs into the cache, with libalpm on the
    /// private copy, and returns what the Qt check reads.
    fn download(
        &self,
        config: &Config,
        plan: &Plan,
        expected: &Expected,
    ) -> Result<Vec<qt::Downloaded>, Error> {
        let mut handle = self.open_handle(config)?;
        self.report(Progress::Step(Step::Downloading));
        let archived = self.fetch_archived(&handle, plan)?;
        let mut history = SpeedHistory::load(&self.speeds());
        let mut tested = false;
        let user = handle.download_user();
        loop {
            let mut transaction = handle.begin(TransFlag::DOWNLOAD_ONLY, plan)?;
            transaction.add_plan(plan, &archived)?;
            transaction.prepare(expected)?;
            self.room(config, &transaction)
                .check()
                .map_err(Error::Refused)?;
            let sizes = transaction.sizes(self.rules.boot_packages());
            let added = transaction.added();
            lock(&self.shared).meter = progress::Meter::new(sizes.download, sizes.files);
            let mut pace = Pace::new(history.good_enough());
            let mut sampled = Instant::now();
            pace.sample(sampled, 0, sizes.download);
            let shared = &self.shared;
            let (committed, stopped) = watch(
                self.cancel,
                user,
                || {
                    if tested || sampled.elapsed() < Pace::SAMPLE {
                        return false;
                    }
                    sampled = Instant::now();
                    let shared = lock(shared);
                    pace.sample(sampled, shared.meter.bytes(), shared.meter.remaining())
                },
                || transaction.commit(),
            );
            match (committed, stopped) {
                (Ok(()), _) => {
                    if sizes.download >= Pace::TELLING {
                        history.record(pace.best());
                        self.save_speeds(&history);
                    }
                    return Ok(handle::located(&transaction, &added)
                        .into_iter()
                        .filter(|(added, _)| qt::may_link_qt(&added.name, &added.depends))
                        .map(|(added, path)| qt::Downloaded {
                            name: added.name,
                            path,
                        })
                        .collect());
                }
                (Err(_), Stopped::Early) => {
                    drop(transaction);
                    tested = true;
                    self.test_mirrors(&mut handle, plan, &archived, &history)?;
                    self.report(Progress::Step(Step::Downloading));
                }
                (Err(error), _) => {
                    self.stop_if_asked()?;
                    return Err(Error::Download(error));
                }
            }
        }
    }

    /// Downloads the archived builds the plan installs, with their
    /// signatures, and returns their paths in the cache.
    fn fetch_archived(&self, handle: &Handle, plan: &Plan) -> Result<Vec<String>, Error> {
        let urls: Vec<&str> = plan
            .archived()
            .iter()
            .map(|entry| entry.build.url.as_str())
            .collect();
        lock(&self.shared).meter = progress::Meter::new(0, urls.len());
        let (fetched, _) = watch(
            self.cancel,
            handle.download_user(),
            || false,
            || handle.fetch(&urls),
        );
        self.stop_if_asked()?;
        fetched.map_err(Error::Download)
    }

    /// Tests the mirrors of the repository with the most left to download,
    /// each with a package the download needs, and moves the fastest first
    /// in this run if it is clearly faster than the first.
    fn test_mirrors(
        &self,
        handle: &mut Handle,
        plan: &Plan,
        archived: &[String],
        history: &SpeedHistory,
    ) -> Result<(MirrorReport, Option<usize>), Error> {
        self.report(Progress::Step(Step::TestingMirrors));
        let added = {
            let transaction = handle.begin(TransFlag::DOWNLOAD_ONLY, plan)?;
            transaction.add_plan(plan, archived)?;
            transaction.added()
        };
        let mut left: Vec<(String, u64)> = Vec::new();
        for package in &added {
            if let Some(repository) = &package.repository {
                match left.iter_mut().find(|(name, _)| name == repository) {
                    Some((_, bytes)) => *bytes += package.download_size,
                    None => left.push((repository.clone(), package.download_size)),
                }
            }
        }
        let Some((repository, _)) = left.into_iter().max_by_key(|&(_, bytes)| bytes) else {
            return Ok((MirrorReport::default(), None));
        };
        let servers: Vec<String> = handle
            .alpm()
            .syncdbs()
            .iter()
            .find(|db| db.name() == repository)
            .map(|db| db.servers().iter().map(str::to_owned).collect())
            .unwrap_or_default();
        let candidates = mirrors::test_packages(
            added
                .iter()
                .filter(|package| package.repository.as_ref() == Some(&repository))
                .map(|package| Candidate {
                    file: package.file.clone(),
                    size: package.download_size,
                })
                .collect(),
            history.good_enough(),
        );
        if candidates.is_empty() || servers.len() < 2 {
            return Ok((MirrorReport::default(), None));
        }
        let mut tests = Vec::new();
        let mut report = MirrorReport::default();
        for (&mirror, candidate) in mirrors::ORDER.iter().zip(&candidates) {
            let Some(server) = servers.get(mirror) else {
                continue;
            };
            let url = format!("{}/{}", server.trim_end_matches('/'), candidate.file);
            lock(&self.shared).meter = progress::Meter::new(candidate.size, 1);
            let started = Instant::now();
            let _ = watch(
                self.cancel,
                handle.download_user(),
                || started.elapsed() > mirrors::TEST_LIMIT,
                || handle.fetch(&[url.as_str()]),
            );
            self.stop_if_asked()?;
            let bytes = lock(&self.shared).meter.bytes_of(&candidate.file);
            let speed = mirrors::per_second(bytes, started.elapsed());
            tests.push((mirror, speed));
            report.tests.push((server.clone(), speed));
        }
        let chosen = mirrors::faster(&tests);
        if let Some(chosen) = chosen {
            report.chosen = servers.get(chosen).cloned();
            move_first(handle, &servers, chosen)?;
            let mut preferred = mirrors::Preferred::load(&self.target.state_dir);
            preferred.choose(&servers, chosen);
            if let Err(error) = preferred.save(&self.target.state_dir) {
                self.report(Progress::Warning(format!(
                    "cannot keep the faster mirror for the next run: {error}"
                )));
            }
        }
        self.report(Progress::MirrorsTested(report.clone()));
        Ok((report, chosen))
    }

    /// Installs the plan with libalpm on the system's databases, after
    /// making the private copy's sync databases the system's. Keyrings go
    /// first, on their own, so that packages signed with a new key check.
    fn install(&self, config: &Config, plan: &Plan, mut expected: Expected) -> Result<(), Error> {
        let mut swap = Swap {
            seeded: self.seed_databases(config)?,
            replaced: None,
        };
        let result = self.install_seeded(config, plan, &mut expected, &mut swap);
        // What a transaction did not put back under its lock was seeded
        // before any transaction held one.
        if result.is_err() && swap.is_pending() && !lock(&self.shared).installing {
            match BareLock::take(config) {
                Ok(_lock) => self.undo(&mut swap),
                Err(error) => self.report(Progress::Warning(format!(
                    "cannot put the system's sync databases back: {error}"
                ))),
            }
        }
        result
    }

    /// Puts the plan's database in place of each the system has none of,
    /// or one libalpm finds invalid, under pacman's lock. libalpm takes a
    /// database missing or invalid when it opens it as such for as long as
    /// it runs, so the plan's put there later, under the lock a transaction
    /// takes, would not be read.
    fn seed_databases(&self, config: &Config) -> Result<Option<Replaced>, Error> {
        let planned = self.target.databases().join("sync");
        let system = Path::new(&config.db_path).join("sync");
        let unusable: Vec<String> = {
            let probe = configured_alpm(config, Path::new(&config.db_path))?;
            config
                .repos
                .iter()
                .map(|repo| repo.name.clone())
                .filter(|name| {
                    let file = format!("{name}.db");
                    let invalid = || {
                        probe
                            .syncdbs()
                            .iter()
                            .any(|db| db.name() == name && db.is_valid().is_err())
                    };
                    planned.join(&file).exists() && (!system.join(&file).exists() || invalid())
                })
                .collect()
        };
        if unusable.is_empty() {
            return Ok(None);
        }
        let _lock = BareLock::take(config)?;
        Replaced::replace(&planned, &system, &unusable)
            .map(Some)
            .map_err(|source| Error::State {
                path: system,
                source,
            })
    }

    fn install_seeded(
        &self,
        config: &Config,
        plan: &Plan,
        expected: &mut Expected,
        swap: &mut Swap,
    ) -> Result<(), Error> {
        let mut handle = Handle::open(config, Path::new(&config.db_path), &self.shared)?;
        let archived = self.fetch_archived(&handle, plan)?;
        self.report(Progress::Step(Step::Installing));
        let _inhibitor = Inhibitor::take("Installing updates")
            .map_err(|error| {
                self.report(Progress::Warning(format!(
                    "the machine may shut down or sleep while updates install: {error}"
                )));
            })
            .ok();
        let installs = |entry: &&PlanEntry| entry.status == Status::Install;
        let keyrings: Vec<String> = plan
            .packages()
            .iter()
            .filter(installs)
            .filter(|entry| self.rules.is_keyring(&entry.package.name))
            .map(|entry| entry.package.name.clone())
            .collect();
        let added: Vec<String> = plan
            .packages()
            .iter()
            .filter(installs)
            .filter(|entry| matches!(entry.package.change, Change::Dependency(_)))
            .map(|entry| entry.package.name.clone())
            .collect();
        handle.log("Running 'saferupdate update'");
        if !keyrings.is_empty() {
            let first = expected.split_off(&keyrings);
            let mut transaction = handle.begin(TransFlag::NONE, plan)?;
            self.commit_locked(config, &mut transaction, swap, &first, |transaction| {
                transaction.add_named(&keyrings)
            })?;
        }
        // libalpm lets its lock go between transactions. Another package
        // manager taking it in that moment finds keyrings installed from
        // the plan's databases, as pacman leaves a system whose upgrade
        // failed after its keyrings.
        let mut transaction = handle.begin(TransFlag::NONE, plan)?;
        self.commit_locked(config, &mut transaction, swap, expected, |transaction| {
            transaction.add_plan(plan, &archived)
        })?;
        if let Err(error) = transaction.mark_dependencies(&added) {
            self.report(Progress::Warning(format!(
                "cannot mark the packages added as dependencies: {error}"
            )));
        }
        Ok(())
    }

    /// Under the lock `transaction` holds: makes the plan's databases the
    /// system's unless they are already, adds what `add` adds, prepares,
    /// checks against `expected` and commits. When it fails before a
    /// package installs, the system's databases go back before the lock.
    fn commit_locked(
        &self,
        config: &Config,
        transaction: &mut Transaction<'_>,
        swap: &mut Swap,
        expected: &Expected,
        add: impl FnOnce(&Transaction<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let result = self.commit_steps(config, transaction, swap, expected, add);
        if result.is_err() && !lock(&self.shared).installing {
            self.undo(swap);
        }
        result
    }

    fn commit_steps(
        &self,
        config: &Config,
        transaction: &mut Transaction<'_>,
        swap: &mut Swap,
        expected: &Expected,
        add: impl FnOnce(&Transaction<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if swap.replaced.is_none() {
            swap.replaced = Some(self.replace_databases(config)?);
        }
        add(transaction)?;
        transaction.prepare(expected)?;
        transaction.commit().map_err(Error::Install)
    }

    fn undo(&self, swap: &mut Swap) {
        if let Err(error) = swap.undo() {
            self.report(Progress::Warning(format!(
                "cannot put the system's sync databases back: {error}"
            )));
        }
    }

    fn replace_databases(&self, config: &Config) -> Result<Replaced, Error> {
        let from = self.target.databases().join("sync");
        let to = Path::new(&config.db_path).join("sync");
        let repos: Vec<String> = config.repos.iter().map(|repo| repo.name.clone()).collect();
        Replaced::replace(&from, &to, &repos).map_err(|source| Error::State { path: to, source })
    }

    /// The room the prepared transaction needs: its download in the cache,
    /// its growth on the root and room to spare, and when kernels install,
    /// room in `/boot` for new boot images beside the old.
    fn room(&self, config: &Config, transaction: &Transaction<'_>) -> Room {
        let rules = self.rules;
        let sizes = transaction.sizes(rules.boot_packages());
        let system = Path::new(&config.root_dir);
        let mut room = Room::new(rules.btrfs_unallocated());
        if let Some(cache) = config.cache_dir.first() {
            room.need(Path::new(cache), sizes.download);
        }
        room.need(system, sizes.growth.saturating_add(rules.spare_root()));
        if !sizes.kernels.is_empty() {
            let boot = system.join("boot");
            let images = preflight::boot_images(&boot, &sizes.kernels);
            let needed = images.saturating_mul(u64::from(rules.boot_room_percent())) / 100;
            room.need(&boot, needed.max(1));
        }
        room
    }

    fn speeds(&self) -> PathBuf {
        mirrors::history_path(&self.target.state_dir)
    }

    fn save_speeds(&self, history: &SpeedHistory) {
        if let Err(error) = history.save(&self.speeds()) {
            self.report(Progress::Warning(format!(
                "cannot keep the download speeds: {error}"
            )));
        }
    }

    /// The record of the run that ended with `result`.
    fn record(&self, started: u64, result: &Result<Outcome, Error>) -> LastRun {
        let Changes { installed, removed } = self
            .log
            .as_ref()
            .map(|(log, start)| Changes::from_log(&read_from(log, *start)))
            .unwrap_or_default();
        let outcome = match result {
            Ok(outcome) => *outcome,
            Err(Error::Cancelled) => Outcome::Cancelled,
            Err(Error::Refused(_)) => Outcome::Refused,
            Err(_) => Outcome::Failed,
        };
        let mut errors: Vec<String> = match result {
            Ok(_) => Vec::new(),
            Err(error) => vec![chain(error)],
        };
        errors.append(&mut lock(&self.shared).errors);
        let held = self
            .plan
            .iter()
            .flat_map(Plan::packages)
            .filter_map(|entry| match &entry.status {
                Status::Hold { reason } => Some(Held {
                    name: entry.package.name.clone(),
                    version: entry.package.version.clone(),
                    reason: reason.clone(),
                }),
                Status::Install => None,
            })
            .collect();
        let archived = self
            .plan
            .iter()
            .flat_map(Plan::archived)
            .filter(|entry| {
                installed.iter().any(|package| {
                    package.name == entry.build.name && package.version == entry.build.version
                })
            })
            .map(|entry| entry.build.clone())
            .collect();
        let boot_packages = self.rules.boot_packages();
        let restart = installed.iter().any(|package| {
            Some(&package.name) == self.running_kernel.as_ref()
                || boot_packages.contains(&package.name)
        });
        LastRun {
            format_version: record::FORMAT_VERSION,
            started,
            finished: now(),
            outcome,
            installed,
            removed,
            held,
            archived,
            errors,
            restart,
        }
    }
}

/// Moves the mirror at `chosen` first in every repository served by the
/// same mirrors as `servers`, which one mirror list serves.
fn move_first(handle: &mut Handle, servers: &[String], chosen: usize) -> Result<(), Error> {
    let hosts: Vec<&str> = servers.iter().map(|server| mirrors::host(server)).collect();
    for db in handle.alpm_mut().syncdbs_mut() {
        let mut list: Vec<String> = db.servers().iter().map(str::to_owned).collect();
        let same = list.len() == hosts.len()
            && list
                .iter()
                .zip(&hosts)
                .all(|(server, host)| mirrors::host(server) == *host);
        if same {
            let server = list.remove(chosen);
            list.insert(0, server);
            db.set_servers(list.iter()).map_err(Error::Transaction)?;
        }
    }
    Ok(())
}

/// The lock that keeps a second run from starting while one goes. The
/// private copy is SaferUpdate's alone, so while this is held any libalpm
/// lock left in it was left by a run that ended badly, and is removed.
struct RunLock {
    _held: File,
}

impl RunLock {
    fn take(state_dir: &Path) -> Result<Self, Error> {
        let path = state_dir.join("run.lock");
        let unwritable = |source| Error::State {
            path: path.clone(),
            source,
        };
        fs::create_dir_all(state_dir).map_err(unwritable)?;
        let file = File::create(&path).map_err(unwritable)?;
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Err(Error::Refused(Refusal::Running)),
            Err(error) => return Err(unwritable(error.into())),
        }
        let left = state_dir.join("databases").join("db.lck");
        match fs::remove_file(&left) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(unwritable(error));
            }
            _ => {}
        }
        Ok(Self { _held: file })
    }
}

/// The package the running kernel was installed from, as the kernel's own
/// modules directory names it.
fn running_kernel(root: &Path) -> Option<String> {
    let release = rustix::system::uname().release().to_str().ok()?.to_owned();
    let pkgbase = root.join("usr/lib/modules").join(release).join("pkgbase");
    Some(fs::read_to_string(pkgbase).ok()?.trim().to_owned())
}

fn file_length(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |metadata| metadata.len())
}

/// A file's text from `start` on, or all of it when it is now shorter than
/// that: logrotate replaced it during the run.
fn read_from(path: &Path, start: u64) -> String {
    let Ok(mut file) = File::open(path) else {
        return String::new();
    };
    let start = if file_length(path) < start { 0 } else { start };
    let mut bytes = Vec::new();
    match file
        .seek(SeekFrom::Start(start))
        .and_then(|_| file.read_to_end(&mut bytes))
    {
        Ok(_) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(),
    }
}

/// An error and each error under it, as one line.
fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut line = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        line = format!("{line}: {cause}");
        source = cause.source();
    }
    line
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
