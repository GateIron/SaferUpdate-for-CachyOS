// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! When this machine was first offered each new series it has yet to
//! install, which no repository or archive says: Arch's archive dates a
//! series from its first upload, which for many is to testing, where few
//! run it.

use crate::atomic;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// How long a series may go unoffered and keep its date, in seconds: the
/// days a mirror may be behind.
const GRACE: i64 = 3 * 86_400;

/// When this machine was first offered each series of the packages whose
/// releases are watched, kept between runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FirstOffered {
    /// By package, then by series, such as `6.33`.
    packages: BTreeMap<String, BTreeMap<String, Offered>>,
}

/// Since when a series has been offered, in seconds since the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Offered {
    since: i64,
    /// When it was first found no longer offered, if it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gone: Option<i64>,
}

impl FirstOffered {
    /// What is kept at `path`, or nothing, with why on standard error, when
    /// it cannot be read. What is missing counts as first offered now, so a
    /// record lost makes everything in it wait afresh, once.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let read = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        };
        read.unwrap_or_else(|error| {
            eprintln!("{}: {error}", path.display());
            Self::default()
        })
    }

    /// Keeps it at `path`.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        atomic::write(path, &json, 0o644)
    }

    /// Brings the record up to `now`, in seconds since the Unix epoch, when
    /// `offers` names each package offered, with its series. A series no
    /// longer offered keeps its date for [`GRACE`], as a mirror that is
    /// behind drops it for a day; one withdrawn for longer waits afresh when
    /// it comes back. A date after now becomes now: a clock set wrong once
    /// must not stretch a wait.
    pub fn update(&mut self, offers: impl IntoIterator<Item = (String, String)>, now: i64) {
        for offered in self.packages.values_mut().flat_map(BTreeMap::values_mut) {
            offered.since = offered.since.min(now);
            offered.gone = Some(offered.gone.map_or(now, |gone| gone.min(now)));
        }
        self.packages.retain(|_, series| {
            series.retain(|_, offered| offered.gone.is_none_or(|gone| now - gone < GRACE));
            !series.is_empty()
        });
        for (package, series) in offers {
            self.packages
                .entry(package)
                .or_default()
                .entry(series)
                .or_insert(Offered {
                    since: now,
                    gone: None,
                })
                .gone = None;
        }
    }

    /// Since when `package` has been offered in `series`, if it has.
    #[must_use]
    pub fn since(&self, package: &str, series: &str) -> Option<i64> {
        let offered = self.packages.get(package)?.get(series)?;
        Some(offered.since)
    }
}

#[cfg(test)]
mod tests {
    use super::FirstOffered;

    fn mesa(series: &str) -> (String, String) {
        ("mesa".to_owned(), series.to_owned())
    }

    /// Since which day Mesa's series 26.1 has been offered, after each of
    /// `offers` in turn: a series, or none, and the day.
    fn since(offers: &[(Option<&str>, i64)]) -> Option<i64> {
        const DAY: i64 = 86_400;
        let mut record = FirstOffered::default();
        for &(series, day) in offers {
            record.update(series.map(mesa), day * DAY);
        }
        record.since("mesa", "26.1").map(|since| since / DAY)
    }

    #[test]
    fn a_series_counts_from_when_it_was_first_offered() {
        assert_eq!(since(&[(Some("26.1"), 1), (Some("26.1"), 50)]), Some(1));
        assert_eq!(since(&[(Some("26.0"), 1), (Some("26.1"), 5)]), Some(5));
    }

    #[test]
    fn a_series_a_mirror_drops_for_a_day_keeps_its_date() {
        assert_eq!(
            since(&[(Some("26.1"), 1), (None, 2), (Some("26.1"), 3)]),
            Some(1)
        );
        assert_eq!(
            since(&[(Some("26.1"), 1), (Some("26.0"), 2), (Some("26.1"), 3)]),
            Some(1)
        );
    }

    #[test]
    fn a_series_withdrawn_for_longer_starts_afresh_when_it_comes_back() {
        assert_eq!(
            since(&[(Some("26.1"), 1), (None, 2), (None, 3), (Some("26.1"), 5)]),
            Some(5)
        );
    }

    #[test]
    fn a_date_after_now_becomes_now() {
        assert_eq!(since(&[(Some("26.1"), 900), (Some("26.1"), 2)]), Some(2));
    }

    #[test]
    fn a_record_reads_back_and_one_cut_short_is_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("first-offered.json");
        let mut record = FirstOffered::default();
        record.update([mesa("26.1")], 1);

        record.save(&path).unwrap();
        assert_eq!(FirstOffered::load(&path), record);

        let written = std::fs::read(&path).unwrap();
        std::fs::write(&path, &written[..written.len() / 2]).unwrap();
        assert_eq!(FirstOffered::load(&path), FirstOffered::default());
    }
}
