// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a run reports as it goes, for a window or a terminal to show.

use alpm::{DownloadEvent, DownloadResult};
use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// One thing a run reports.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Progress {
    /// It has started a step.
    Step(Step),
    /// How far the download has come.
    Download(Downloaded),
    /// The mirrors were tested, because the download was slower than this
    /// connection's usual.
    MirrorsTested(MirrorReport),
    /// libalpm has started on one of the packages, the `done`th of `total`.
    Package {
        /// The package.
        name: String,
        /// How many it has started on, this one included.
        done: usize,
        /// How many it changes.
        total: usize,
    },
    /// Something that did not stop the run.
    Warning(String),
}

/// A step of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Step {
    /// Working out the plan, after bringing the sync databases up to date.
    Planning,
    /// Downloading what installs.
    Downloading,
    /// Testing the mirrors, with packages the download needs.
    TestingMirrors,
    /// Ranking the mirror lists with CachyOS's ranking.
    RankingMirrors,
    /// Checking what was downloaded.
    Checking,
    /// Installing. From here the run cannot be stopped.
    Installing,
    /// Building and installing the updates from the AUR.
    Building,
}

/// How far a download has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Downloaded {
    /// Bytes downloaded.
    pub bytes: u64,
    /// Bytes to download in all.
    pub total: u64,
    /// Files downloaded.
    pub files: usize,
    /// Files to download in all.
    pub total_files: usize,
    /// Bytes a second, over the last few seconds.
    pub speed: u64,
}

/// What came of testing the mirrors.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MirrorReport {
    /// Each test in the order run: the server, and bytes a second, which is
    /// none when the package could not be fetched from it.
    pub tests: Vec<(String, u64)>,
    /// The server moved first, if one was fast enough to move.
    pub chosen: Option<String>,
}

impl MirrorReport {
    /// The best speed any test reached.
    #[must_use]
    pub fn best(&self) -> u64 {
        self.tests
            .iter()
            .map(|&(_, speed)| speed)
            .max()
            .unwrap_or(0)
    }
}

/// Where a run's progress goes, if anywhere. A receiver that has gone away
/// is no reason to stop.
#[derive(Clone, Debug, Default)]
pub(super) struct Reporter(Option<Sender<Progress>>);

impl Reporter {
    pub(super) fn new(sender: Option<Sender<Progress>>) -> Self {
        Self(sender)
    }

    pub(super) fn send(&self, progress: Progress) {
        if let Some(sender) = &self.0 {
            let _ = sender.send(progress);
        }
    }
}

/// Counts a download from libalpm's events, one file at a time.
#[derive(Debug)]
pub(super) struct Meter {
    total: u64,
    total_files: usize,
    files: BTreeMap<String, File>,
    recent: VecDeque<(Instant, u64)>,
    last_report: Option<Instant>,
}

#[derive(Debug, Default)]
struct File {
    downloaded: u64,
    done: bool,
    /// A signature, which libalpm fetches if it can and counts apart.
    optional: bool,
}

impl Meter {
    /// How far back the speed reported looks.
    const SPEED_OVER: Duration = Duration::from_secs(5);
    /// How often progress is reported, at most, between files.
    const REPORT_EVERY: Duration = Duration::from_millis(250);

    /// A meter for `total` bytes in `total_files` files.
    pub(super) fn new(total: u64, total_files: usize) -> Self {
        Self {
            total,
            total_files,
            files: BTreeMap::new(),
            recent: VecDeque::new(),
            last_report: None,
        }
    }

    /// Takes in an event for `file`, and returns progress to report, when
    /// there is some worth reporting.
    pub(super) fn event(&mut self, file: &str, event: &DownloadEvent) -> Option<Downloaded> {
        self.event_at(Instant::now(), file, event)
    }

    fn event_at(&mut self, now: Instant, file: &str, event: &DownloadEvent) -> Option<Downloaded> {
        let entry = self.files.entry(file.to_owned()).or_default();
        let finished = match event {
            DownloadEvent::Init(init) => {
                entry.optional = init.optional;
                false
            }
            DownloadEvent::Progress(progress) => {
                entry.downloaded = u64::try_from(progress.downloaded).unwrap_or(0);
                false
            }
            DownloadEvent::Retry(retry) => {
                if !retry.resume {
                    entry.downloaded = 0;
                }
                false
            }
            DownloadEvent::Completed(completed) => {
                if completed.result == DownloadResult::Success {
                    entry.downloaded = u64::try_from(completed.total).unwrap_or(entry.downloaded);
                }
                entry.done = true;
                true
            }
        };
        let bytes = self.bytes();
        self.recent.push_back((now, bytes));
        while self
            .recent
            .front()
            .is_some_and(|&(at, _)| now.duration_since(at) > Self::SPEED_OVER)
        {
            self.recent.pop_front();
        }
        let due = self
            .last_report
            .is_none_or(|last| now.duration_since(last) >= Self::REPORT_EVERY);
        if !finished && !due {
            return None;
        }
        self.last_report = Some(now);
        Some(self.downloaded(now))
    }

    /// Bytes downloaded so far, signatures left out.
    pub(super) fn bytes(&self) -> u64 {
        self.files
            .values()
            .filter(|file| !file.optional)
            .map(|file| file.downloaded)
            .sum()
    }

    /// Bytes still to download.
    pub(super) fn remaining(&self) -> u64 {
        self.total.saturating_sub(self.bytes())
    }

    /// Bytes downloaded of `file`.
    pub(super) fn bytes_of(&self, file: &str) -> u64 {
        self.files.get(file).map_or(0, |file| file.downloaded)
    }

    fn downloaded(&self, now: Instant) -> Downloaded {
        let speed = match (self.recent.front(), self.recent.back()) {
            (Some(&(first, from)), Some(&(_, to))) => {
                let seconds = now.duration_since(first).as_secs_f64();
                if seconds > 0.0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        clippy::cast_precision_loss,
                        reason = "a speed needs no more precision than a float's"
                    )]
                    let speed = (to.saturating_sub(from) as f64 / seconds) as u64;
                    speed
                } else {
                    0
                }
            }
            _ => 0,
        };
        Downloaded {
            bytes: self.bytes(),
            total: self.total.max(self.bytes()),
            files: self
                .files
                .values()
                .filter(|file| file.done && !file.optional)
                .count(),
            total_files: self.total_files,
            speed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Meter;
    use alpm::{
        DownloadEvent, DownloadEventCompleted, DownloadEventInit, DownloadEventProgress,
        DownloadResult,
    };
    use std::time::{Duration, Instant};

    fn progress(downloaded: i64, total: i64) -> DownloadEvent {
        DownloadEvent::Progress(DownloadEventProgress { downloaded, total })
    }

    #[test]
    fn counts_bytes_and_files_without_signatures() {
        let start = Instant::now();
        let mut meter = Meter::new(3000, 2);
        let init = |optional| DownloadEvent::Init(DownloadEventInit { optional });
        meter.event_at(start, "a.pkg.tar.zst", &init(false));
        meter.event_at(start, "a.pkg.tar.zst.sig", &init(true));
        meter.event_at(start, "a.pkg.tar.zst.sig", &progress(500, 500));
        meter.event_at(start, "a.pkg.tar.zst", &progress(1000, 1000));
        let done = meter
            .event_at(
                start + Duration::from_secs(2),
                "a.pkg.tar.zst",
                &DownloadEvent::Completed(DownloadEventCompleted {
                    total: 1000,
                    result: DownloadResult::Success,
                }),
            )
            .expect("a finished file is reported");

        assert_eq!(done.bytes, 1000);
        assert_eq!(done.total, 3000);
        assert_eq!((done.files, done.total_files), (1, 2));
        assert_eq!(done.speed, 500);
        assert_eq!(meter.remaining(), 2000);
    }

    #[test]
    fn progress_is_reported_at_most_every_quarter_second() {
        let start = Instant::now();
        let mut meter = Meter::new(100, 1);
        assert!(meter.event_at(start, "a", &progress(1, 100)).is_some());
        assert!(
            meter
                .event_at(start + Duration::from_millis(100), "a", &progress(2, 100))
                .is_none()
        );
        assert!(
            meter
                .event_at(start + Duration::from_millis(300), "a", &progress(3, 100))
                .is_some()
        );
    }
}
