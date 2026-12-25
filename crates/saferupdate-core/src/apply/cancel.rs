// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Stopping a run on request, and libalpm's download with it.
//!
//! libalpm has no way to interrupt a download. It downloads in a child
//! process, running as pacman's `DownloadUser`, while it ignores SIGINT
//! itself; the child takes SIGINT's default action. So a download stops when
//! that child is sent SIGINT. libalpm then keeps what it fetched as partial
//! files, which the next download resumes, fails the commit, and raises the
//! same signal in this process.
//!
//! The process's signals belong to the program, which must therefore
//! handle SIGINT while a run goes, or libalpm's ends it, and pass each one
//! to [`Cancel::interrupted`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{fs, process, thread};

/// A request to stop a run, which any thread may make.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<Flags>);

#[derive(Debug, Default)]
struct Flags {
    requested: AtomicBool,
    /// The run interrupted a download to switch mirrors, so the SIGINT
    /// libalpm raises for it is not a request to stop.
    expected: AtomicBool,
}

impl Cancel {
    /// A request not yet made.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the run to stop. Before anything installs it stops at once,
    /// leaving the system as it was; once packages install, it finishes.
    pub fn request(&self) {
        self.0.requested.store(true, Ordering::Release);
    }

    /// Tells the run that the process received SIGINT. It stops the run,
    /// unless libalpm raised it for a download the run interrupted itself.
    pub fn interrupted(&self) {
        if !self.0.expected.swap(false, Ordering::AcqRel) {
            self.request();
        }
    }

    /// Whether the run has been asked to stop.
    #[must_use]
    pub fn is_requested(&self) -> bool {
        self.0.requested.load(Ordering::Acquire)
    }

    /// Waits for the SIGINT libalpm raises for a download interrupted to
    /// switch mirrors, then forgets it. It comes at once if it comes, but
    /// the program may pass it on from another thread; and it may not come,
    /// when the download finished first.
    fn absorb_expected(&self) {
        const RAISED_WITHIN: Duration = Duration::from_secs(1);
        let started = Instant::now();
        while self.0.expected.load(Ordering::Acquire) && started.elapsed() < RAISED_WITHIN {
            thread::sleep(Duration::from_millis(5));
        }
        self.0.expected.store(false, Ordering::Release);
    }
}

/// Why a watched download stopped early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stopped {
    /// It was not stopped.
    No,
    /// The run was asked to stop.
    Cancelled,
    /// `stop_early` said so: it was too slow, or took too long.
    Early,
}

/// Runs `download` on this thread while another watches: when the run is
/// asked to stop, or `stop_early` says to, it interrupts the download,
/// again every tenth of a second until the download returns, since
/// libalpm may not have started its child yet. `user` is the user pacman
/// downloads as, if any.
pub(super) fn watch<R>(
    cancel: &Cancel,
    user: Option<u32>,
    mut stop_early: impl FnMut() -> bool + Send,
    download: impl FnOnce() -> R,
) -> (R, Stopped) {
    // A fork takes the name of the thread that forked, not the process's.
    let children = Stat::of("thread-self").map(|stat| Children {
        command: stat.command,
        user,
    });
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            let mut stopped = Stopped::No;
            while !done.load(Ordering::Acquire) {
                if stopped == Stopped::No {
                    if cancel.is_requested() {
                        stopped = Stopped::Cancelled;
                    } else if stop_early() {
                        cancel.0.expected.store(true, Ordering::Release);
                        stopped = Stopped::Early;
                    }
                }
                if let (Some(children), false) = (&children, stopped == Stopped::No) {
                    children.interrupt();
                }
                thread::sleep(Duration::from_millis(100));
            }
            stopped
        });
        let result = download();
        done.store(true, Ordering::Release);
        let stopped = watcher.join().unwrap_or(Stopped::No);
        if stopped == Stopped::Early {
            cancel.absorb_expected();
        }
        (result, stopped)
    })
}

/// libalpm's download child: a child of this process, named as the thread
/// that forked it, running as pacman's download user when it has one.
struct Children {
    command: String,
    user: Option<u32>,
}

impl Children {
    fn interrupt(&self) {
        for child in self.of(process::id()) {
            if let Some(pid) = i32::try_from(child)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::INT);
            }
        }
    }

    /// Those of `parent`'s children, from `/proc`.
    fn of(&self, parent: u32) -> Vec<u32> {
        let Ok(entries) = fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter(|&pid| {
                Stat::of(&pid.to_string())
                    .is_some_and(|stat| stat.parent == parent && stat.command == self.command)
                    && self.user.is_none_or(|user| real_uid(pid) == Some(user))
            })
            .collect()
    }
}

/// The user a name stands for in `/etc/passwd`, where libalpm looks it up.
pub(super) fn uid_of(user: &str) -> Option<u32> {
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next()? == user).then_some(())?;
        fields.nth(1)?.parse().ok()
    })
}

/// The real user a process runs as.
fn real_uid(pid: u32) -> Option<u32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// What `/proc/<pid>/stat` says of a process.
#[derive(Debug, PartialEq, Eq)]
struct Stat {
    command: String,
    parent: u32,
}

impl Stat {
    fn of(pid: &str) -> Option<Self> {
        Self::parse(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    /// The command is in brackets and may hold anything, brackets
    /// included; the parent is the second field after it.
    fn parse(stat: &str) -> Option<Self> {
        let (_, rest) = stat.split_once('(')?;
        let (command, fields) = rest.rsplit_once(')')?;
        Some(Self {
            command: command.to_owned(),
            parent: fields.split_whitespace().nth(1)?.parse().ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Cancel, Children, Stat, Stopped, real_uid, uid_of, watch};
    use std::process::{self, Command};
    use std::thread;
    use std::time::{Duration, Instant};

    #[test]
    fn the_command_and_parent_are_read_past_brackets_and_spaces() {
        assert_eq!(
            Stat::parse("42 (a) b) (c) S 7 42 42 0"),
            Some(Stat {
                command: "a) b) (c".to_owned(),
                parent: 7
            })
        );
        assert_eq!(Stat::parse("garbage"), None);
    }

    #[test]
    fn users_are_found_as_libalpm_finds_them() {
        assert_eq!(uid_of("root"), Some(0));
        assert_eq!(uid_of("no such user here"), None);
        assert_eq!(
            real_uid(process::id()),
            Some(rustix::process::getuid().as_raw())
        );
    }

    #[test]
    fn a_sigint_libalpm_raises_for_a_mirror_switch_is_not_a_request_to_stop() {
        let cancel = Cancel::new();
        let program = cancel.clone();

        // A thread of its own, since a fork named as a test's thread would
        // be interrupted: names are cut to 15 bytes, which every test here
        // shares.
        let watched = cancel.clone();
        let ((), stopped) = thread::Builder::new()
            .name("mirror-switch".to_owned())
            .spawn(move || {
                watch(
                    &watched,
                    None,
                    || true,
                    || {
                        thread::sleep(Duration::from_millis(300));
                        program.interrupted();
                    },
                )
            })
            .unwrap()
            .join()
            .unwrap();

        assert_eq!(stopped, Stopped::Early);
        assert!(!cancel.is_requested());
        cancel.interrupted();
        assert!(cancel.is_requested());
    }

    /// A thread named `sleep` downloads, and a `sleep` it starts stands in
    /// for libalpm's fork, before and after it is listed.
    #[test]
    fn a_request_interrupts_the_download_child_and_nothing_else() {
        let cancel = Cancel::new();
        cancel.request();
        let started = Instant::now();

        let (status, stopped, mut other) = thread::Builder::new()
            .name("sleep".to_owned())
            .spawn(move || {
                let other = Command::new("tail")
                    .args(["-f", "/dev/null"])
                    .spawn()
                    .unwrap();
                let (status, stopped) = watch(
                    &cancel,
                    None,
                    || false,
                    || {
                        // A shell starting this test in the background has
                        // it ignore SIGINT, which children inherit.
                        let mut fork = Command::new("env")
                            .args(["--default-signal=INT", "sleep", "30"])
                            .spawn()
                            .unwrap();
                        fork.wait().unwrap()
                    },
                );
                (status, stopped, other)
            })
            .unwrap()
            .join()
            .unwrap();

        assert_eq!(stopped, Stopped::Cancelled);
        assert!(!status.success());
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(
            other.try_wait().unwrap().is_none(),
            "only the fork is interrupted"
        );
        other.kill().unwrap();
        other.wait().unwrap();
    }

    /// Not `sleep`, which the test above interrupts.
    #[test]
    fn a_child_running_as_another_user_is_not_the_download() {
        let mut child = Command::new("tail")
            .args(["-f", "/dev/null"])
            .spawn()
            .unwrap();
        let me = rustix::process::getuid().as_raw();
        let as_user = |user| Children {
            command: "tail".to_owned(),
            user: Some(user),
        };

        let started = Instant::now();
        while !as_user(me).of(process::id()).contains(&child.id()) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the child is listed"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let others = as_user(me + 1).of(process::id());
        child.kill().unwrap();
        child.wait().unwrap();

        assert!(!others.contains(&child.id()));
    }
}
