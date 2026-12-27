// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! How fast downloads run here, and the test of the mirrors.
//!
//! pacman moves to the next mirror only when a transfer stalls, never when
//! it is merely slow, and a mirror ranked first can crawl for months. So a
//! download slower than good enough for this connection stops, the mirrors
//! are tested, and a clearly faster one is moved first for the rest of it
//! and for the runs after. Good enough is learned from the best speeds of
//! past downloads.

use crate::atomic;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{fs, io};

/// The best speeds of recent downloads, kept between runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedHistory {
    /// Bytes a second, oldest first.
    best: Vec<u64>,
}

impl SpeedHistory {
    /// How many speeds are kept.
    const KEPT: usize = 10;
    /// Until this many are known, good enough is [`Self::FLOOR`].
    const KNOWN_FROM: usize = 3;
    /// Good enough while too few speeds are known: 500 KiB/s.
    const FLOOR: u64 = 500 * 1024;
    /// Good enough is this share of the median, in percent.
    const SHARE: u64 = 80;

    /// The history kept in `path`, or none when there is none yet or it
    /// cannot be read: it is relearned.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Keeps the history in `path`.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        atomic::write(path, &json, 0o644)
    }

    /// Adds the best speed a download or a test reached.
    pub fn record(&mut self, speed: u64) {
        if speed == 0 {
            return;
        }
        self.best.push(speed);
        let excess = self.best.len().saturating_sub(Self::KEPT);
        self.best.drain(..excess);
    }

    /// The slowest speed that is good enough for this connection, in bytes
    /// a second: 80% of the median of the best speeds kept.
    #[must_use]
    pub fn good_enough(&self) -> u64 {
        if self.best.len() < Self::KNOWN_FROM {
            return Self::FLOOR;
        }
        let mut sorted = self.best.clone();
        sorted.sort_unstable();
        let middle = sorted.len() / 2;
        let median = if sorted.len().is_multiple_of(2) {
            u64::midpoint(sorted[middle - 1], sorted[middle])
        } else {
            sorted[middle]
        };
        median * Self::SHARE / 100
    }
}

/// Where the history is kept in SaferUpdate's state directory.
pub(super) fn history_path(state_dir: &Path) -> PathBuf {
    state_dir.join("download-speeds.json")
}

/// The mirrors a test found clearly faster, by host, kept between runs so
/// that the next starts on them: at most one from each mirror list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Preferred {
    hosts: Vec<String>,
}

impl Preferred {
    /// The mirrors kept in `state_dir`, or none.
    pub(super) fn load(state_dir: &Path) -> Self {
        fs::read(Self::path(state_dir))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(&self, state_dir: &Path) -> io::Result<()> {
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        atomic::write(&Self::path(state_dir), &json, 0o644)
    }

    /// Forgets them, as a new ranking of the mirror lists supersedes them.
    pub(super) fn forget(state_dir: &Path) -> io::Result<()> {
        match fs::remove_file(Self::path(state_dir)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    fn path(state_dir: &Path) -> PathBuf {
        state_dir.join("mirrors.json")
    }

    /// Prefers the mirror at `chosen` in `servers` over any other in them.
    pub(super) fn choose(&mut self, servers: &[String], chosen: usize) {
        let Some(chosen) = servers.get(chosen) else {
            return;
        };
        self.hosts
            .retain(|kept| !servers.iter().any(|server| host(server) == kept));
        self.hosts.push(host(chosen).to_owned());
    }

    /// Where in `servers` the mirror preferred among them is, if one is.
    pub(super) fn among(&self, servers: &[String]) -> Option<usize> {
        servers
            .iter()
            .position(|server| self.hosts.iter().any(|kept| host(server) == kept))
    }
}

/// Judges a download's speed from samples of its bytes, taken every
/// [`Pace::SAMPLE`].
#[derive(Debug)]
pub(super) struct Pace {
    good_enough: u64,
    last: Option<(Instant, u64)>,
    slow_running: Duration,
    slow_in_all: Duration,
    best: u64,
}

impl Pace {
    /// How often the download is sampled.
    pub(super) const SAMPLE: Duration = Duration::from_secs(30);
    /// Slow this long in a row, it is slow.
    const SLOW_RUNNING: Duration = Duration::from_secs(120);
    /// Slow this long in all, it is slow.
    const SLOW_IN_ALL: Duration = Duration::from_secs(270);
    /// Unless what is left would take less than this at its speed.
    const NEARLY_DONE: Duration = Duration::from_secs(60);
    /// Only a download this big says how fast the connection is: 20 MB.
    pub(super) const TELLING: u64 = 20_000_000;

    pub(super) fn new(good_enough: u64) -> Self {
        Self {
            good_enough,
            last: None,
            slow_running: Duration::ZERO,
            slow_in_all: Duration::ZERO,
            best: 0,
        }
    }

    /// Takes a sample of `bytes` downloaded at `now`, with `remaining`
    /// still to go, and says whether the download is too slow to go on.
    pub(super) fn sample(&mut self, now: Instant, bytes: u64, remaining: u64) -> bool {
        let Some((then, before)) = self.last.replace((now, bytes)) else {
            return false;
        };
        let interval = now.duration_since(then);
        if interval.is_zero() {
            return false;
        }
        let speed = per_second(bytes.saturating_sub(before), interval);
        self.best = self.best.max(speed);
        if speed >= self.good_enough {
            self.slow_running = Duration::ZERO;
            return false;
        }
        self.slow_running += interval;
        self.slow_in_all += interval;
        let nearly_done = remaining <= speed.saturating_mul(Self::NEARLY_DONE.as_secs());
        !nearly_done
            && (self.slow_running >= Self::SLOW_RUNNING || self.slow_in_all >= Self::SLOW_IN_ALL)
    }

    /// The best speed sampled.
    pub(super) fn best(&self) -> u64 {
        self.best
    }
}

/// Bytes a second, for `bytes` in `time`.
pub(super) fn per_second(bytes: u64, time: Duration) -> u64 {
    let millis = time.as_millis().max(1);
    u64::try_from(u128::from(bytes) * 1000 / millis).unwrap_or(u64::MAX)
}

/// A package a test can fetch: its file and its bytes to download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) file: String,
    pub(super) size: u64,
}

/// How the mirrors are tested: the first, the next two, then the first
/// again, so that a burst of someone else's traffic counts against it once.
pub(super) const ORDER: [usize; 4] = [0, 1, 2, 0];

/// The longest one test runs.
pub(super) const TEST_LIMIT: Duration = Duration::from_secs(30);

/// The packages to test with, one a test: those big enough to measure, 2 MB
/// or more, nearest to taking 5 seconds at good enough, so that nothing
/// fetched is thrown away and no test runs long. None unless there is one
/// for every test: fewer could not test the first mirror twice.
pub(super) fn test_packages(mut candidates: Vec<Candidate>, good_enough: u64) -> Vec<Candidate> {
    const SMALLEST: u64 = 2_000_000;
    let aim = good_enough.saturating_mul(5);
    candidates.retain(|candidate| candidate.size >= SMALLEST);
    candidates.sort_by_key(|candidate| (candidate.size.abs_diff(aim), candidate.file.clone()));
    if candidates.len() < ORDER.len() {
        return Vec::new();
    }
    candidates.truncate(ORDER.len());
    candidates
}

/// The mirror to move first, by its place in the list: one at least twice
/// as fast as the first at its better.
pub(super) fn faster(tests: &[(usize, u64)]) -> Option<usize> {
    let first = tests
        .iter()
        .filter(|&&(mirror, _)| mirror == 0)
        .map(|&(_, speed)| speed)
        .max()
        .unwrap_or(0);
    tests
        .iter()
        .filter(|&&(mirror, speed)| mirror != 0 && speed >= first.saturating_mul(2) && speed > 0)
        .max_by_key(|&&(_, speed)| speed)
        .map(|&(mirror, _)| mirror)
}

/// A server's scheme and host, which the repositories one mirror list
/// serves share.
pub(super) fn host(server: &str) -> &str {
    let after_scheme = server.find("://").map_or(0, |at| at + 3);
    server[after_scheme..]
        .find('/')
        .map_or(server, |at| &server[..after_scheme + at])
}

#[cfg(test)]
mod tests {
    use super::{Candidate, Pace, Preferred, SpeedHistory, faster, host, test_packages};
    use std::time::{Duration, Instant};

    const MB: u64 = 1_000_000;

    #[test]
    fn good_enough_is_a_floor_until_three_speeds_are_known() {
        let mut history = SpeedHistory::default();
        history.record(10 * MB);
        history.record(10 * MB);
        assert_eq!(history.good_enough(), 500 * 1024);
        history.record(20 * MB);
        assert_eq!(history.good_enough(), 8 * MB);
    }

    #[test]
    fn only_the_last_ten_speeds_count() {
        let mut history = SpeedHistory::default();
        for _ in 0..10 {
            history.record(MB);
        }
        for _ in 0..6 {
            history.record(10 * MB);
        }
        assert_eq!(history.good_enough(), 8 * MB);
    }

    #[test]
    fn the_history_survives_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("speeds.json");
        let mut history = SpeedHistory::default();
        history.record(3 * MB);
        history.save(&path).unwrap();
        assert_eq!(SpeedHistory::load(&path), history);
        assert_eq!(
            SpeedHistory::load(&dir.path().join("none")),
            SpeedHistory::default()
        );
    }

    fn servers(hosts: &[&str]) -> Vec<String> {
        hosts
            .iter()
            .map(|host| format!("https://{host}/repo/os/x86_64"))
            .collect()
    }

    #[test]
    fn a_preferred_mirror_replaces_the_one_before_from_its_list() {
        let arch = servers(&["a1", "a2", "a3"]);
        let cachy = servers(&["c1", "c2"]);
        let mut preferred = Preferred::default();

        preferred.choose(&arch, 1);
        preferred.choose(&cachy, 1);
        preferred.choose(&arch, 2);

        assert_eq!(preferred.among(&arch), Some(2));
        assert_eq!(preferred.among(&cachy), Some(1));
        assert_eq!(preferred.among(&servers(&["x1", "x2"])), None);
    }

    #[test]
    fn preferred_mirrors_survive_a_save_until_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let mut preferred = Preferred::default();
        preferred.choose(&servers(&["a1", "a2"]), 1);
        preferred.save(dir.path()).unwrap();
        assert_eq!(Preferred::load(dir.path()), preferred);

        Preferred::forget(dir.path()).unwrap();
        Preferred::forget(dir.path()).unwrap();
        assert_eq!(Preferred::load(dir.path()), Preferred::default());
    }

    #[test]
    fn slow_for_two_minutes_running_is_slow() {
        let start = Instant::now();
        let mut pace = Pace::new(MB);
        let sample = |pace: &mut Pace, secs: u64, bytes: u64| {
            pace.sample(start + Duration::from_secs(secs), bytes, 1000 * MB)
        };
        assert!(!sample(&mut pace, 0, 0));
        assert!(!sample(&mut pace, 30, 3 * MB));
        assert!(!sample(&mut pace, 60, 6 * MB));
        assert!(!sample(&mut pace, 90, 9 * MB));
        assert!(sample(&mut pace, 120, 12 * MB));
        assert_eq!(pace.best(), 100_000);
    }

    #[test]
    fn a_fast_spell_restarts_the_run_but_not_the_total() {
        let start = Instant::now();
        let mut pace = Pace::new(MB);
        let mut bytes = 0;
        let mut slow = Vec::new();
        for (step, fast) in [
            false, false, false, true, false, false, false, false, true, false,
        ]
        .into_iter()
        .enumerate()
        {
            bytes += if fast { 60 * MB } else { MB };
            let at = start + Duration::from_secs(30 * (step as u64 + 1));
            if step == 0 {
                pace.sample(start, 0, 1000 * MB);
            }
            slow.push(pace.sample(at, bytes, 1000 * MB));
        }
        // 90 s slow, fast, 120 s slow: the run is slow at its fourth sample.
        assert_eq!(slow.iter().position(|&slow| slow), Some(7));
    }

    #[test]
    fn a_download_nearly_done_is_left_to_finish() {
        let start = Instant::now();
        let mut pace = Pace::new(MB);
        pace.sample(start, 0, MB);
        for step in 1..=10 {
            assert!(!pace.sample(start + Duration::from_secs(30 * step), step * MB, MB));
        }
        // A minute's worth left at its speed, 100 kB/s, is nearly done.
        let mut pace = Pace::new(MB);
        pace.sample(start, 0, 0);
        for step in 1..=10 {
            let bytes = step * 3 * MB;
            assert!(!pace.sample(start + Duration::from_secs(30 * step), bytes, 6 * MB));
        }
    }

    #[test]
    fn tests_use_packages_big_enough_nearest_five_seconds() {
        let candidate = |file: &str, size| Candidate {
            file: file.to_owned(),
            size,
        };
        let chosen = test_packages(
            vec![
                candidate("tiny", MB),
                candidate("a", 3 * MB),
                candidate("b", 5 * MB),
                candidate("c", 50 * MB),
                candidate("d", 6 * MB),
                candidate("e", 9 * MB),
            ],
            MB,
        );
        let files: Vec<&str> = chosen.iter().map(|c| c.file.as_str()).collect();
        assert_eq!(files, ["b", "d", "a", "e"]);
        let too_few = vec![
            candidate("a", 3 * MB),
            candidate("b", 5 * MB),
            candidate("tiny", MB),
        ];
        assert_eq!(
            test_packages(too_few, MB),
            [],
            "three cannot test four times"
        );
    }

    #[test]
    fn a_mirror_moves_first_only_when_twice_as_fast() {
        assert_eq!(faster(&[(0, 10), (1, 19), (2, 15), (0, 4)]), None);
        assert_eq!(faster(&[(0, 10), (1, 20), (2, 25), (0, 4)]), Some(2));
        assert_eq!(faster(&[(0, 0), (1, 0), (2, 0), (0, 0)]), None);
    }

    #[test]
    fn a_server_s_host_is_its_scheme_and_authority() {
        assert_eq!(
            host("https://mirror.example/cachyos/repo/x86_64_v3/cachyos-v3"),
            "https://mirror.example"
        );
        assert_eq!(host("file:///srv/repo"), "file://");
        assert_eq!(host("mirror.example"), "mirror.example");
    }
}
