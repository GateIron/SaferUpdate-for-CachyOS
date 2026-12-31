// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The operation running: never more than one, and what stops it.

use crate::error::Error;
use async_io::Timer;
use saferupdate_core::apply::Cancel;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Idle,
    Checking,
    Countdown,
    Updating,
    UpdatingItself,
    RankingMirrors,
    TestingMirrors,
    KeepingUpdates,
}

impl State {
    /// As the D-Bus interface names it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::Countdown => "countdown",
            Self::Updating => "updating",
            Self::UpdatingItself => "updating_itself",
            Self::RankingMirrors => "ranking_mirrors",
            Self::TestingMirrors => "testing_mirrors",
            Self::KeepingUpdates => "keeping_updates",
        }
    }
}

/// How a scheduled update's countdown ended early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Postponed,
    Cancelled,
}

#[derive(Clone, Default)]
pub struct Activity(Arc<Mutex<Shared>>);

#[derive(Default)]
struct Shared {
    running: Option<Running>,
    /// Asked to stop: no operation starts again.
    stopping: bool,
}

struct Running {
    state: State,
    cancel: Cancel,
    countdown: Option<Countdown>,
}

struct Countdown {
    /// When it ends, in seconds since the Unix epoch.
    ends: u64,
    endings: async_channel::Sender<Ending>,
}

impl Activity {
    /// Starts an operation in `state`, unless one is running or the
    /// service is stopping. One that started after the stop could keep the
    /// service from exiting for as long as it ran.
    pub fn begin(&self, state: State) -> Result<Operation, Error> {
        let mut shared = self.shared();
        if shared.stopping {
            return Err(Error::Cancelled);
        }
        if shared.running.is_some() {
            return Err(Error::Busy);
        }
        let cancel = Cancel::new();
        shared.running = Some(Running {
            state,
            cancel: cancel.clone(),
            countdown: None,
        });
        Ok(Operation {
            activity: self.clone(),
            cancel,
        })
    }

    /// Starts an operation as [`Self::begin`] does, once the updates being
    /// downloaded for later, if that is what is running, have stopped to let
    /// it.
    pub async fn begin_first(&self, state: State) -> Result<Operation, Error> {
        while state != State::KeepingUpdates && self.state() == State::KeepingUpdates {
            // Gone since is as good as stopped.
            let _ = self.cancel();
            Timer::after(POLL).await;
        }
        self.begin(state)
    }

    /// Returns once no check is running, or at `until`.
    pub async fn check_over(&self, until: Instant) {
        while self.state() == State::Checking && Instant::now() < until {
            Timer::after(POLL).await;
        }
    }

    /// Starts an operation as [`Self::begin_first`] does, once no check is
    /// running, for which it waits no longer than `until`.
    pub async fn begin_after_check(
        &self,
        state: State,
        until: Instant,
    ) -> Result<Operation, Error> {
        loop {
            self.check_over(until).await;
            match self.begin_first(state).await {
                // Idle is a check that ended just after it was in the way.
                Err(Error::Busy)
                    if matches!(self.state(), State::Checking | State::Idle)
                        && Instant::now() < until => {}
                begun => return begun,
            }
        }
    }

    /// Stops the operation running: a countdown ends at once, anything
    /// else when it next can.
    pub fn cancel(&self) -> Result<(), Error> {
        let shared = self.shared();
        let running = shared.running.as_ref().ok_or(Error::Idle)?;
        running.cancel.request();
        if let Some(countdown) = &running.countdown {
            let _ = countdown.endings.try_send(Ending::Cancelled);
        }
        Ok(())
    }

    /// Stops the operation running, if any, and refuses any more.
    pub fn stop(&self) {
        self.shared().stopping = true;
        let _ = self.cancel();
    }

    pub fn postpone(&self) -> Result<(), Error> {
        let shared = self.shared();
        let countdown = shared
            .running
            .as_ref()
            .and_then(|running| running.countdown.as_ref())
            .ok_or(Error::Idle)?;
        let _ = countdown.endings.try_send(Ending::Postponed);
        Ok(())
    }

    pub fn state(&self) -> State {
        self.shared()
            .running
            .as_ref()
            .map_or(State::Idle, |running| running.state)
    }

    /// When the countdown ends, in seconds since the Unix epoch, or 0.
    pub fn countdown_ends(&self) -> u64 {
        self.shared()
            .running
            .as_ref()
            .and_then(|running| running.countdown.as_ref())
            .map_or(0, |countdown| countdown.ends)
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The operation running, until dropped.
pub struct Operation {
    activity: Activity,
    cancel: Cancel,
}

impl Operation {
    pub fn cancel(&self) -> Cancel {
        self.cancel.clone()
    }

    /// Moves it on to `state`, ending any countdown.
    pub fn set(&self, state: State) {
        if let Some(running) = self.activity.shared().running.as_mut() {
            running.state = state;
            running.countdown = None;
        }
    }

    /// Starts a countdown that ends at `ends`, in seconds since the Unix
    /// epoch, unless it is postponed or cancelled first, as the receiver
    /// hears.
    pub fn count_down(&self, ends: u64) -> async_channel::Receiver<Ending> {
        let (endings, ending) = async_channel::bounded(1);
        if let Some(running) = self.activity.shared().running.as_mut() {
            running.state = State::Countdown;
            running.countdown = Some(Countdown { ends, endings });
        }
        ending
    }

    /// Ends the countdown as its time runs out, and returns how it ended
    /// if it was postponed or cancelled just before. Under the lock, so a
    /// postpone either lands before and counts, or after and is refused.
    pub fn finish_countdown(&self, ending: &async_channel::Receiver<Ending>) -> Option<Ending> {
        let mut shared = self.activity.shared();
        if let Some(running) = shared.running.as_mut() {
            running.countdown = None;
        }
        ending.try_recv().ok()
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        self.activity.shared().running = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{Activity, Ending, State};
    use crate::error::Error;
    use std::time::{Duration, Instant};

    #[test]
    fn only_a_check_is_waited_for_and_not_for_ever() {
        let activity = Activity::default();
        let begin = |within| {
            let until = Instant::now() + Duration::from_millis(within);
            async_io::block_on(activity.begin_after_check(State::Updating, until))
        };
        let checking = activity.begin(State::Checking).unwrap();
        assert_eq!(begin(100).err(), Some(Error::Busy));

        let ending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(checking);
        });
        let updating = begin(60_000).unwrap();
        ending.join().unwrap();

        let started = Instant::now();
        assert_eq!(begin(60_000).err(), Some(Error::Busy));
        assert!(started.elapsed() < Duration::from_secs(30));
        drop(updating);
    }

    #[test]
    fn one_operation_runs_at_a_time() {
        let activity = Activity::default();
        let operation = activity.begin(State::Checking).unwrap();

        assert_eq!(activity.begin(State::Updating).err(), Some(Error::Busy));
        assert_eq!(activity.state(), State::Checking);

        drop(operation);
        assert_eq!(activity.state(), State::Idle);
        assert!(activity.begin(State::Updating).is_ok());
    }

    #[test]
    fn updates_downloaded_for_later_stop_for_another_operation() {
        let activity = Activity::default();
        let keeping = activity.begin(State::KeepingUpdates).unwrap();
        let cancel = keeping.cancel();
        let stopping = std::thread::spawn(move || {
            while !cancel.is_requested() {
                std::thread::yield_now();
            }
            drop(keeping);
        });

        let updating = async_io::block_on(activity.begin_first(State::Updating)).unwrap();

        stopping.join().unwrap();
        assert_eq!(activity.state(), State::Updating);
        assert_eq!(
            async_io::block_on(activity.begin_first(State::KeepingUpdates)).err(),
            Some(Error::Busy)
        );
        assert!(!updating.cancel().is_requested());
    }

    #[test]
    fn cancel_stops_the_operation_and_ends_its_countdown() {
        let activity = Activity::default();
        assert_eq!(activity.cancel(), Err(Error::Idle));
        let operation = activity.begin(State::Checking).unwrap();
        let ending = operation.count_down(1_000);
        assert_eq!(activity.countdown_ends(), 1_000);

        activity.cancel().unwrap();

        assert!(operation.cancel().is_requested());
        assert_eq!(ending.try_recv(), Ok(Ending::Cancelled));
    }

    #[test]
    fn only_a_countdown_can_be_postponed() {
        let activity = Activity::default();
        let operation = activity.begin(State::Checking).unwrap();
        assert_eq!(activity.postpone(), Err(Error::Idle));

        let ending = operation.count_down(1_000);
        activity.postpone().unwrap();
        assert_eq!(ending.try_recv(), Ok(Ending::Postponed));

        operation.set(State::Updating);
        assert_eq!(activity.countdown_ends(), 0);
        assert_eq!(activity.postpone(), Err(Error::Idle));
    }

    #[test]
    fn a_postpone_counts_only_until_the_countdown_finishes() {
        let activity = Activity::default();
        let operation = activity.begin(State::Checking).unwrap();
        let ending = operation.count_down(1_000);
        activity.postpone().unwrap();
        assert_eq!(operation.finish_countdown(&ending), Some(Ending::Postponed));

        let ending = operation.count_down(2_000);
        assert_eq!(operation.finish_countdown(&ending), None);
        assert_eq!(activity.postpone(), Err(Error::Idle));
    }

    #[test]
    fn once_stopping_nothing_starts() {
        let activity = Activity::default();
        let operation = activity.begin(State::Checking).unwrap();

        activity.stop();

        assert!(operation.cancel().is_requested());
        drop(operation);
        assert_eq!(
            activity.begin(State::Updating).err(),
            Some(Error::Cancelled)
        );
    }
}
