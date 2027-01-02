// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Applying an update: exactly the plan, made on a private copy of the sync
//! databases, or nothing.
//!
//! A run checks first that it can go ahead, then plans. It downloads what
//! installs into pacman's cache, with libalpm on the private copy, and checks
//! it. Only then does it take pacman's lock, make the private copy's databases
//! the system's, and install through libalpm, whose lock, hooks, scriptlets,
//! signature checks and log stay in charge. Each transaction is checked
//! against the plan before it commits. Until a package installs, a refusal, a
//! failure or a request to stop leaves the system as it was.
//!
//! Once the repositories' packages have installed, the updates from the AUR
//! build, each as an account with no rights, and install once checked against
//! the plan. The run ends with its record. SaferUpdate's own newest release
//! can install first, alone.

mod again;
mod aur;
mod cancel;
mod handle;
mod images;
mod inhibit;
mod interrupted;
mod itself;
mod keep;
mod links;
mod mirrors;
mod preflight;
mod progress;
mod restart;
mod services;
mod sets;
mod sizes;
mod snapshots;
mod sync;
mod tree;
mod verify;

pub use cancel::Cancel;
pub use links::Unprovided;
pub use mirrors::SpeedHistory;
pub use progress::{Downloaded, MirrorReport, Progress, Step};
pub(crate) use restart::boot_time;
pub use restart::services_outdated;
pub use snapshots::Snapshot;
pub use verify::Difference;

use crate::Error;
use crate::conflicts::{FileConflict, FileConflicts};
use crate::kept::{Kept, KeptBuild};
use crate::learned::Learned;
use crate::offered::FirstOffered;
use crate::pacman::{Pacman, cache_servers, configured_alpm, link_local_db};
use crate::plan::{
    Change, ForeignChange, ForeignUpdate, HoldReason, Missing, Need, Origin, Plan, PlanEntry,
    Rebuild, Status,
};
use crate::planner::{self, ChosenRemoval, Local, PackageManager, Pick};
use crate::record::{self, Changes, Held, LastRun, Outcome, Removed, Review};
use crate::rules::Rules;
use crate::sources::{Acknowledged, Aur, AurPackage, Maintainers, Seen, Sources, Unavailable};
use alpm::{Depend, TransFlag};
use aur::Builder;
use aur::scripts::Scripts;
use cancel::{Stopped, watch};
use handle::{Handle, Shared, Transaction, lock};
use inhibit::Inhibitor;
use interrupted::{Boot, FileId, Found, Installing, Lock};
use mirrors::{Candidate, Pace};
use pacmanconf::Config;
use preflight::Room;
use progress::Reporter;
use rustix::fs::{FlockOperation, flock};
use rustix::process::{Pid, Signal, kill_process_group};
use services::Running;
use sets::{Parted, Parts};
use sizes::Sizes;
use std::collections::{BTreeMap, BTreeSet};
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
use tree::{Tree, remove_if_there};
use verify::Expected;

/// How long a check reads what updates from the AUR download, before it
/// asks how large that is.
const READING_SOURCES: Duration = Duration::from_secs(20);

/// How long a check reads what updates from the AUR change in their builds.
/// What is left is read at the next.
const READING_SCRIPTS: Duration = Duration::from_secs(40);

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
    /// Where SaferUpdate keeps what it can download again.
    pub cache_dir: PathBuf,
    /// The mounts this process sees, as the kernel lists them.
    pub mountinfo: PathBuf,
    /// The power supplies, as the kernel lists them.
    pub power_supplies: PathBuf,
    /// The system account the updates from the AUR build as.
    pub build_account: String,
    /// Whether those builds run in a sandbox of systemd's: always, but where
    /// there is no systemd to ask, as in a container.
    pub sandbox: bool,
    /// Where those builds are cloned from in place of the rules' `[aur]
    /// git`, which must be on the web: for tests, which clone from files.
    pub aur_git: Option<String>,
    /// CachyOS's archive in place of the rules', for tests likewise.
    pub archive: Option<String>,
}

impl Default for Target {
    fn default() -> Self {
        Self {
            pacman_conf: PathBuf::from("/etc/pacman.conf"),
            state_dir: PathBuf::from("/var/lib/saferupdate"),
            cache_dir: PathBuf::from("/var/cache/saferupdate"),
            mountinfo: PathBuf::from("/proc/self/mountinfo"),
            power_supplies: PathBuf::from("/sys/class/power_supply"),
            build_account: "saferupdate-build".to_owned(),
            sandbox: true,
            aur_git: None,
            archive: None,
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

    /// Where how often no plan could be made since the last one is kept.
    #[must_use]
    pub fn unplanned(&self) -> PathBuf {
        self.state_dir.join("unplanned.json")
    }

    /// Where the last plan is kept.
    #[must_use]
    pub fn plan(&self) -> PathBuf {
        self.state_dir.join("plan.json")
    }

    /// Where the packages found to conflict are kept.
    #[must_use]
    pub fn conflicts(&self) -> PathBuf {
        self.state_dir.join("conflicts.json")
    }

    /// Where the news items acknowledged are kept.
    #[must_use]
    pub fn acknowledged(&self) -> PathBuf {
        self.state_dir.join("news.json")
    }

    /// Where who maintains each package from the AUR is kept.
    #[must_use]
    pub fn maintainers(&self) -> PathBuf {
        self.state_dir.join("aur-maintainers.json")
    }

    /// Where since when each release has been out is kept.
    #[must_use]
    pub fn first_offered(&self) -> PathBuf {
        self.state_dir.join("first-offered.json")
    }

    /// Where what packages need and do not say is kept.
    #[must_use]
    pub fn learned(&self) -> PathBuf {
        self.state_dir.join("learned.json")
    }

    /// Where what each update from the AUR downloads is kept.
    #[must_use]
    pub fn aur_sizes(&self) -> PathBuf {
        self.state_dir.join("aur-sizes.json")
    }

    /// Where what each update from the AUR changes in its build is kept.
    #[must_use]
    pub fn aur_scripts(&self) -> PathBuf {
        self.state_dir.join("aur-scripts.json")
    }

    /// Where what the last run's builds said is kept.
    #[must_use]
    pub fn build_log(&self) -> PathBuf {
        self.state_dir.join("aur.log")
    }

    fn build_root(&self) -> PathBuf {
        self.state_dir.join("build")
    }

    /// Where the files of what installs are while programs are built for it.
    fn tree(&self) -> PathBuf {
        self.state_dir.join("tree")
    }

    /// Where what changed in each source package's build is kept, by its
    /// name: the commit last built, and what changed to each version.
    #[must_use]
    pub fn changes(&self, base: &str) -> PathBuf {
        self.state_dir.join("aur").join(base)
    }

    /// Where the builds that wait are kept.
    #[must_use]
    pub fn kept(&self) -> PathBuf {
        self.cache_dir.join("kept")
    }

    /// pacman's configuration, with the builds kept as its last cache, so
    /// that libalpm finds each there when it installs.
    fn config(&self) -> Result<Config, Error> {
        let mut config = Config::with_opts(None, Some(self.pacman_conf.as_os_str()), None)
            .map_err(Error::Config)?;
        config
            .cache_dir
            .push(format!("{}/", self.kept().to_string_lossy()));
        Ok(config)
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
    /// Programs would not start once the update is done, and no part of it
    /// could be found to hold back for them.
    Unprovided(Vec<Unprovided>),
    /// pacman's database is locked, by this lock file: another package
    /// manager is running, or one stopped without removing it.
    Locked(PathBuf),
    /// Another run of SaferUpdate is going.
    Running,
    /// A run was cut short while it installed, and what it left cannot be
    /// finished for sure.
    Unfinished {
        /// When it began to install, in seconds since the Unix epoch, if
        /// that can be told.
        started: Option<u64>,
        /// Why it cannot be finished.
        why: String,
        /// The snapshot to start the machine from instead, if snapper keeps
        /// one.
        snapshot: Option<Snapshot>,
    },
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
                "Updates on low battery paused to prevent power loss mid-update. Charge above \
                 {minimum}% to update on battery if you must. But it is always safer to plug in \
                 for updates. (It is at {charge}%.)"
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
            Self::Unprovided(lacked) => join(f, lacked),
            Self::Locked(lock) => write!(
                f,
                "pacman's database is locked: another package manager is running, or one \
                 stopped without removing {}",
                lock.display()
            ),
            Self::Running => write!(f, "another update is running"),
            Self::Unfinished {
                started,
                why,
                snapshot,
            } => {
                let on =
                    started.map_or_else(String::new, |started| format!(" on {}", moment(started)));
                write!(
                    f,
                    "an update cut short{on} cannot be finished safely: {why}. Updates wait until \
                     it is. Should the system be set right by other means, \
                     saferupdate finish --discard  lets them run again. "
                )?;
                start_from(f, snapshot.as_ref())
            }
        }
    }
}

/// `seconds` since the Unix epoch, as a person reads it.
fn moment(seconds: u64) -> String {
    snapshots::moment(i64::try_from(seconds).unwrap_or(i64::MAX))
}

/// `snapshot` is one from before the run cut short began to install.
fn start_from(f: &mut fmt::Formatter<'_>, snapshot: Option<&Snapshot>) -> fmt::Result {
    match snapshot {
        Some(snapshot) => write!(
            f,
            "Should the computer misbehave, start it from {snapshot} in the boot menu, the \
             system as it was before, then run  sudo limine-snapper-restore  to keep it"
        ),
        None => write!(
            f,
            "Should the computer misbehave, start it from a snapshot from before then in the \
             boot menu, if there is one"
        ),
    }
}

/// Rounded up, and [`mib_down`] down, so that what is needed never reads as
/// what there is.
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
    approved: Vec<Held>,
    picks: Option<Vec<Pick>>,
    remove: Option<ChosenRemoval>,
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
            approved: Vec::new(),
            picks: None,
            remove: None,
        }
    }

    /// Installs what waited for approval and a person `approved`, as it
    /// was shown to them, should it wait for nothing else.
    #[must_use]
    pub fn with_approved(mut self, approved: Vec<Held>) -> Self {
        self.approved = approved;
        self
    }

    /// Installs what a person `picked`, and nothing else.
    #[must_use]
    pub fn with_picks(mut self, picked: Vec<Pick>) -> Self {
        self.picks = Some(picked);
        self
    }

    /// Removes what a person `chose` to do without, with the picks, or
    /// changes nothing should any of it no longer be as it was shown to them.
    #[must_use]
    pub fn with_removal(mut self, chose: ChosenRemoval) -> Self {
        self.remove = Some(chose);
        self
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
        let mut run = Run::new(self);
        let result = run.apply(sources);
        let record = run.record(&result);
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

    /// Finishes a run cut short while it installed, if one was, and returns
    /// the record it also keeps in [`Target::last_run`]: none when no run
    /// was cut short, or one is going.
    #[must_use = "the record says what was finished"]
    pub fn finish(&self) -> Option<LastRun> {
        let mut run = Run::new(self);
        let result = match run.finish_alone() {
            Ok(None) | Err(Error::Refused(Refusal::Running)) => return None,
            Ok(Some(outcome)) => Ok(outcome),
            Err(error) => Err(error),
        };
        let record = run.record(&result);
        if let Err(error) = record.write(&self.target.last_run()) {
            self.reporter.send(Progress::Warning(format!(
                "cannot keep the record in {}: {error}",
                self.target.last_run().display()
            )));
        }
        Some(record)
    }

    /// Discards what a run cut short left that cannot be finished, once the
    /// system is set right by other means, so that updates run again, and
    /// pacman's lock with it when that run left it: none when there was
    /// nothing, or else the packages it had begun to change, as far as can be
    /// told, for which what follows an install may not have run.
    ///
    /// # Errors
    ///
    /// When another program holds pacman's lock, another run is going, or
    /// what was left cannot be removed.
    pub fn discard(&self) -> Result<Option<Vec<String>>, Error> {
        let mut run = Run::new(self);
        let (_lock, config) = run.begin()?;
        run.discard(&config)
    }

    /// Plans with `sources` on the private copy, refreshed first, and
    /// downloads and installs nothing: what a run would install now.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when a run is going, and any error planning meets.
    pub fn plan(&self, mut sources: Sources<'_>) -> Result<Plan, Error> {
        let mut run = Run::new(self);
        let config = self.target.config()?;
        let _lock = RunLock::take(&self.target.state_dir)?;
        let mut plan = run.plan(&config, sources.reborrow())?;
        run.find_downloads(&config, &mut plan, sources.aur);
        run.find_build_changes(&mut plan);
        run.stop_if_asked()?;
        Ok(plan)
    }

    /// Plans with `sources`, then tests the mirrors with packages the plan
    /// installs, downloading them into pacman's cache. Keeps the best speed
    /// reached as one of this connection's, and prefers a clearly faster
    /// mirror from then on. A timer runs this now and then whatever the speed,
    /// so that one slow but steady mirror cannot set good enough too low ever
    /// to start a test.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when a run is going, any error planning meets, and
    /// when the plan does not prepare or the test is stopped.
    pub fn test_mirrors(&self, sources: Sources<'_>) -> Result<MirrorReport, Error> {
        let mut run = Run::new(self);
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
    /// rewrites the mirror lists. Where that is not installed, the lists stay
    /// as they are, with a warning.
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

    /// Plans with `sources`, then downloads the builds of what starts the
    /// machine that wait and are not kept yet, so that each can install as
    /// its own wait ends, and deletes those that can install no more.
    ///
    /// # Errors
    ///
    /// [`Error::Refused`] when a run is going, any error planning meets, and
    /// when what is kept cannot be written or the download is stopped.
    pub fn keep_waiting(&self, sources: Sources<'_>) -> Result<(), Error> {
        let mut run = Run::new(self);
        let config = self.target.config()?;
        let _lock = RunLock::take(&self.target.state_dir)?;
        // An update cut short installs again from what is kept.
        if Installing::path(&self.target.state_dir).exists() {
            return Ok(());
        }
        run.plan(&config, sources)?;
        run.stop_if_asked()?;
        run.keep_waiting(&config)
    }

    fn stop_if_asked(&self) -> Result<(), Error> {
        if self.cancel.is_requested() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// The most plans one run makes. Each after the first is made for something
/// learned of a package it would have installed or left.
const MAX_PLANS: usize = 30;

const RANKER: &str = "/usr/bin/cachyos-rate-mirrors";

/// How long the ranking may run: it fetches from every mirror.
const RANKING_LIMIT: Duration = Duration::from_secs(600);

/// The last line of `stream` that is not blank. Reads to the end, so that a
/// full pipe never blocks what writes it.
fn last_line(stream: impl Read) -> String {
    io::BufReader::new(stream)
        .lines()
        .map_while(Result::ok)
        .filter(|line| !line.trim().is_empty())
        .last()
        .map(|line| line.trim().to_owned())
        .unwrap_or_default()
}

struct Run<'u> {
    target: &'u Target,
    rules: &'u Rules,
    cancel: &'u Cancel,
    reporter: &'u Reporter,
    approved: &'u [Held],
    picks: Option<&'u [Pick]>,
    remove: Option<&'u ChosenRemoval>,
    shared: Arc<Mutex<Shared>>,
    plan: Option<Plan>,
    /// When it did, in seconds since the Unix epoch.
    started: u64,
    /// Where pacman's log was when the run started, and the log.
    log: Option<(PathBuf, u64)>,
    /// The package the running kernel came from.
    running_kernel: Option<String>,
    /// What builds the updates from the AUR, or what is missing for it.
    builder: Result<Builder, Missing>,
    /// The updates that cannot install though the plan would have them, by
    /// name, and why.
    stopped: BTreeMap<String, HoldReason>,
    /// The updates from the AUR that waited once the run found them changed
    /// there, or one they need not built.
    late_holds: Vec<Held>,
    reviews: Vec<Review>,
    /// What a run cut short, finished by this one, removed: before it was
    /// cut, or since.
    removed_before: Vec<Removed>,
    /// Why each update picked that does not install was left out.
    left_out: Vec<String>,
    /// The builds offered that wait and are worth keeping.
    worth_keeping: Vec<KeptBuild>,
    /// How each module that the next start lacks failed to build.
    unstartable: Vec<String>,
}

impl<'u> Run<'u> {
    fn new(update: &'u Update<'_>) -> Self {
        Self {
            target: &update.target,
            rules: update.rules,
            cancel: &update.cancel,
            reporter: &update.reporter,
            approved: &update.approved,
            picks: update.picks.as_deref(),
            remove: update.remove.as_ref(),
            shared: Shared::new(update.reporter.clone()),
            plan: None,
            log: None,
            started: now(),
            running_kernel: None,
            builder: Err(Missing::Account),
            stopped: BTreeMap::new(),
            late_holds: Vec::new(),
            reviews: Vec::new(),
            removed_before: Vec::new(),
            left_out: Vec::new(),
            worth_keeping: Vec::new(),
            unstartable: Vec::new(),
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

    fn preflight(&self, config: &Config) -> Result<(), Refusal> {
        self.not_a_snapshot()?;
        if !config.xfer_command.is_empty() {
            return Err(Refusal::XferCommand);
        }
        let minimum = self.rules.min_battery();
        if let Some(charge) = preflight::low_battery(&self.target.power_supplies, minimum) {
            return Err(Refusal::LowBattery { charge, minimum });
        }
        Ok(())
    }

    /// Refuses a machine started from a snapshot in the boot menu, whose
    /// changes are thrown away.
    fn not_a_snapshot(&self) -> Result<(), Refusal> {
        let mountinfo = fs::read_to_string(&self.target.mountinfo).unwrap_or_default();
        match preflight::booted_snapshot(&mountinfo) {
            Some(number) => Err(Refusal::Snapshot(number)),
            None => Ok(()),
        }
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
        let mut pacman =
            Pacman::open_fresh_copy(config, &databases)?.configured_at(&target.pacman_conf);
        self.builder = Builder::find(
            &target.build_account,
            target.build_root(),
            target.aur_git.as_deref().unwrap_or(rules.aur_git()),
            rules.build_limits(),
            target.sandbox,
            self.cancel.clone(),
        );
        let learned = Learned::load(&target.learned());
        let conflicts = FileConflicts::load(&target.conflicts());
        let acknowledged = Acknowledged::load(&target.acknowledged());
        let mut local = Local {
            learned: learned.clone(),
            maintainers: Maintainers::load(&target.maintainers()),
            first_offered: FirstOffered::load(&target.first_offered()),
            acknowledged: acknowledged.clone(),
            stopped: self.stopped.clone(),
            unbuildable: self
                .builder
                .as_ref()
                .err()
                .map(|&missing| HoldReason::NoBuilder { missing }),
            approved: self.approved.to_vec(),
            picks: self.picks.map(<[Pick]>::to_vec),
            remove: self.remove.cloned(),
            conflicts: conflicts.clone(),
            left_out: Vec::new(),
            kept: Kept::load(&target.kept()),
            worth_keeping: Vec::new(),
        };
        let mut plan = planner::plan(&mut pacman, rules, sources, &mut local, SystemTime::now())?;
        plan.ignore_only(pacman.left_ignored());
        plan.note_snapshots(snapshots::are_offered(
            Path::new(&config.root_dir),
            |package| pacman.standing(package).is_some(),
        ));
        self.left_out = std::mem::take(&mut local.left_out);
        self.worth_keeping = std::mem::take(&mut local.worth_keeping);
        if let Err(error) = local.maintainers.save(&target.maintainers()) {
            plan.warn(format!(
                "cannot keep who maintains each package from the AUR in {}: {error}",
                target.maintainers().display()
            ));
        }
        if let Err(error) = local.first_offered.save(&target.first_offered()) {
            plan.warn(format!(
                "since when a new release has been out cannot be kept in {} ({error}): until \
                 that is put right, each new build of it starts its wait again",
                target.first_offered().display()
            ));
        }
        if local.learned != learned
            && let Err(error) = local.learned.save(&target.learned())
        {
            plan.warn(format!(
                "cannot keep what packages need and do not say in {}: {error}",
                target.learned().display()
            ));
        }
        if local.conflicts != conflicts
            && let Err(error) = local.conflicts.save(&target.conflicts())
        {
            plan.warn(format!(
                "cannot keep which packages conflict in {}: {error}",
                target.conflicts().display()
            ));
        }
        if local.acknowledged != acknowledged
            && let Err(error) = local.acknowledged.save(&target.acknowledged())
        {
            plan.warn(format!(
                "cannot keep the news acknowledged in {}: {error}",
                target.acknowledged().display()
            ));
        }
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

    /// Finds what of `plan` is downloaded, and how much what builds here
    /// downloads: for a person to see, so what cannot be found is left out.
    fn find_downloads(&self, config: &Config, plan: &mut Plan, aur: &mut dyn Aur) {
        let path = self.target.aur_sizes();
        let before = Sizes::load(&path);
        let mut sizes = before.clone();
        if let Ok(builder) = &self.builder {
            let updates: Vec<&ForeignUpdate> = plan
                .foreign()
                .iter()
                .map(|entry| &entry.update)
                .filter(|update| update.origin == Origin::Aur)
                .collect();
            let until = Instant::now() + READING_SOURCES;
            sizes.learn(
                &updates,
                now(),
                &mut |base| {
                    if self.cancel.is_requested() || Instant::now() > until {
                        return Err(Unavailable::new(base, "no time is left"));
                    }
                    aur.srcinfo(base)
                },
                |urls| {
                    builder
                        .ask_sizes(urls)
                        .inspect_err(|error| {
                            eprintln!(
                                "cannot ask how large the sources of AUR packages are: {error}"
                            );
                        })
                        .ok()
                },
            );
        }
        if sizes != before
            && let Err(error) = sizes.save(&path)
        {
            eprintln!("{}: {error}", path.display());
        }
        plan.note_downloads(
            |url| {
                let file = url.rsplit('/').next().unwrap_or(url);
                config
                    .cache_dir
                    .iter()
                    .any(|cache| Path::new(cache).join(file).is_file())
            },
            |update| sizes.of(update),
        );
    }

    /// Finds what each update from the AUR that waits changes in how it is
    /// built: for a person to see, so what cannot be found is left out.
    fn find_build_changes(&self, plan: &mut Plan) {
        let path = self.target.aur_scripts();
        let before = Scripts::load(&path);
        let mut scripts = before.clone();
        if let Ok(builder) = &self.builder {
            let waiting = plan.foreign().iter().filter(|entry| {
                entry.status != Status::Install && entry.update.origin == Origin::Aur
            });
            let updates: Vec<&ForeignUpdate> = waiting.map(|entry| &entry.update).collect();
            let until = Instant::now() + READING_SCRIPTS;
            let is_left = || !self.cancel.is_requested() && Instant::now() < until;
            scripts.learn(&updates, now(), is_left, &mut |update| {
                let built = self.last_built(&update.base);
                let compared = builder.compare(update, built.as_deref());
                compared
                    .inspect_err(|error| {
                        eprintln!("cannot tell what {} changes: {error}", update.name);
                    })
                    .ok()
            });
        }
        if scripts != before
            && let Err(error) = scripts.save(&path)
        {
            eprintln!("{}: {error}", path.display());
        }
        plan.note_build_changes(|update| scripts.of(update));
    }

    /// The commit the source package `base` was last built from here.
    fn last_built(&self, base: &str) -> Option<String> {
        let commit = fs::read_to_string(self.target.changes(base).join("built")).ok()?;
        Some(commit.trim().to_owned())
    }

    /// Takes the run's lock and starts following pacman's log.
    fn begin(&mut self) -> Result<(RunLock, Config), Error> {
        let target = self.target;
        fs::create_dir_all(&target.state_dir).map_err(|source| Error::State {
            path: target.state_dir.clone(),
            source,
        })?;
        let lock = RunLock::take(&target.state_dir)?;
        let config = target.config()?;
        let log = PathBuf::from(&config.log_file);
        let start = file_length(&log);
        self.log = Some((log, start));
        self.running_kernel = restart::running_kernel(Path::new(&config.root_dir));
        Ok((lock, config))
    }

    fn finish_alone(&mut self) -> Result<Option<Outcome>, Error> {
        let (_lock, config) = self.begin()?;
        self.finish_interrupted(&config)
    }

    /// Finishes a run cut short first, and ends there, so that what was
    /// finished is told before anything else installs. A build kept whose file
    /// was damaged since would stop all of it, so it plans again without that.
    fn apply(&mut self, mut sources: Sources<'_>) -> Result<Outcome, Error> {
        let (_lock, config) = self.begin()?;
        if let Some(outcome) = self.finish_interrupted(&config)? {
            return Ok(outcome);
        }
        self.preflight(&config).map_err(Error::Refused)?;
        // One left by a run cut short while it built, by 0.10.0 at the second.
        for tree in [self.target.tree(), self.target.state_dir.join("kernel")] {
            remove_if_there(&tree).map_err(|source| Error::State { path: tree, source })?;
        }
        let (plan, parts) = loop {
            let told = lock(&self.shared).errors.len();
            match self.install_what_starts(&config, &mut sources) {
                Ok(installed) => break installed,
                Err(error) => {
                    let is_untouched = !lock(&self.shared).installing;
                    if !is_untouched || !self.drop_damaged(&config)? {
                        return Err(error);
                    }
                    // What the failed try said is put right.
                    lock(&self.shared).errors.truncate(told);
                }
            }
        };
        let builds = plan.builds().next().is_some();
        if Expected::of(&plan).is_empty() && !builds {
            return Ok(Outcome::NothingToInstall);
        }
        // A cancel is not checked for here: `build_all` heeds it before each
        // build. A rebuild left undone is found again at the next check.
        if builds {
            self.build_all(&config, &plan, parts.as_deref(), sources.aur)?;
        }
        Ok(Outcome::Installed)
    }

    /// Plans, and installs what does not install after a build from the AUR.
    fn install_what_starts(
        &mut self,
        config: &Config,
        sources: &mut Sources<'_>,
    ) -> Result<(Plan, Option<Box<Parts>>), Error> {
        let (plan, parts) = self.plan_what_starts(config, sources)?;
        lock(&self.shared).errors.append(&mut self.left_out);
        if parts.is_some() {
            tree::load_overlayfs();
        }
        let first = parts.as_ref().map_or(&plan, |parts| &parts.first);
        let expected = Expected::of(first);
        if !expected.is_empty() {
            self.install(config, first, expected, (&[], &[]))?;
            if let Err(error) = self.prune_kept(config) {
                self.report(Progress::Warning(chain(&error)));
            }
        }
        Ok((plan, parts))
    }

    /// Plans, and downloads what the plan installs, until all of it, and
    /// what it leaves, would find its libraries once installed, and none of
    /// it has a file of another package: what a package needs or conflicts
    /// with and does not say is found from its files, and the next plan knows.
    /// With the plan come the parts it installs in, if it does not install as
    /// one.
    fn plan_what_starts(
        &mut self,
        config: &Config,
        sources: &mut Sources<'_>,
    ) -> Result<(Plan, Option<Box<Parts>>), Error> {
        let mut lacked = Vec::new();
        for _ in 0..MAX_PLANS {
            let plan = self.plan(config, sources.reborrow())?;
            let expected = Expected::of(&plan);
            if expected.is_empty() {
                return Ok((plan, None));
            }
            let downloads = self.download(config, &plan, &expected)?;
            self.stop_if_asked()?;
            self.report(Progress::Step(Step::Checking));
            let conflicting;
            (lacked, conflicting) = self.check_files(config, &plan, &downloads)?;
            self.stop_if_asked()?;
            let is_new = self.note_conflicts(conflicting.clone())?;
            if lacked.is_empty() {
                if is_new {
                    continue;
                }
                if !conflicting.is_empty() {
                    self.stop_for_conflicts(&plan, &conflicting)?;
                    continue;
                }
                match self.part(config, &plan, &downloads)? {
                    Parted::Whole => return Ok((plan, None)),
                    Parted::InParts(parts) => return Ok((plan, Some(parts))),
                    Parted::Never(waits) => self.stopped.extend(waits),
                    Parted::Learned => {}
                }
                continue;
            }
            if !self.learn(&lacked)? && !self.stop_releases(&plan, &lacked) {
                break;
            }
        }
        Err(Error::Refused(Refusal::Unprovided(lacked)))
    }

    /// Has each of GateIron's releases in `plan` wait for what it `lacked`, and
    /// says whether any does: the planner knows of what an update needs, not
    /// that another takes it away. Temporary, with the rules' `[gateiron]`.
    fn stop_releases(&mut self, plan: &Plan, lacked: &[Unprovided]) -> bool {
        let before = self.stopped.len();
        for Unprovided { learned, .. } in lacked {
            if plan.gateiron_installs().any(|u| u.name == learned.package) {
                let reason = HoldReason::MissingDependency(Need {
                    dependency: learned.dependency.clone(),
                    needed_by: learned.package.clone(),
                });
                self.stopped.insert(learned.package.clone(), reason);
            }
        }
        self.stopped.len() > before
    }

    /// Keeps what packages `lacked` for the plans to come, and says whether any
    /// of it is new.
    fn learn(&self, lacked: &[Unprovided]) -> Result<bool, Error> {
        let path = self.target.learned();
        let mut learned = Learned::load(&path);
        let is_new = learned.add(lacked.iter().map(|lacked| lacked.learned.clone()));
        if is_new {
            learned
                .save(&path)
                .map_err(|source| Error::State { path, source })?;
        }
        Ok(is_new)
    }

    /// Keeps the conflicts `found` for the plans to come, and says whether any
    /// is new.
    fn note_conflicts(&self, found: Vec<FileConflict>) -> Result<bool, Error> {
        let path = self.target.conflicts();
        let mut conflicts = FileConflicts::load(&path);
        let is_new = conflicts.add(found);
        if is_new {
            conflicts
                .save(&path)
                .map_err(|source| Error::State { path, source })?;
        }
        Ok(is_new)
    }

    /// Has the updates wait that `plan` installs though what they bring was
    /// `known` to conflict.
    fn stop_for_conflicts(&mut self, plan: &Plan, known: &[FileConflict]) -> Result<(), Error> {
        let before = self.stopped.len();
        let installs = || {
            let entries = plan.packages().iter();
            let installing = entries.filter(|entry| entry.status == Status::Install);
            installing.map(|entry| &entry.package)
        };
        for conflict in known {
            for (package, reason) in conflict.sides() {
                let cause = planner::brought_by(package, installs());
                if installs().any(|install| install.name == cause) {
                    self.stopped.entry(cause.to_owned()).or_insert(reason);
                }
            }
        }
        if self.stopped.len() == before {
            return Err(Error::Unsettled(MAX_PLANS));
        }
        Ok(())
    }

    /// What the packages in `downloads`, and those `plan` holds back, would
    /// lack once installed, and which of them have a file of another.
    fn check_files(
        &self,
        config: &Config,
        plan: &Plan,
        downloads: &[links::Installing],
    ) -> Result<(Vec<Unprovided>, Vec<FileConflict>), Error> {
        let held: BTreeSet<&str> = plan
            .packages()
            .iter()
            .filter(|entry| entry.status != Status::Install)
            .map(|entry| entry.package.name.as_str())
            // An older build of one may install in its place.
            .filter(|name| !downloads.iter().any(|package| package.name == *name))
            .collect();
        let replaced = plan
            .packages()
            .iter()
            .filter(|entry| entry.status == Status::Install)
            .flat_map(|entry| &entry.package.replaces);
        let removed: BTreeSet<&str> = plan
            .removals()
            .iter()
            .map(|removal| &removal.name)
            .chain(replaced)
            .map(String::as_str)
            .collect();
        let handle = self.open_handle(config)?;
        let installed = links::Installed::read(handle.alpm(), &held, &plan.refused());
        let contents = links::read(downloads)?;
        let lacked = links::check(downloads, &contents, &removed, &installed)?;
        // One built here installs after these, and is not built yet.
        let built = |name: &str| {
            let update = plan.builds().find(|update| update.name == name);
            update.map(|update| update.version.clone())
        };
        let conflicts = links::conflicts(downloads, &contents, &removed, built, handle.alpm());
        Ok((lacked, conflicts))
    }

    /// Builds and installs the plan's updates from the AUR, those that
    /// something waits for with it before the others, and each after those it
    /// needs, then removes what only building them needed. One whose
    /// build in the AUR is not the one planned, or that needs one not
    /// built, waits.
    fn build_all(
        &mut self,
        config: &Config,
        plan: &Plan,
        parts: Option<&Parts>,
        aur: &mut dyn Aur,
    ) -> Result<(), Error> {
        let Ok(builder) = self.builder.clone() else {
            return Ok(());
        };
        self.report(Progress::Step(Step::Building));
        let log = self.target.build_log();
        File::create(&log).map_err(|source| Error::Build {
            log: log.clone(),
            source,
        })?;
        let mut builds = Builds {
            config,
            builder,
            log,
            errors: Vec::new(),
            undone: Vec::new(),
        };
        let order = build_order(plan.builds().collect());
        let mut rest = order.clone();
        for set in parts.into_iter().flat_map(|parts| &parts.sets) {
            let programs = set.programs(&order);
            rest.retain(|update| !programs.iter().any(|program| program.name == update.name));
            if self.is_unfinished() {
                break;
            }
            self.build_set(&mut builds, set, &programs, aur);
        }
        self.build_each(&mut builds, plan, &rest, aur);
        // What finishes it removes these.
        if !self.is_unfinished() {
            let names = build_only(plan, &builds.undone);
            self.remove_build_only(config, names, |handle| handle.begin(TransFlag::NONE, plan));
        }
        self.unstartable = builds
            .errors
            .iter()
            .filter(|error| matches!(error, Error::Module { .. }))
            .map(|error| chain(error))
            .collect();
        if self.cancel.is_requested() {
            return Err(Error::Cancelled);
        }
        let mut errors = builds.errors.into_iter();
        match errors.next() {
            Some(first) => {
                lock(&self.shared)
                    .errors
                    .extend(errors.map(|error| chain(&error)));
                Err(first)
            }
            None => Ok(()),
        }
    }

    /// Whether an install failed partway: the next start finishes it, from a
    /// record that any other install would replace.
    fn is_unfinished(&self) -> bool {
        Installing::path(&self.target.state_dir).exists()
    }

    /// Builds and installs the updates in `order`, each as soon as it is
    /// built.
    fn build_each<'p>(
        &mut self,
        builds: &mut Builds<'p>,
        plan: &Plan,
        order: &[&'p ForeignUpdate],
        aur: &mut dyn Aur,
    ) {
        for base in sets::bases(order) {
            if self.cancel.is_requested() || self.is_unfinished() {
                builds.undone.extend(base);
                continue;
            }
            let result = match builds.needs_undone(&base) {
                Some(reason) => Err(BuildError::Held(reason)),
                None => self
                    .build_base(builds, &base, None, &mut *aur)
                    .and_then(|made| {
                        self.has_missing_module(builds, &base, &made)?;
                        self.install_built(builds.config, plan, &base, &made.packages)?;
                        self.note_built(&base, &made).map_err(BuildError::Failed)
                    }),
            };
            match result {
                Ok(()) => continue,
                Err(BuildError::Held(reason)) => {
                    let told = self.late_holds.iter().map(|held| held.name.clone());
                    let told: BTreeSet<String> = told.collect();
                    let untold = base.iter().filter(|update| !told.contains(&update.name));
                    self.late_holds.extend(untold.map(|update| Held {
                        name: update.name.clone(),
                        version: update.version.clone(),
                        reason: reason.clone(),
                    }));
                }
                Err(BuildError::Failed(error)) => {
                    if self.cancel.is_requested() {
                        builds.errors.push(error);
                    } else {
                        self.note_failure(builds, &base, order, error);
                    }
                }
            }
            builds.undone.extend(base);
        }
    }

    /// Builds the packages of `base`, against what is not installed yet if
    /// `tree` has its files.
    fn build_base(
        &self,
        builds: &Builds<'_>,
        base: &[&ForeignUpdate],
        tree: Option<&Tree>,
        aur: &mut dyn Aur,
    ) -> Result<Made, BuildError> {
        let first = base[0];
        let changes_dir = self.target.changes(&first.base);
        fs::create_dir_all(&changes_dir).map_err(|source| {
            BuildError::Failed(Error::State {
                path: changes_dir.clone(),
                source,
            })
        })?;
        let last = self.last_built(&first.base);
        let changes = changes_dir.join(format!("{}.diff", first.version));
        let planned: Vec<(&str, &str)> = base
            .iter()
            .map(|update| (update.name.as_str(), update.version.as_str()))
            .collect();
        let names: Vec<String> = base.iter().map(|update| update.name.clone()).collect();
        let mut recheck = || match aur.info(&names) {
            Ok(now) => base.iter().find_map(|update| changed_in_aur(update, &now)),
            Err(unavailable) => Some(HoldReason::ChangedInAur {
                now: format!("the AUR could not be read again before building: {unavailable}"),
            }),
        };
        let made = builds
            .builder
            .build(
                first,
                &planned,
                last.as_deref(),
                &changes,
                &builds.log,
                tree,
                &mut recheck,
            )
            .map_err(BuildError::Failed)?;
        match made {
            aur::Build::Made { packages, commit } => Ok(Made {
                packages,
                commit,
                changes,
            }),
            aur::Build::Held(reason) => Err(BuildError::Held(reason)),
        }
    }

    /// Notes what was built for `base`, once it has installed: for the next
    /// build to be shown against, for the next plan, and for a person to
    /// review.
    fn note_built(&mut self, base: &[&ForeignUpdate], made: &Made) -> Result<(), Error> {
        let changes_dir = self.target.changes(&base[0].base);
        fs::write(changes_dir.join("built"), format!("{}\n", made.commit)).map_err(|source| {
            Error::State {
                path: changes_dir,
                source,
            }
        })?;
        let path = self.target.maintainers();
        let mut maintainers = Maintainers::load(&path);
        for update in base {
            let previous = maintainers.packages.get(&update.name);
            let (probation, changed_hands) = match (maintainers.new.remove(&update.name), previous)
            {
                (Some(new), _) => (Some(new.since), Some(new.changed_hands)),
                (None, Some(seen)) => match &seen.changed {
                    Some(changed) => (Some(changed.since), Some(true)),
                    None => (seen.probation, seen.changed_hands),
                },
                (None, None) => (None, None),
            };
            maintainers.packages.insert(
                update.name.clone(),
                Seen {
                    maintainer: update.maintainer.clone(),
                    comaintainers: update.comaintainers.clone(),
                    version: update.version.clone(),
                    rebuilt: update.rebuild.as_ref().map(Rebuild::cause),
                    failed: None,
                    changed: None,
                    probation,
                    changed_hands,
                    record_lost: None,
                },
            );
            self.reviews.push(Review {
                name: update.name.clone(),
                version: update.version.clone(),
                changes: made.changes.clone(),
            });
        }
        // Unkept, each is seen afresh at the next check, in its new version.
        let _ = maintainers.save(&path);
        Ok(())
    }

    /// Installs the packages built for `base` that the plan updates, once
    /// checked to be the names and versions planned, with no file of another
    /// package. Those new to the machine are marked as dependencies, so that
    /// they go with what needs them.
    fn install_built(
        &self,
        config: &Config,
        plan: &Plan,
        base: &[&ForeignUpdate],
        packages: &[PathBuf],
    ) -> Result<(), BuildError> {
        let mut handle = Handle::open(config, Path::new(&config.db_path), &self.shared)?;
        let expected = Expected::built(base.iter().copied());
        let mut transaction = handle.begin(TransFlag::NONE, plan)?;
        transaction.add_built(base.iter().map(|update| update.name.as_str()), packages)?;
        // Refused here, the rest of the update has installed all the same.
        transaction
            .prepare(&expected)
            .map_err(|error| match error {
                Error::Refused(refusal) => not_planned(&self.target.build_log(), &refusal),
                other => other,
            })?;
        let built: Vec<links::Installing> = handle::located(&transaction, &transaction.added())
            .into_iter()
            .map(|(added, path)| links::Installing {
                name: added.name,
                version: added.version,
                path,
                depends: added.depends,
                built_elsewhere: false,
                archived: false,
            })
            .collect();
        let contents = links::read(&built)?;
        let found = links::conflicts(&built, &contents, &BTreeSet::new(), |_| None, &transaction);
        if let Some(conflict) = found.first() {
            let [(_, reason), _] = conflict.sides();
            self.note_conflicts(found)?;
            return Err(BuildError::Held(reason));
        }
        let new: Vec<String> = base
            .iter()
            .filter(|update| update.installed().is_none())
            .map(|update| update.name.clone())
            .collect();
        self.commit(&mut transaction, &new, None)?;
        transaction
            .mark_dependencies(&new)
            .map_err(Error::Install)?;
        Ok(())
    }

    /// Removes `names`, which a run added only for building updates from the
    /// AUR, in the transaction `begin` starts. What anything installed has come
    /// to need stays.
    fn remove_build_only(
        &self,
        config: &Config,
        mut names: BTreeSet<String>,
        begin: impl for<'h> FnOnce(&'h mut Handle) -> Result<Transaction<'h>, Error>,
    ) {
        if names.is_empty() {
            return;
        }
        let removed = Handle::open(config, Path::new(&config.db_path), &self.shared).and_then(
            |mut handle| {
                let local = handle.alpm().localdb();
                let required_elsewhere = |name: &str, names: &BTreeSet<String>| {
                    local.pkg(name).map_or(true, |package| {
                        package.required_by().iter().any(|by| !names.contains(by))
                    })
                };
                while let Some(kept) = names
                    .iter()
                    .find(|name| required_elsewhere(name, &names))
                    .cloned()
                {
                    names.remove(&kept);
                }
                let names: Vec<String> = names.into_iter().collect();
                if names.is_empty() {
                    return Ok(());
                }
                let mut transaction = begin(&mut handle)?;
                transaction.remove_named(&names)?;
                transaction.prepare(&Expected::removing(&names))?;
                self.commit(&mut transaction, &[], None)
            },
        );
        if let Err(error) = removed {
            self.report(Progress::Warning(format!(
                "cannot remove what only building the updates from the AUR needed: {}",
                chain(&error)
            )));
        }
    }

    /// Downloads what the plan installs into the cache, with libalpm on the
    /// private copy, and returns what the library check reads.
    fn download(
        &self,
        config: &Config,
        plan: &Plan,
        expected: &Expected,
    ) -> Result<Vec<links::Installing>, Error> {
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
            // Asked only to download, libalpm still removes what it is to
            // remove when nothing is added.
            if added.is_empty() {
                return Ok(Vec::new());
            }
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
                        .map(|(added, path)| links::Installing {
                            built_elsewhere: plan
                                .gateiron_installs()
                                .any(|update| update.name == added.name),
                            archived: plan
                                .archived()
                                .iter()
                                .any(|entry| entry.build.name == added.name),
                            name: added.name,
                            version: added.version,
                            path,
                            depends: added.depends,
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
            let mut transaction = handle.begin(TransFlag::DOWNLOAD_ONLY, plan)?;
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
    /// The updates `built`, from the files with them, install in the same
    /// transaction as the rest.
    fn install(
        &self,
        config: &Config,
        plan: &Plan,
        mut expected: Expected,
        built: (&[&ForeignUpdate], &[PathBuf]),
    ) -> Result<(), Error> {
        let mut swap = Swap {
            seeded: self.seed_databases(config)?,
            replaced: None,
        };
        let result = self.install_seeded(config, plan, &mut expected, built, &mut swap);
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
        (updates, files): (&[&ForeignUpdate], &[PathBuf]),
        swap: &mut Swap,
    ) -> Result<(), Error> {
        let mut handle = Handle::open(config, Path::new(&config.db_path), &self.shared)?;
        let archived = self.fetch_archived(&handle, plan)?;
        self.report(Progress::Step(Step::Installing));
        let _inhibitor = self.inhibit();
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
            .chain(
                updates
                    .iter()
                    .filter(|update| update.installed().is_none())
                    .map(|update| update.name.clone()),
            )
            .collect();
        handle.log("Running 'saferupdate update'");
        if !keyrings.is_empty() {
            let first = expected.split_off(&keyrings);
            let mut transaction = handle.begin(TransFlag::NONE, plan)?;
            self.commit_locked(
                config,
                &mut transaction,
                swap,
                (&first, &[]),
                |transaction| transaction.add_named(&keyrings),
            )?;
        }
        // libalpm lets its lock go between transactions. Another package
        // manager taking it in that moment finds keyrings installed from
        // the plan's databases, as pacman leaves a system whose upgrade
        // failed after its keyrings.
        let mut transaction = handle.begin(TransFlag::NONE, plan)?;
        self.commit_locked(
            config,
            &mut transaction,
            swap,
            (expected, &added),
            |transaction| {
                transaction.add_plan(plan, &archived)?;
                transaction.add_built(updates.iter().map(|update| update.name.as_str()), files)
            },
        )?;
        if let Err(error) = transaction.mark_dependencies(&added) {
            self.report(Progress::Warning(format!(
                "cannot mark the packages added as dependencies: {error}"
            )));
        }
        Ok(())
    }

    /// Under the lock `transaction` holds: makes the plan's databases the
    /// system's unless they are already, adds what `add` adds, prepares,
    /// checks against `expected` and commits, `dependencies` among what it
    /// adds to be marked as such. When it fails before a package installs,
    /// the system's databases go back before the lock.
    fn commit_locked(
        &self,
        config: &Config,
        transaction: &mut Transaction<'_>,
        swap: &mut Swap,
        (expected, dependencies): (&Expected, &[String]),
        add: impl FnOnce(&mut Transaction<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let result = self.commit_steps(config, transaction, swap, (expected, dependencies), add);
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
        (expected, dependencies): (&Expected, &[String]),
        add: impl FnOnce(&mut Transaction<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if swap.replaced.is_none() {
            swap.replaced = Some(self.replace_databases(config)?);
        }
        add(transaction)?;
        transaction.prepare(expected)?;
        self.commit(transaction, dependencies, None)
    }

    /// Commits `transaction`, prepared, keeping what it is to do until libalpm
    /// returns and what it wrote is on disk, for the next start to find should
    /// it be cut short. `dependencies` names what it adds that is marked as a
    /// dependency after. A replay of `original` keeps where that began.
    fn commit(
        &self,
        transaction: &mut Transaction<'_>,
        dependencies: &[String],
        original: Option<&Installing>,
    ) -> Result<(), Error> {
        let path = Installing::path(&self.target.state_dir);
        let removals = self.plan.as_ref().map_or(&[][..], Plan::removals);
        let build_only = self.plan.as_ref().map(|plan| build_only(plan, &[]));
        let build_only = build_only.unwrap_or_default();
        let mut installing = transaction
            .installing(dependencies, removals, build_only, now())
            .map_err(|source| Error::State {
                path: path.clone(),
                source,
            })?;
        if let Some(original) = original {
            installing.carry(original);
        }
        // What downloaded may still be in memory alone, and a cut would leave
        // the run to be finished from files that are empty.
        rustix::fs::sync();
        installing.keep(&path)?;
        let begun = lock(&self.shared).begun;
        let running = Running::now(Path::new(transaction.root()));
        let committed = transaction
            .commit()
            .map_err(|error| transaction.failed(error));
        // libalpm syncs nothing it writes: forgotten before this, a cut
        // could still lose files it had finished, with nothing to say so.
        rustix::fs::sync();
        // A commit that failed partway skipped the hooks as a cut would,
        // and is left for the next start to finish.
        if committed.is_err() && lock(&self.shared).begun != begun {
            self.tell(
                "What it was installing installs again at the next start, with what follows an \
                 install, which a failed install skips."
                    .to_owned(),
            );
            return committed;
        }
        // A replay that changed nothing leaves the cut run as unfinished as
        // it was.
        if committed.is_err() && original.is_some() {
            return committed;
        }
        if let Err(error) = Installing::forget(&path) {
            let kept = if committed.is_ok() {
                installing.keep_done(&path).err()
            } else {
                None
            };
            self.report(Progress::Warning(format!(
                "cannot remove {}: {error}{}",
                path.display(),
                kept.map_or_else(String::new, |kept| format!(
                    "; the next start may install it again: {}",
                    chain(&kept)
                ))
            )));
        }
        if committed.is_ok() {
            lock(&self.shared).stopped.extend(running.start_again());
        }
        committed
    }

    /// None, with a warning, when logind refuses.
    fn inhibit(&self) -> Option<Inhibitor> {
        Inhibitor::take("Installing updates")
            .map_err(|error| {
                self.report(Progress::Warning(format!(
                    "the machine may shut down or sleep while updates install: {error}"
                )));
            })
            .ok()
    }

    /// Finishes what a run cut short while it installed left, if one was:
    /// the outcome to record, or none when none was. The run's lock must be
    /// held.
    fn finish_interrupted(&mut self, config: &Config) -> Result<Option<Outcome>, Error> {
        let path = Installing::path(&self.target.state_dir);
        let mut installing = match Installing::load(&path) {
            Ok(Some(installing)) => installing,
            Ok(None) => return Ok(None),
            Err(why) => {
                let written = fs::metadata(&path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                    .map(|since| since.as_secs());
                return Err(unfinished(config, written, why));
            }
        };
        let lock_path = Path::new(&config.db_path).join("db.lck");
        let boot = Boot::current().map_err(|source| Error::Unreadable {
            path: PathBuf::from("/proc"),
            source,
        })?;
        let found = {
            let alpm = configured_alpm(config, Path::new(&config.db_path))
                .map_err(|error| unfinished(config, Some(installing.started), chain(&error)))?;
            let local = alpm.localdb();
            installing.found(
                |name| {
                    local
                        .pkg(name)
                        .ok()
                        .map(|package| package.version().to_string())
                },
                &Path::new(&config.db_path).join("local"),
            )
        };
        let started = moment(installing.started);
        // A lock removed since tells only that nothing holds it: what is
        // installed, and what the repositories offer, are checked all the
        // same, and the transaction takes the lock anew.
        let left = installing.lock(FileId::of(&lock_path), &boot);
        match (left, found) {
            (Lock::Held, _) => Err(Error::Refused(Refusal::Locked(lock_path))),
            _ if installing.done => {
                self.not_a_snapshot().map_err(Error::Refused)?;
                if left == Lock::Stale {
                    remove(&lock_path)?;
                }
                forget(&path)?;
                Ok(None)
            }
            (_, Found::Unreadable(why)) => Err(unfinished(config, Some(installing.started), why)),
            (_, Found::Untouched) => {
                self.not_a_snapshot().map_err(Error::Refused)?;
                if left == Lock::Stale {
                    remove(&lock_path)?;
                }
                forget(&path)?;
                // What was cut short may be a build installed over the same
                // version, after what it needed to build.
                let names = installing.build_only.clone();
                self.remove_build_only(config, names, |handle| handle.begin_again(&installing));
                self.tell(format!(
                    "An update was cut short on {started} before it changed anything, or the \
                     system was since put back as it was before it. Nothing needed finishing: \
                     the next update installs it."
                ));
                Ok(Some(Outcome::Interrupted))
            }
            (_, Found::Changed { leftovers }) => {
                // Only the snapshot is refused: what installs is in pacman's
                // cache, all but a file found damaged there, so neither a
                // download command nor a low battery stands in the way of
                // finishing.
                self.not_a_snapshot().map_err(Error::Refused)?;
                installing.clear(&leftovers, &path)?;
                if left == Lock::Stale {
                    remove(&lock_path)?;
                }
                // Failing before anything changed, it is left for the next
                // start to try again: what kept it from finishing may be put
                // right by then.
                self.again(config, &installing).map_err(|error| {
                    if lock(&self.shared).installing {
                        error
                    } else {
                        unfinished(config, Some(installing.started), chain(&error))
                    }
                })?;
                let names = installing.build_only.clone();
                self.remove_build_only(config, names, |handle| handle.begin_again(&installing));
                self.removed_before = installing
                    .removes
                    .into_iter()
                    .map(|removal| Removed {
                        name: removal.name,
                        version: removal.version,
                        because: removal.because,
                    })
                    .collect();
                self.tell(format!(
                    "An update was cut short on {started}. It was finished at this start: what \
                     it was installing installed again from pacman's cache, and what follows an \
                     install ran, such as rebuilding the boot images."
                ));
                Ok(Some(Outcome::Finished))
            }
        }
    }

    /// The run's lock must be held.
    fn discard(&self, config: &Config) -> Result<Option<Vec<String>>, Error> {
        let path = Installing::path(&self.target.state_dir);
        if fs::symlink_metadata(&path).is_err() {
            return Ok(None);
        }
        let mut unfinished = Vec::new();
        // A lock beside a record that cannot be read is left, as any lock
        // whose holder cannot be told.
        if let Ok(Some(installing)) = Installing::load(&path) {
            let lock_path = Path::new(&config.db_path).join("db.lck");
            let boot = Boot::current().map_err(|source| Error::Unreadable {
                path: PathBuf::from("/proc"),
                source,
            })?;
            match installing.lock(FileId::of(&lock_path), &boot) {
                Lock::Held => return Err(Error::Refused(Refusal::Locked(lock_path))),
                Lock::Stale => remove(&lock_path)?,
                Lock::Gone => {}
            }
            // Discarded all the same where the database cannot be read.
            if let Ok(alpm) = configured_alpm(config, Path::new(&config.db_path)) {
                let local = alpm.localdb();
                unfinished = installing.changed(|name| {
                    let package = local.pkg(name).ok()?;
                    Some(package.version().to_string())
                });
            }
        }
        forget(&path)?;
        Ok(Some(unfinished))
    }

    /// Goes in the record as an error, for a person to read.
    fn tell(&self, what: String) {
        lock(&self.shared).errors.push(what);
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

    /// The room the prepared transaction needs: its download in the cache, its
    /// growth on the root and room to spare, and when it rebuilds boot images,
    /// room in `/boot` for new ones beside the old.
    fn room(&self, config: &Config, transaction: &Transaction<'_>) -> Room {
        let rules = self.rules;
        let sizes = transaction.sizes(rules.boot_packages());
        let system = Path::new(&config.root_dir);
        let mut room = Room::new(rules.btrfs_unallocated());
        if let Some(cache) = config.cache_dir.first() {
            room.need(Path::new(cache), sizes.download);
        }
        room.need(system, sizes.growth.saturating_add(rules.spare_root()));
        if !sizes.kernels.is_empty() || !sizes.rebuilt.is_empty() {
            let boot = system.join("boot");
            let images_of = |kernels: &[String]| preflight::boot_images(&boot, kernels);
            // Each image rebuilt takes the place of the old one before the next
            // is built.
            let rebuilt = sizes.rebuilt.chunks(1).map(images_of).max();
            let images = images_of(&sizes.kernels).max(rebuilt.unwrap_or(0));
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

    fn record(&self, result: &Result<Outcome, Error>) -> LastRun {
        let Changes {
            installed,
            mut removed,
        } = self
            .log
            .as_ref()
            .map(|(log, start)| Changes::from_log(&read_from(log, *start)))
            .unwrap_or_default();
        for removal in self.plan.iter().flat_map(Plan::removals) {
            if let Some(gone) = removed.iter_mut().find(|gone| gone.name == removal.name) {
                gone.because = Some(removal.because.clone());
            }
        }
        // The log since this run started has none of what went before.
        removed.retain(|gone| {
            let mut before = self.removed_before.iter();
            before.all(|before| before.name != gone.name)
        });
        removed.extend(self.removed_before.iter().cloned());
        removed.sort_by(|a, b| a.name.cmp(&b.name));
        let outcome = match result {
            // All it was to build waits after all.
            Ok(Outcome::Installed) if installed.is_empty() && removed.is_empty() => {
                Outcome::NothingToInstall
            }
            Ok(outcome) => *outcome,
            Err(Error::Cancelled) => Outcome::Cancelled,
            Err(Error::Refused(_)) => Outcome::Refused,
            Err(_) => Outcome::Failed,
        };
        let mut errors: Vec<String> = match result {
            Ok(_) => Vec::new(),
            Err(error) => vec![chain(error)],
        };
        let (mut logged, mut faults, stopped) = {
            let mut shared = lock(&self.shared);
            (
                std::mem::take(&mut shared.errors),
                std::mem::take(&mut shared.faults),
                std::mem::take(&mut shared.stopped),
            )
        };
        // The hooks that an install cut short skipped have yet to run.
        if self.is_unfinished() {
            faults.extend(errors.iter().cloned());
        }
        errors.append(&mut logged);
        // A run cancelled since does not tell of them itself.
        let untold = self.unstartable.iter().filter(|e| !errors.contains(e));
        errors.extend(untold.cloned().collect::<Vec<_>>());
        faults.extend(self.unstartable.iter().cloned());
        let held = self
            .plan
            .iter()
            .flat_map(Plan::held)
            .chain(self.late_holds.iter().cloned())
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
        let restart = !self.unstartable.is_empty()
            || installed.iter().any(|package| {
                Some(&package.name) == self.running_kernel.as_ref()
                    || boot_packages.contains(&package.name)
            });
        LastRun {
            format_version: record::FORMAT_VERSION,
            started: self.started,
            finished: now(),
            outcome,
            installed,
            removed,
            held,
            archived,
            errors,
            faults: Some(faults),
            stopped,
            restart,
            reviews: self.reviews.clone(),
            earlier: Vec::new(),
        }
    }
}

/// The building of a plan's updates from the AUR.
struct Builds<'u> {
    config: &'u Config,
    builder: Builder,
    /// Where what the builds say is kept.
    log: PathBuf,
    errors: Vec<Error>,
    /// The updates that did not install.
    undone: Vec<&'u ForeignUpdate>,
}

fn not_planned(log: &Path, why: &dyn fmt::Display) -> Error {
    Error::Build {
        log: log.to_owned(),
        source: io::Error::other(format!("what was built is not what was planned: {why}")),
    }
}

impl Builds<'_> {
    fn failed(&self, why: &dyn fmt::Display) -> Error {
        Error::Build {
            log: self.log.clone(),
            source: io::Error::other(why.to_string()),
        }
    }

    fn not_planned(&self, why: &dyn fmt::Display) -> Error {
        not_planned(&self.log, why)
    }

    fn no_module(&self, name: &str, release: &str) -> Error {
        self.failed(&format_args!(
            "{name} was built with no module for the kernel {release}"
        ))
    }

    /// What is built against was not all put in `tree`.
    fn no_tree(&self, tree: &Path, why: &io::Error) -> Error {
        self.failed(&format_args!("{}: {why}", tree.display()))
    }

    /// Why the updates of `base` wait, when they need one that did not
    /// install.
    fn needs_undone(&self, base: &[&ForeignUpdate]) -> Option<HoldReason> {
        base.iter()
            .flat_map(|update| update.needs())
            .find_map(|need| {
                let need_name = Depend::new(need.as_str()).name().to_owned();
                let undone = self.undone.iter().find(|undone| undone.name == need_name)?;
                Some(HoldReason::BuildNeedsHeld {
                    waits_for: undone.name.clone(),
                    dependency: need.clone(),
                })
            })
    }
}

/// What a build made: its packages, the commit built, and where its changes
/// are kept.
struct Made {
    packages: Vec<PathBuf>,
    commit: String,
    changes: PathBuf,
}

enum BuildError {
    Held(HoldReason),
    Failed(Error),
}

impl From<Error> for BuildError {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

/// What `plan` adds only for building the updates from the AUR, from the
/// repositories or the AUR itself, and what it adds for those in turn, but for
/// what an update left `undone` still needs.
fn build_only(plan: &Plan, undone: &[&ForeignUpdate]) -> BTreeSet<String> {
    let runtime: Vec<&String> = plan.builds().flat_map(|update| &update.depends).collect();
    let from_repositories = plan
        .packages()
        .iter()
        .filter(|entry| entry.status == Status::Install)
        .filter_map(|entry| match &entry.package.change {
            Change::Dependency(need) => Some((entry.package.name.as_str(), need)),
            _ => None,
        });
    let built = plan
        .builds()
        .filter(|update| !undone.iter().any(|left| left.name == update.name))
        .filter_map(|update| match &update.change {
            ForeignChange::Dependency(need) => Some((update.name.as_str(), need)),
            ForeignChange::Upgrade { .. } => None,
        });
    let added: Vec<(&str, &Need)> = from_repositories.chain(built).collect();
    let mut names: BTreeSet<&str> = added
        .iter()
        .filter(|(_, need)| {
            let for_building = plan.builds().any(|update| {
                update.name == need.needed_by && update.make_depends.contains(&need.dependency)
            });
            for_building
                && !runtime.contains(&&need.dependency)
                && !undone.iter().any(|update| update.name == need.needed_by)
        })
        .map(|(name, _)| *name)
        .collect();
    while let Some(&(name, _)) = added
        .iter()
        .find(|(name, need)| names.contains(need.needed_by.as_str()) && !names.contains(name))
    {
        names.insert(name);
    }
    names.into_iter().map(str::to_owned).collect()
}

/// The updates in an order that builds each after the others it needs.
/// Where they need each other in a ring, the ring builds in plan order.
fn build_order(mut left: Vec<&ForeignUpdate>) -> Vec<&ForeignUpdate> {
    let mut order = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let ready = left
            .iter()
            .position(|update| {
                !update.needs().any(|need| {
                    let need = Depend::new(need.as_str());
                    left.iter()
                        .any(|other| other.base != update.base && other.answers(&need))
                })
            })
            .unwrap_or(0);
        order.push(left.remove(ready));
    }
    order
}

/// Why `update` waits, given the AUR's answer `now`, when its build there
/// is not the one planned: another version, a change since, a flag set or
/// cleared, or someone else to maintain it.
fn changed_in_aur(update: &ForeignUpdate, now: &[AurPackage]) -> Option<HoldReason> {
    let Some(answer) = now.iter().find(|answer| answer.name == update.name) else {
        return Some(HoldReason::ChangedInAur {
            now: "it is gone from the AUR".to_owned(),
        });
    };
    let now = if answer.version != update.version {
        format!("the AUR now has {}", answer.version)
    } else if answer.last_modified != update.last_modified {
        "it changed in the AUR since the plan".to_owned()
    } else if answer.out_of_date != update.out_of_date {
        "its flag in the AUR changed since the plan".to_owned()
    } else if answer.maintainer != update.maintainer || answer.comaintainers != update.comaintainers
    {
        "who maintains it changed since the plan".to_owned()
    } else {
        return None;
    };
    Some(HoldReason::ChangedInAur { now })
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

/// `started` is none when that cannot be told.
fn unfinished(config: &Config, started: Option<u64>, why: String) -> Error {
    let snapshot = started.and_then(|started| {
        snapshots::before(
            Path::new(&config.root_dir),
            i64::try_from(started).unwrap_or(i64::MAX),
        )
    });
    Error::Refused(Refusal::Unfinished {
        started,
        why,
        snapshot,
    })
}

fn remove(path: &Path) -> Result<(), Error> {
    fs::remove_file(path).map_err(|source| Error::State {
        path: path.to_owned(),
        source,
    })
}

fn forget(path: &Path) -> Result<(), Error> {
    Installing::forget(path).map_err(|source| Error::State {
        path: path.to_owned(),
        source,
    })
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

#[cfg(test)]
mod tests {
    use super::{build_order, changed_in_aur};
    use crate::plan::{Built, ForeignChange, ForeignUpdate, HoldReason, Origin};
    use crate::sources::AurPackage;
    use std::collections::BTreeMap;

    fn update(name: &str, depends: &[&str], make_depends: &[&str]) -> ForeignUpdate {
        let list = |items: &[&str]| items.iter().map(|&item| item.to_owned()).collect();
        ForeignUpdate {
            name: name.to_owned(),
            base: name.to_owned(),
            version: "2-1".to_owned(),
            change: ForeignChange::Upgrade {
                from: "1-1".to_owned(),
            },
            origin: Origin::Aur,
            built: Built::Here,
            depends: list(depends),
            make_depends: list(make_depends),
            provides: Vec::new(),
            rebuild: None,
            also_for: Vec::new(),
            against: BTreeMap::new(),
            maintainer: None,
            comaintainers: std::collections::BTreeSet::new(),
            last_modified: 0,
            out_of_date: None,
            size: None,
            downloaded: false,
            build_changes: Vec::new(),
            file: None,
        }
    }

    fn names<'u>(order: &[&'u ForeignUpdate]) -> Vec<&'u str> {
        order.iter().map(|update| update.name.as_str()).collect()
    }

    #[test]
    fn each_update_builds_after_those_it_needs() {
        let app = update("app", &["lib>=2"], &["tool"]);
        let lib = update("lib", &[], &["tool"]);
        let tool = update("tool", &[], &[]);

        assert_eq!(
            names(&build_order(vec![&app, &lib, &tool])),
            ["tool", "lib", "app"]
        );
    }

    #[test]
    fn updates_that_need_each_other_build_in_plan_order() {
        let one = update("one", &["two"], &[]);
        let two = update("two", &["one"], &[]);

        assert_eq!(names(&build_order(vec![&one, &two])), ["one", "two"]);
    }

    #[test]
    fn a_flag_set_or_cleared_since_the_plan_is_a_change_in_the_aur() {
        let planned = update("app", &[], &[]);
        let answer = AurPackage {
            name: "app".to_owned(),
            version: "2-1".to_owned(),
            ..AurPackage::default()
        };
        let flagged = AurPackage {
            out_of_date: Some(1),
            ..answer.clone()
        };

        assert_eq!(changed_in_aur(&planned, &[answer]), None);
        assert_eq!(
            changed_in_aur(&planned, &[flagged]),
            Some(HoldReason::ChangedInAur {
                now: "its flag in the AUR changed since the plan".to_owned()
            })
        );
    }
}
