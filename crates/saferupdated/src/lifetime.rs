// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! How long the service lives: D-Bus starts it for a call, and it exits
//! once no call has run for a while, or when it is asked to stop and the
//! call running has ended.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The calls running, and when the last ended.
#[derive(Clone)]
pub struct Lifetime {
    shared: Arc<(Mutex<Life>, Condvar)>,
}

struct Life {
    calls: usize,
    last: Instant,
    stopping: bool,
}

/// A call running, until dropped.
pub struct Call {
    lifetime: Lifetime,
}

impl Lifetime {
    pub fn new() -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(Life {
                    calls: 0,
                    last: Instant::now(),
                    stopping: false,
                }),
                Condvar::new(),
            )),
        }
    }

    /// Counts a call as running until the guard is dropped.
    pub fn call(&self) -> Call {
        self.life().calls += 1;
        Call {
            lifetime: self.clone(),
        }
    }

    /// Asks the service to stop once no call runs.
    pub fn stop(&self) {
        self.life().stopping = true;
        self.shared.1.notify_all();
    }

    /// Waits until no call runs and none has for `idle`, or, once asked to
    /// stop, until no call runs.
    pub fn wait_idle(&self, idle: Duration) {
        self.wait_quiet(idle, true);
    }

    /// Once the name is given up, waits until no call runs and none has for
    /// `grace`, counted from now, so that a call the bus routed here just
    /// before is still answered, stopping or not.
    pub fn drain(&self, grace: Duration) {
        self.life().last = Instant::now();
        self.wait_quiet(grace, false);
    }

    fn wait_quiet(&self, quiet_for: Duration, until_stopped: bool) {
        let (_, changed) = &*self.shared;
        let mut life = self.life();
        loop {
            let quiet = life.last.elapsed();
            if life.calls == 0 && ((until_stopped && life.stopping) || quiet >= quiet_for) {
                return;
            }
            let wait = if life.calls == 0 {
                quiet_for.saturating_sub(quiet)
            } else {
                quiet_for
            };
            life = changed
                .wait_timeout(life, wait)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn life(&self) -> MutexGuard<'_, Life> {
        self.shared.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        let mut life = self.lifetime.life();
        life.calls -= 1;
        life.last = Instant::now();
        self.lifetime.shared.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::Lifetime;
    use std::thread;
    use std::time::{Duration, Instant};

    const IDLE: Duration = Duration::from_millis(200);

    #[test]
    fn idle_comes_only_after_the_last_call_ends() {
        let lifetime = Lifetime::new();
        let call = lifetime.call();
        let started = Instant::now();
        let ending = thread::spawn(move || {
            thread::sleep(2 * IDLE);
            drop(call);
        });

        lifetime.wait_idle(IDLE);

        assert!(started.elapsed() >= 3 * IDLE);
        ending.join().unwrap();
    }

    #[test]
    fn a_stop_waits_for_the_call_running_and_no_longer() {
        let lifetime = Lifetime::new();
        let call = lifetime.call();
        lifetime.stop();
        let started = Instant::now();
        let ending = thread::spawn(move || {
            thread::sleep(IDLE / 2);
            drop(call);
        });

        lifetime.wait_idle(Duration::from_secs(60));

        assert!(started.elapsed() < Duration::from_secs(10));
        ending.join().unwrap();
    }

    #[test]
    fn a_call_arriving_as_the_name_goes_is_answered_before_the_exit() {
        let lifetime = Lifetime::new();
        lifetime.stop();
        thread::sleep(IDLE);
        let arriving = lifetime.clone();
        let started = Instant::now();
        let call = thread::spawn(move || {
            thread::sleep(IDLE / 2);
            let call = arriving.call();
            thread::sleep(IDLE);
            drop(call);
        });

        lifetime.drain(IDLE);

        assert!(started.elapsed() >= IDLE / 2 + IDLE + IDLE);
        call.join().unwrap();
    }
}
