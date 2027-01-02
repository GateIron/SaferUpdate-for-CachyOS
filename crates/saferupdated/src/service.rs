// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The service's one object, as `dbus/com.gateiron.SaferUpdate1.xml`
//! describes it. Each operation runs libalpm on a thread of its own and
//! replies when it ends; its progress goes out as signals meanwhile.

use crate::activity::{Activity, Ending, Operation, State};
use crate::error::{Error, chain};
use crate::lifetime::{Call, Lifetime};
use crate::logind;
use crate::polkit::{Action, authorize};
use crate::schedule::Timer;
use futures_lite::future;
use jiff::ZonedDateTime;
use saferupdate_core::apply::{Progress, Step, Target, Update, services_outdated};
use saferupdate_core::atomic;
use saferupdate_core::plan::{HoldReason, Plan};
use saferupdate_core::planner::{ChosenRemoval, Pick};
use saferupdate_core::record::{Held, LastRun, Outcome};
use saferupdate_core::rules::{self, Rules, Wait, WaitFor};
use saferupdate_core::sources::Acknowledged;
use saferupdate_core::unplanned;
use saferupdate_core::web::Web;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::error;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::{Connection, interface};

/// The longest the scheduled update waits for a check to end.
const CHECK_ENDS_WITHIN: Duration = Duration::from_secs(30 * 60);

/// On how many days no plan could be made before a person is told: one without
/// a network is no trouble.
const DAYS_UNPLANNED: u32 = 3;

pub struct Settings {
    pub target: Target,
    /// The administrator's changes to the rules, read at every call.
    pub config: PathBuf,
    /// Where GateIron's releases are, when not on GitHub.
    pub releases: Option<PathBuf>,
    pub timer: Timer,
}

impl Settings {
    fn rules(&self) -> Result<Rules, saferupdate_core::Error> {
        Rules::with_overrides(&self.config)
    }

    /// Writes `wanted` in the administrator's changes to the rules, through a
    /// link when that is what the file is.
    fn set_waits(
        &self,
        wanted: &BTreeMap<WaitFor, u32>,
    ) -> Result<(), Box<dyn error::Error + Send + Sync>> {
        let text = rules::set_waits(&self.config, wanted)?;
        let path = fs::canonicalize(&self.config).unwrap_or_else(|_| self.config.clone());
        let mode = fs::metadata(&path).map_or(0o644, |file| file.permissions().mode() & 0o777);
        Ok(atomic::write(&path, text.as_bytes(), mode)?)
    }

    fn web(&self, rules: &Rules) -> Web {
        Web::new(rules)
            .keeping_in(&self.target.cache_dir)
            .with_releases_in(self.releases.as_deref())
    }
}

/// How the scheduled update ended, as its caller is told.
enum Scheduled {
    /// Without starting.
    NotRun(&'static str),
    Ran(&'static str),
}

pub struct Service {
    settings: Arc<Settings>,
    lifetime: Lifetime,
    activity: Activity,
    /// Why updates are paused, as last told: empty while the rules are valid.
    paused: Mutex<String>,
    /// Held while SaferUpdate's newest release is looked for.
    looking: async_lock::Mutex<()>,
    /// Held while the administrator's settings are changed.
    changing: async_lock::Mutex<()>,
}

#[interface(name = "com.gateiron.SaferUpdate1")]
impl Service {
    async fn check(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self.admit(connection, &header, Action::Check).await?;
        let rules = self.rules(&emitter).await?;
        let operation = self.begin(State::Checking, &emitter).await?;
        let planned = self.make_plan(&operation, &emitter, rules).await;
        self.end(operation, &emitter).await;
        planned.map(drop)
    }

    async fn update(
        &self,
        skip_wait: bool,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let action = if skip_wait {
            Action::InstallSetAside
        } else {
            Action::Update
        };
        let _call = self.admit(connection, &header, action).await?;
        let rules = self.rules(&emitter).await?;
        let rules = if skip_wait {
            rules.without_time_waits()
        } else {
            rules
        };
        let operation = self.begin(State::Updating, &emitter).await?;
        let installed = self.run(&operation, &emitter, rules, |update| update).await;
        self.end(operation, &emitter).await;
        self.check_again(&emitter).await;
        installed.map(drop)
    }

    async fn cancel(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let _call = self.admit(connection, &header, Action::Cancel).await?;
        self.activity.cancel()
    }

    async fn set_schedule(
        &self,
        enabled: bool,
        time: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self.admit(connection, &header, Action::SetSchedule).await?;
        let timer = &self.settings.timer;
        if enabled {
            timer.enable(connection, time.parse()?).await?;
        } else {
            timer.disable(connection).await?;
        }
        self.schedule_enabled_changed(&emitter).await?;
        self.schedule_time_changed(&emitter).await?;
        Ok(())
    }

    async fn postpone(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> Result<(), Error> {
        let _call = self.admit(connection, &header, Action::Postpone).await?;
        self.activity.postpone()
    }

    #[zbus(out_args("updated"))]
    async fn update_itself(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<bool, Error> {
        let _call = self
            .admit(connection, &header, Action::UpdateItself)
            .await?;
        let rules = self.rules(&emitter).await?;
        self.itself_first(&emitter, rules).await
    }

    #[zbus(out_args("outcome"))]
    async fn run_schedule(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<String, Error> {
        let _call = self.admit(connection, &header, Action::RunSchedule).await?;
        let rules = match self.rules(&emitter).await {
            Err(Error::Refused(why)) => return Err(self.refused_run(why, &emitter).await),
            loaded => loaded?,
        };
        let settings = Arc::clone(&self.settings);
        let catch_up = rules.catch_up_after();
        let due = blocking::unblock(move || {
            settings.timer.setting().due(
                &ZonedDateTime::now(),
                last_update(&settings.target),
                catch_up,
            )
        })
        .await;
        if !due {
            return Ok("not_due".to_owned());
        }
        // An open window checks at any time, and would cost the night's update.
        let until = Instant::now() + CHECK_ENDS_WITHIN;
        self.activity.check_over(until).await;
        if self.itself_first(&emitter, rules.clone()).await? {
            return Ok("updated_itself".to_owned());
        }
        // One may have started while it looked for a newer SaferUpdate.
        let operation = self
            .activity
            .begin_after_check(State::Checking, until)
            .await?;
        self.state_changed(&emitter).await?;
        let outcome = self
            .scheduled(&operation, connection, &emitter, rules)
            .await;
        self.end(operation, &emitter).await;
        // One that ran may leave what it was to build waiting.
        if !matches!(outcome, Ok(Scheduled::NotRun(_))) {
            self.check_again(&emitter).await;
        }
        outcome.map(|(Scheduled::NotRun(how) | Scheduled::Ran(how))| how.to_owned())
    }

    async fn rank_mirrors(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self.admit(connection, &header, Action::RankMirrors).await?;
        let rules = self.rules(&emitter).await?;
        let operation = self.begin(State::RankingMirrors, &emitter).await?;
        let ranked = self
            .work(&operation, &emitter, rules, |update, _| {
                update.rank_mirrors()
            })
            .await;
        self.end(operation, &emitter).await;
        Ok(ranked?)
    }

    async fn test_mirrors(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self.admit(connection, &header, Action::TestMirrors).await?;
        let rules = self.rules(&emitter).await?;
        let operation = self.begin(State::TestingMirrors, &emitter).await?;
        let tested = self
            .work(&operation, &emitter, rules, |update, web| {
                update.test_mirrors(web.sources()).map(drop)
            })
            .await;
        self.end(operation, &emitter).await;
        Ok(tested?)
    }

    async fn keep_waiting(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self.admit(connection, &header, Action::KeepWaiting).await?;
        let rules = self.rules(&emitter).await?;
        let operation = self.begin(State::KeepingUpdates, &emitter).await?;
        let settings = Arc::clone(&self.settings);
        let cancel = operation.cancel();
        // With no progress: what it downloads does not install yet.
        let kept = blocking::unblock(move || {
            Update::new(settings.target.clone(), &rules)
                .with_cancel(cancel)
                .keep_waiting(settings.web(&rules).sources())
        })
        .await;
        self.end(operation, &emitter).await;
        match kept {
            // Stopped for another operation: the next night goes on.
            Ok(()) | Err(saferupdate_core::Error::Cancelled) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn acknowledge_news(
        &self,
        ids: Vec<String>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self
            .admit(connection, &header, Action::AcknowledgeNews)
            .await?;
        let target = self.settings.target.clone();
        let window = self.rules(&emitter).await?.news_window();
        blocking::unblock(move || {
            let plan = Plan::read(&target.plan())
                .map_err(|error| Error::failed("cannot read the plan", error.to_string()))?;
            let path = target.acknowledged();
            let mut acknowledged = Acknowledged::load(&path);
            // An ID is what a window of 0.9.3 sends.
            let shown = plan
                .news()
                .iter()
                .filter(|notice| ids.contains(&notice.digest) || ids.contains(&notice.item.id));
            acknowledged.add(shown);
            acknowledged.forget_before(i64::try_from(now()).unwrap_or(i64::MAX) - window);
            acknowledged.save(&path).map_err(|error| {
                Error::failed(
                    "cannot keep the news acknowledged",
                    format!("{}: {error}", path.display()),
                )
            })
        })
        .await
    }

    async fn install_set_aside(
        &self,
        shown: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self
            .admit(connection, &header, Action::InstallSetAside)
            .await?;
        let approved: Vec<Held> = serde_json::from_str(&shown).map_err(|error| {
            Error::InvalidArgs(format!("what was shown cannot be read: {error}"))
        })?;
        if approved.is_empty() {
            return Err(Error::InvalidArgs(
                "nothing was named to install".to_owned(),
            ));
        }
        self.install_shown(&emitter, approved, None, None).await
    }

    async fn install(
        &self,
        picked: String,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let picked: Vec<Picked> = serde_json::from_str(&picked).map_err(|error| {
            Error::InvalidArgs(format!("what was picked cannot be read: {error}"))
        })?;
        if picked.is_empty() {
            return Err(Error::InvalidArgs(
                "nothing was named to install".to_owned(),
            ));
        }
        let approved: Vec<Held> = picked.iter().flat_map(Picked::approved).collect();
        // What waits installs only for the reasons named here, and what waits
        // for a provider only with the one named, so a caller that leaves one
        // out gains nothing by it.
        let is_validated =
            |pick: &Picked| pick.reasons.is_empty() && pick.provider.is_none() && !pick.remove;
        let action = if picked.iter().all(is_validated) {
            Action::Update
        } else {
            Action::InstallSetAside
        };
        let _call = self.lifetime.call();
        let (mut removed, picked): (Vec<Picked>, Vec<Picked>) =
            picked.into_iter().partition(|pick| pick.remove);
        let remove = removed.pop();
        if !removed.is_empty() {
            return Err(Error::InvalidArgs(
                "more than one was named to remove".to_owned(),
            ));
        }
        let picks: Vec<Pick> = picked.into_iter().map(Pick::from).collect();
        let chose = if let Some(removed) = remove {
            let (picks, target) = (picks.clone(), self.settings.target.clone());
            Some(blocking::unblock(move || removed.chosen(&picks, &target)).await?)
        } else {
            None
        };
        authorize(connection, &header, action).await?;
        self.install_shown(&emitter, approved, Some(picks), chose)
            .await
    }

    #[zbus(out_args("outcome"))]
    async fn finish(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<String, Error> {
        let _call = self.admit(connection, &header, Action::Finish).await?;
        let rules = self.rules(&emitter).await?;
        let operation = self.begin(State::Updating, &emitter).await?;
        let record = self
            .work(&operation, &emitter, rules, |update, _| update.finish())
            .await;
        let outcome = match record {
            None => Ok("nothing"),
            Some(record) => self.recorded(record, &emitter).await.map(|outcome| {
                if outcome == Outcome::Finished {
                    "finished"
                } else {
                    "interrupted"
                }
            }),
        };
        self.end(operation, &emitter).await;
        outcome.map(str::to_owned)
    }

    #[zbus(out_args("discarded", "unfinished"))]
    async fn discard(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(bool, Vec<String>), Error> {
        let _call = self.admit(connection, &header, Action::Discard).await?;
        let rules = self.rules(&emitter).await?;
        let operation = self.begin(State::Updating, &emitter).await?;
        let discarded = self
            .work(&operation, &emitter, rules, |update, _| update.discard())
            .await;
        self.end(operation, &emitter).await;
        let unfinished = discarded?;
        Ok((unfinished.is_some(), unfinished.unwrap_or_default()))
    }

    /// Kept beside, not deleted, since someone wrote them.
    async fn revert_settings(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self
            .admit(connection, &header, Action::RevertSettings)
            .await?;
        let _changing = self.changing.lock().await;
        let config = self.settings.config.clone();
        blocking::unblock(move || {
            let mut aside = config.clone().into_os_string();
            aside.push(".old");
            fs::rename(&config, aside).map_err(|error| {
                Error::failed(
                    "cannot set the settings aside",
                    format!("{}: {error}", config.display()),
                )
            })
        })
        .await?;
        self.waits_changed(&emitter).await?;
        self.rules(&emitter).await.map(drop)
    }

    async fn set_waits(
        &self,
        waits: &str,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), Error> {
        let _call = self.admit(connection, &header, Action::SetWaits).await?;
        let wanted: BTreeMap<WaitFor, u32> = serde_json::from_str(waits)
            .map_err(|error| Error::InvalidArgs(format!("not a list of waits: {error}")))?;
        if let Some(days) = wanted.values().find(|days| **days > Wait::MOST_DAYS) {
            return Err(Error::InvalidArgs(format!(
                "a wait is {} days at most, not {days}",
                Wait::MOST_DAYS
            )));
        }
        let _changing = self.changing.lock().await;
        self.rules(&emitter).await?;
        let settings = Arc::clone(&self.settings);
        blocking::unblock(move || settings.set_waits(&wanted))
            .await
            .map_err(|error| Error::failed("cannot change the settings", error))?;
        self.waits_changed(&emitter).await?;
        Ok(())
    }

    #[zbus(property)]
    fn state(&self) -> String {
        self.activity.state().name().to_owned()
    }

    #[zbus(property(emits_changed_signal = "invalidates"))]
    async fn plan(&self) -> String {
        read_kept(self.settings.target.plan()).await
    }

    #[zbus(property(emits_changed_signal = "invalidates"))]
    async fn last_run(&self) -> String {
        read_kept(self.settings.target.last_run()).await
    }

    #[zbus(property)]
    async fn schedule_enabled(
        &self,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<bool> {
        Ok(self.settings.timer.enabled(connection).await?)
    }

    #[zbus(property)]
    async fn schedule_time(&self) -> String {
        let settings = Arc::clone(&self.settings);
        blocking::unblock(move || settings.timer.setting().time.to_string()).await
    }

    /// Empty while the settings are not valid.
    #[zbus(property)]
    async fn waits(&self) -> String {
        let settings = Arc::clone(&self.settings);
        blocking::unblock(move || {
            let waits = settings.rules().map(|rules| rules.waits());
            waits.map_or_else(
                |_| String::new(),
                |waits| serde_json::to_string(&waits).unwrap_or_default(),
            )
        })
        .await
    }

    #[zbus(property)]
    fn countdown_ends(&self) -> u64 {
        self.activity.countdown_ends()
    }

    /// Read from the packages when asked, so it holds from one run to the
    /// next and clears only once the machine restarts. Unreadable, it says
    /// no rather than fail every other property read with it.
    #[zbus(property)]
    async fn restart_needed(&self) -> bool {
        let settings = Arc::clone(&self.settings);
        blocking::unblock(move || {
            // While the settings are not valid, the shipped rules name what
            // starts the machine: the kernel alone would hide a driver
            // installed since, and the settings' problem is told elsewhere.
            let rules = settings.rules().unwrap_or_default();
            settings
                .target
                .restart_needed(&rules)
                .unwrap_or_else(|error| {
                    eprintln!("cannot tell whether a restart is needed: {}", chain(&error));
                    false
                })
        })
        .await
    }

    /// Read from the processes when asked. Whose program each is stays
    /// here: anyone signed in may read this.
    #[zbus(property)]
    async fn services_outdated(&self) -> bool {
        blocking::unblock(services_outdated).await
    }

    /// Why updates are paused, read afresh: empty while the rules are valid.
    #[zbus(property)]
    async fn settings_problem(&self) -> String {
        let settings = Arc::clone(&self.settings);
        let problem = blocking::unblock(move || settings.rules().err().map(|error| paused(&error)))
            .await
            .unwrap_or_default();
        problem.clone_into(&mut self.paused.lock().unwrap_or_else(PoisonError::into_inner));
        problem
    }

    #[zbus(signal)]
    async fn step_started(emitter: &SignalEmitter<'_>, step: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn download_progress(
        emitter: &SignalEmitter<'_>,
        bytes: u64,
        total_bytes: u64,
        files: u32,
        total_files: u32,
        bytes_per_second: u64,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn package_progress(
        emitter: &SignalEmitter<'_>,
        name: &str,
        done: u32,
        total: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn mirrors_tested(
        emitter: &SignalEmitter<'_>,
        tests: Vec<(&str, u64)>,
        chosen: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn warning(emitter: &SignalEmitter<'_>, message: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn noted(emitter: &SignalEmitter<'_>, message: &str) -> zbus::Result<()>;
}

impl Service {
    pub fn new(settings: Settings, lifetime: Lifetime, activity: Activity) -> Self {
        Self {
            settings: Arc::new(settings),
            lifetime,
            activity,
            paused: Mutex::new(String::new()),
            looking: async_lock::Mutex::new(()),
            changing: async_lock::Mutex::new(()),
        }
    }

    /// The rules, read at each call so that a file put right counts at once,
    /// and refused while they are not valid. The shipped rules never stand in:
    /// a setting written to make updates stricter would go unheeded. A change
    /// in why updates are paused is told through `SettingsProblem`.
    async fn rules(&self, emitter: &SignalEmitter<'_>) -> Result<Rules, Error> {
        let settings = Arc::clone(&self.settings);
        let loaded = blocking::unblock(move || settings.rules()).await;
        let problem = loaded.as_ref().err().map(paused).unwrap_or_default();
        let changed = {
            let mut told = self.paused.lock().unwrap_or_else(PoisonError::into_inner);
            let changed = *told != problem;
            told.clone_from(&problem);
            changed
        };
        if changed {
            let _ = self.settings_problem_changed(emitter).await;
        }
        loaded.map_err(|_| Error::Refused(problem))
    }

    /// Keeps the record of a scheduled run refused for `why` before it planned
    /// anything, and gives the refusal.
    async fn refused_run(&self, why: String, emitter: &SignalEmitter<'_>) -> Error {
        let record = LastRun::refused(now(), why.clone());
        self.keep_record(record, emitter).await;
        Error::Refused(why)
    }

    /// Counts a failure to plan, for `error`, and records it once it is no
    /// passing trouble.
    async fn note_no_plan(&self, error: &Error, emitter: &SignalEmitter<'_>) {
        let now = now();
        let path = self.settings.target.unplanned();
        let at = i64::try_from(now).unwrap_or(i64::MAX);
        match blocking::unblock(move || unplanned::count(&path, at)).await {
            Ok(days) if days < DAYS_UNPLANNED => {}
            Ok(days) => {
                let why = format!("Checking for updates has failed on {days} days: {error}");
                let record = LastRun::unplanned(now, why);
                self.keep_record(record, emitter).await;
            }
            Err(error) => eprintln!("cannot count the failures to plan: {error}"),
        }
    }

    async fn keep_record(&self, record: LastRun, emitter: &SignalEmitter<'_>) {
        let path = self.settings.target.last_run();
        match blocking::unblock(move || record.write(&path)).await {
            Ok(()) => {
                let _ = self.last_run_invalidate(emitter).await;
            }
            Err(error) => {
                let _ = Self::warning(
                    emitter,
                    &format!("cannot keep the record of the run: {error}"),
                )
                .await;
            }
        }
    }

    /// Counts the call as running, and asks polkit whether its caller may
    /// do `action`.
    async fn admit(
        &self,
        connection: &Connection,
        header: &Header<'_>,
        action: Action,
    ) -> Result<Call, Error> {
        let call = self.lifetime.call();
        authorize(connection, header, action).await?;
        Ok(call)
    }

    async fn begin(&self, state: State, emitter: &SignalEmitter<'_>) -> Result<Operation, Error> {
        let operation = self.activity.begin_first(state).await?;
        self.state_changed(emitter).await?;
        Ok(operation)
    }

    async fn end(&self, operation: Operation, emitter: &SignalEmitter<'_>) {
        let counting_down = self.activity.countdown_ends() != 0;
        drop(operation);
        // The operation has ended whether or not these go out: a client
        // that misses them reads the properties again.
        let _ = self.state_changed(emitter).await;
        if counting_down {
            let _ = self.countdown_ends_changed(emitter).await;
        }
        // The build that was installed answers the calls to come.
        if is_replaced() {
            self.lifetime.stop();
        }
    }

    async fn moved_on(&self, operation: &Operation, state: State, emitter: &SignalEmitter<'_>) {
        operation.set(state);
        let _ = self.state_changed(emitter).await;
        let _ = self.countdown_ends_changed(emitter).await;
    }

    /// Plans afresh once an update has ended, however it ended, so that what
    /// is shown as left is never older than the update. It is an operation of
    /// its own, since the update's may have been cancelled. Its own failure is
    /// only logged.
    async fn check_again(&self, emitter: &SignalEmitter<'_>) {
        let checked = async {
            let rules = self.rules(emitter).await?;
            let operation = self.begin(State::Checking, emitter).await?;
            let planned = self.make_plan(&operation, emitter, rules).await;
            self.end(operation, emitter).await;
            planned
        };
        if let Err(error) = checked.await {
            eprintln!("cannot check again after the update: {error}");
        }
    }

    async fn make_plan(
        &self,
        operation: &Operation,
        emitter: &SignalEmitter<'_>,
        rules: Rules,
    ) -> Result<Plan, Error> {
        let planned: Result<Plan, Error> = self
            .work(operation, emitter, rules.clone(), |update, web| {
                let mut plan = update.plan(web.sources())?;
                // What the rules already warned of, with what came of it,
                // is not said twice.
                let unsaid: Vec<String> = web
                    .unavailable()
                    .into_iter()
                    .filter(|unavailable| {
                        !plan
                            .warnings()
                            .iter()
                            .any(|warning| warning.contains(&unavailable.location))
                    })
                    .map(|unavailable| chain(unavailable))
                    .collect();
                for warning in unsaid {
                    plan.warn(warning);
                }
                Ok::<_, saferupdate_core::Error>(plan)
            })
            .await
            .map_err(Error::from);
        let path = self.settings.target.plan();
        let planned = planned.and_then(|plan| {
            let kept = plan.write(&path).map_err(|error| {
                Error::failed(
                    "cannot keep the plan",
                    format!("{}: {error}", path.display()),
                )
            });
            kept.map(|()| plan)
        });
        match &planned {
            Ok(_) => {
                if let Err(error) = unplanned::clear(&self.settings.target.unplanned()) {
                    eprintln!("cannot clear the count of failures to plan: {error}");
                }
            }
            Err(Error::Cancelled) => {}
            Err(error) => self.note_no_plan(error, emitter).await,
        }
        let plan = planned?;
        self.plan_invalidate(emitter).await?;
        Ok(plan)
    }

    /// Installs SaferUpdate's newest release when there is one to install by
    /// itself, and returns whether it did. What goes wrong is only told, so
    /// that the rest is still done.
    ///
    /// # Errors
    ///
    /// [`Error::Cancelled`] when it was asked to stop, installed or not: so
    /// was whatever it goes before.
    async fn itself_first(&self, emitter: &SignalEmitter<'_>, rules: Rules) -> Result<bool, Error> {
        if !matches!(self.activity.state(), State::Idle | State::KeepingUpdates) {
            return Ok(false);
        }
        // Another caller's look is as good.
        let Some(_looking) = self.looking.try_lock() else {
            return Ok(false);
        };
        // Nothing is shown to run while only looking, which most times
        // finds nothing.
        let settings = Arc::clone(&self.settings);
        let looking = rules.clone();
        let found = blocking::unblock(move || {
            let mut web = settings.web(&looking);
            Update::new(settings.target.clone(), &looking).newer_itself(web.sources().releases)
        })
        .await;
        let release = match found {
            Ok(Some(release)) => release,
            Ok(None) => return Ok(false),
            Err(error) => {
                eprintln!("SaferUpdate does not update itself now: {}", chain(&error));
                return Ok(false);
            }
        };
        let operation = match self.begin(State::UpdatingItself, emitter).await {
            Ok(operation) => operation,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(_) => return Ok(false),
        };
        let installed = self
            .work(&operation, emitter, rules, move |update, web| {
                update.update_itself(&release, web.sources().releases)
            })
            .await;
        if matches!(installed, Ok(true)) {
            // Made by the build before, and with this update in it.
            let _ = fs::remove_file(self.settings.target.plan());
            let _ = self.plan_invalidate(emitter).await;
        }
        let cancelled = operation.cancel().is_requested();
        self.end(operation, emitter).await;
        if cancelled {
            return Err(Error::Cancelled);
        }
        match installed {
            Ok(installed) => Ok(installed),
            Err(error) => {
                let why = format!("SaferUpdate could not update itself: {}", chain(&error));
                let _ = Self::warning(emitter, &why).await;
                eprintln!("{why}");
                Ok(false)
            }
        }
    }

    /// Installs what a person `approved`, and only their `picks` if there are
    /// any, and removes what they chose to `remove`, unless something of these
    /// is no longer as it was shown to them.
    async fn install_shown(
        &self,
        emitter: &SignalEmitter<'_>,
        approved: Vec<Held>,
        picks: Option<Vec<Pick>>,
        remove: Option<ChosenRemoval>,
    ) -> Result<(), Error> {
        let rules = self.rules(emitter).await?;
        let operation = self.begin(State::Updating, emitter).await?;
        // Read once the operation is running, so that no check changes
        // what waits between this and the update.
        let target = self.settings.target.clone();
        let shown = (
            approved.clone(),
            picks.clone().unwrap_or_default(),
            remove.clone(),
        );
        let changed = blocking::unblock(move || {
            let (approved, picks, remove) = shown;
            changed_since_shown(&approved, &set_aside(&target)?)?;
            still_offered(&picks, remove.as_ref(), &target)
        })
        .await;
        let installed = match changed {
            Ok(()) => {
                self.run(&operation, emitter, rules, move |update| {
                    let mut update = update.with_approved(approved);
                    if let Some(picks) = picks {
                        update = update.with_picks(picks);
                    }
                    match remove {
                        Some(chose) => update.with_removal(chose),
                        None => update,
                    }
                })
                .await
            }
            Err(error) => Err(error),
        };
        self.end(operation, emitter).await;
        self.check_again(emitter).await;
        installed.map(drop)
    }

    /// Plans and installs by `rules`, with what a person chose as `choosing`
    /// tells the update, and keeps the record.
    async fn run<C>(
        &self,
        operation: &Operation,
        emitter: &SignalEmitter<'_>,
        rules: Rules,
        choosing: C,
    ) -> Result<Outcome, Error>
    where
        C: FnOnce(Update<'_>) -> Update<'_> + Send + 'static,
    {
        let record = self
            .work(operation, emitter, rules, |update, web| {
                choosing(update).run(web.sources())
            })
            .await;
        self.recorded(record, emitter).await
    }

    /// Tells what the run whose `record` was kept changed, and how it ended.
    /// The plan kept before no longer holds once anything installed.
    async fn recorded(
        &self,
        record: LastRun,
        emitter: &SignalEmitter<'_>,
    ) -> Result<Outcome, Error> {
        // A run that failed partway may still have changed packages.
        let changed = !record.installed.is_empty() || !record.removed.is_empty();
        if changed {
            match fs::remove_file(self.settings.target.plan()) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    eprintln!("cannot remove the old plan: {error}");
                    let _ = Self::warning(
                        emitter,
                        "This list may be out of date. Click Check Now to refresh it.",
                    )
                    .await;
                }
                _ => {}
            }
            self.plan_invalidate(emitter).await?;
        }
        self.last_run_invalidate(emitter).await?;
        if changed {
            self.restart_needed_changed(emitter).await?;
            self.services_outdated_changed(emitter).await?;
        }
        match record.outcome {
            Outcome::Installed
            | Outcome::NothingToInstall
            | Outcome::Finished
            | Outcome::Interrupted => Ok(record.outcome),
            Outcome::Cancelled => Err(Error::Cancelled),
            Outcome::Refused => Err(Error::Refused(record.errors.join("; "))),
            Outcome::Failed => Err(Error::Failed(record.errors.join("; "))),
        }
    }

    /// Plans, counts down while anyone signed in may postpone it, and
    /// installs.
    async fn scheduled(
        &self,
        operation: &Operation,
        connection: &Connection,
        emitter: &SignalEmitter<'_>,
        rules: Rules,
    ) -> Result<Scheduled, Error> {
        let plan = self.make_plan(operation, emitter, rules.clone()).await?;
        if !plan.installs_anything() {
            return Ok(Scheduled::NotRun("nothing_to_install"));
        }
        // Should logind not answer, a countdown nobody sees costs only its
        // seconds, while an update nobody could postpone costs more.
        if logind::anyone_signed_in(connection).await.unwrap_or(true) {
            let countdown = rules.countdown();
            let ending = operation.count_down(now() + countdown.as_secs());
            let _ = self.state_changed(emitter).await;
            let _ = self.countdown_ends_changed(emitter).await;
            let ended = future::or(
                async {
                    async_io::Timer::after(countdown).await;
                    operation.finish_countdown(&ending)
                },
                async { ending.recv().await.ok() },
            )
            .await;
            match ended {
                None => {}
                Some(Ending::Postponed) => return Ok(Scheduled::NotRun("postponed")),
                Some(Ending::Cancelled) => return Err(Error::Cancelled),
            }
        }
        self.moved_on(operation, State::Updating, emitter).await;
        Ok(Scheduled::Ran(
            match self.run(operation, emitter, rules, |update| update).await? {
                Outcome::Installed => "updated",
                Outcome::Finished => "finished",
                Outcome::Interrupted => "interrupted",
                _ => "nothing_to_install",
            },
        ))
    }

    /// Runs `work` on a thread of its own, with an update by `rules` that
    /// `operation` stops and the sources read from the web, sending its
    /// progress out as signals.
    async fn work<T, W>(
        &self,
        operation: &Operation,
        emitter: &SignalEmitter<'_>,
        rules: Rules,
        work: W,
    ) -> T
    where
        T: Send + 'static,
        W: FnOnce(Update<'_>, &mut Web) -> T + Send + 'static,
    {
        let (sender, progress) = mpsc::channel();
        let emitter = emitter.to_owned();
        // A thread of its own, so the signals go out in the order the work
        // sends them.
        let forwarding = blocking::unblock(move || {
            for event in progress {
                // A signal no one hears costs nothing; a lost one, only
                // that client's view.
                let _ = async_io::block_on(emit(&emitter, event));
            }
        });
        let settings = Arc::clone(&self.settings);
        let cancel = operation.cancel();
        let result = blocking::unblock(move || {
            let update = Update::new(settings.target.clone(), &rules)
                .with_progress(sender)
                .with_cancel(cancel);
            let mut web = settings.web(&rules);
            work(update, &mut web)
        })
        .await;
        forwarding.await;
        result
    }
}

/// Whether the build running is no longer the one installed: the kernel
/// marks the file it started from once another has taken its place.
fn is_replaced() -> bool {
    fs::read_link("/proc/self/exe")
        .is_ok_and(|path| path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)"))
}

/// Why updates are paused while the rules cannot be loaded, for `error`.
fn paused(error: &saferupdate_core::Error) -> String {
    let (path, why) = match error {
        saferupdate_core::Error::RulesInvalid { path, why } => (path, why.clone()),
        saferupdate_core::Error::RulesUnreadable { path, source } => (path, source.to_string()),
        other => return format!("Invalid settings prevented our updates. ({})", chain(other)),
    };
    format!(
        "Invalid settings prevented our updates. The config is at {} if you intended manual \
         edits. ({why})",
        path.display()
    )
}

/// When the last update on `target` ended well, in seconds since the Unix
/// epoch: after one that did not, a night missed is always made up.
fn last_update(target: &Target) -> Option<i64> {
    let record: LastRun = serde_json::from_slice(&fs::read(target.last_run()).ok()?).ok()?;
    matches!(
        record.outcome,
        Outcome::Installed | Outcome::NothingToInstall
    )
    .then(|| record.finished.try_into().ok())
    .flatten()
}

/// What a person picked, as `Install` takes it: an update, with why it waits
/// if it does, or a package to remove, with the one that stays and the version
/// of each package new to the machine that comes of it.
#[derive(Deserialize)]
struct Picked {
    name: String,
    version: String,
    #[serde(default)]
    reasons: Vec<HoldReason>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    remove: bool,
    #[serde(default)]
    keeps: String,
    #[serde(default)]
    brings: BTreeMap<String, String>,
}

impl Picked {
    /// What of why it waits only a person's word lifts.
    fn approved(&self) -> impl Iterator<Item = Held> {
        let reasons = self.reasons.iter();
        reasons
            .filter(|reason| reason.may_be_approved() || reason.is_lock())
            .map(|reason| Held {
                name: self.name.clone(),
                version: self.version.clone(),
                reason: reason.clone(),
            })
    }

    /// The choice of this to remove and `picks` to install, should the plan
    /// kept still offer that.
    fn chosen(&self, picks: &[Pick], target: &Target) -> Result<ChosenRemoval, Error> {
        let plan = Plan::read(&target.plan())
            .map_err(|error| Error::failed("cannot read what was offered", error))?;
        let installs: BTreeSet<String> = picks.iter().map(|pick| pick.name.clone()).collect();
        let offered = plan.offered_choice(|conflict, choice| {
            choice.removes == self.name
                && conflict.keeps(&self.name) == self.keeps
                && choice.version == self.version
                && choice.installs == installs
                && choice.brings == self.brings
        });
        let Some((conflict, _)) = offered else {
            return Err(changed(&BTreeSet::from([self.name.as_str()])));
        };
        Ok(ChosenRemoval {
            removes: self.name.clone(),
            conflict: conflict.clone(),
        })
    }
}

impl From<Picked> for Pick {
    fn from(picked: Picked) -> Self {
        Self {
            reasons: picked.reasons,
            name: picked.name,
            version: picked.version,
            provider: picked.provider,
        }
    }
}

/// Refuses what was `shown` and approved, should any of it no longer wait as
/// shown in what is `now` set aside: an approval holds only for what a
/// person saw.
fn changed_since_shown(shown: &[Held], now: &[Held]) -> Result<(), Error> {
    let changed: BTreeSet<&str> = shown
        .iter()
        .filter(|held| !now.contains(held))
        .map(|held| held.name.as_str())
        .collect();
    refuse_changed(&changed)
}

/// Refuses a provider that a person chose, should the plan kept not offer it
/// for that update, and what they chose to `remove`, should it not offer that.
fn still_offered(
    picks: &[Pick],
    remove: Option<&ChosenRemoval>,
    target: &Target,
) -> Result<(), Error> {
    let chosen: Vec<(&Pick, &str)> = picks
        .iter()
        .filter_map(|pick| Some((pick, pick.provider.as_deref()?)))
        .collect();
    if chosen.is_empty() && remove.is_none() {
        return Ok(());
    }
    let plan = Plan::read(&target.plan())
        .map_err(|error| Error::failed("cannot read what was offered", error))?;
    let changed = chosen
        .into_iter()
        .filter(|(pick, provider)| !plan.offers_provider(&pick.name, &pick.version, provider))
        .map(|(pick, _)| pick.name.as_str())
        .chain(
            remove
                .filter(|chose| !plan.conflicts().contains(&chose.conflict))
                .map(|chose| chose.removes.as_str()),
        )
        .collect();
    refuse_changed(&changed)
}

fn refuse_changed(names: &BTreeSet<&str>) -> Result<(), Error> {
    if names.is_empty() {
        Ok(())
    } else {
        Err(changed(names))
    }
}

fn changed(names: &BTreeSet<&str>) -> Error {
    let names: Vec<&str> = names.iter().copied().collect();
    Error::InvalidArgs(format!(
        "this changed since you saw it: {}",
        names.join(", ")
    ))
}

/// What waits for approval as a client shows it: from the plan, while one
/// is kept, or else from the last run's record, if there is one.
fn set_aside(target: &Target) -> Result<Vec<Held>, Error> {
    let unreadable = |error: io::Error| Error::failed("cannot read what was set aside", error);
    let missing = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
    match Plan::read(&target.plan()) {
        Ok(plan) => return Ok(plan.approvable()),
        Err(error) if !missing(&error) => return Err(unreadable(error)),
        Err(_) => {}
    }
    match fs::read(target.last_run()) {
        Ok(json) => serde_json::from_slice::<LastRun>(&json)
            .map(|record| record.set_aside())
            .map_err(|error| unreadable(io::Error::other(error))),
        Err(error) if missing(&error) => Ok(Vec::new()),
        Err(error) => Err(unreadable(error)),
    }
}

/// What the service keeps at `path`, or nothing.
async fn read_kept(path: PathBuf) -> String {
    blocking::unblock(move || fs::read_to_string(path).unwrap_or_default()).await
}

async fn emit(emitter: &SignalEmitter<'_>, progress: Progress) -> zbus::Result<()> {
    match progress {
        Progress::Step(step) => match step_name(step) {
            Some(name) => Service::step_started(emitter, name).await,
            None => Ok(()),
        },
        Progress::Download(downloaded) => {
            Service::download_progress(
                emitter,
                downloaded.bytes,
                downloaded.total,
                count(downloaded.files),
                count(downloaded.total_files),
                downloaded.speed,
            )
            .await
        }
        Progress::MirrorsTested(report) => {
            let tests = report
                .tests
                .iter()
                .map(|(server, speed)| (server.as_str(), *speed))
                .collect();
            Service::mirrors_tested(emitter, tests, report.chosen.as_deref().unwrap_or_default())
                .await
        }
        Progress::Package { name, done, total } => {
            Service::package_progress(emitter, &name, count(done), count(total)).await
        }
        Progress::Warning(message) => Service::warning(emitter, &message).await,
        Progress::Noted(message) => {
            eprintln!("{message}");
            Service::noted(emitter, &message).await
        }
        _ => Ok(()),
    }
}

fn step_name(step: Step) -> Option<&'static str> {
    Some(match step {
        Step::Planning => "planning",
        Step::Downloading => "downloading",
        Step::TestingMirrors => "testing_mirrors",
        Step::RankingMirrors => "ranking_mirrors",
        Step::Checking => "checking",
        Step::Installing => "installing",
        Step::Building => "building",
        _ => return None,
    })
}

fn count(number: usize) -> u32 {
    number.try_into().unwrap_or(u32::MAX)
}

/// Now, in seconds since the Unix epoch.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
