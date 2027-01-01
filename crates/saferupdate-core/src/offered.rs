// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Since when each release that may have to wait has been out: a series of a
//! package whose releases are watched, or a build of one that starts the
//! machine. A repository's database dates only the build it has now, so a
//! series keeps the date of its first build seen here through every later
//! one, and a build keeps its own once it is only in the archive.

use crate::atomic;
use alpm::vercmp;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// How long a series may go unoffered and keep its date, in seconds: the
/// days a mirror may be behind.
const GRACE: i64 = 3 * 86_400;

/// How long a build keeps its date once another replaces it, in seconds:
/// longer than the archive keeps most builds. One that comes back is the
/// same build, where a series that does was withdrawn.
const BUILD_KEPT: i64 = 60 * 86_400;

/// How far ahead of the clock a date can be for the clock to be what is
/// wrong, in seconds.
const CLOCK_BEHIND: i64 = 30 * 86_400;

/// A release offered now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// The package.
    pub package: String,
    /// The series, such as `0:6.33`, or a build by its full version, which
    /// alone has a hyphen.
    pub name: String,
    /// When the build offered was built, in seconds since the Unix epoch.
    pub built: i64,
    /// When the build offered reached its repository, in seconds since the
    /// Unix epoch, if the repository says.
    pub published: Option<i64>,
}

/// Since when each release has been out, kept between runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FirstOffered {
    /// By package, then by the release's name.
    packages: BTreeMap<String, BTreeMap<String, Offered>>,
}

/// Since when a release has been offered, in seconds since the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Offered {
    since: i64,
    /// When it was first found no longer offered, if it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gone: Option<i64>,
}

impl FirstOffered {
    /// What is kept at `path`. When that cannot be read, which goes to
    /// standard error, nothing: what is missing is dated from the build
    /// offered now.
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
    /// the repositories offer `releases`. Each keeps the earliest date known
    /// for it; one whose repository gives no date, or one more than
    /// [`CLOCK_BEHIND`] ahead, counts from now. A series no longer offered
    /// keeps its date for [`GRACE`], and a build for [`BUILD_KEPT`].
    pub fn update(&mut self, releases: impl IntoIterator<Item = Release>, now: i64) {
        for offered in self.packages.values_mut().flat_map(BTreeMap::values_mut) {
            offered.gone = Some(offered.gone.map_or(now, |gone| gone.min(now)));
        }
        self.packages.retain(|_, releases| {
            releases.retain(|name, offered| {
                let kept = if name.contains('-') {
                    BUILD_KEPT
                } else {
                    GRACE
                };
                offered.gone.is_none_or(|gone| now - gone < kept)
            });
            !releases.is_empty()
        });
        for release in releases {
            let since = release
                .published
                .filter(|&date| date <= now.saturating_add(CLOCK_BEHIND))
                .unwrap_or(now);
            let kept = self.packages.entry(release.package).or_default();
            if let Some(offered) = kept.get_mut(&release.name) {
                offered.gone = None;
            }
            // The clock is behind, as after a flat battery: a date from it
            // would end the wait early once it is put right.
            if now < since || now < release.built {
                continue;
            }
            let offered = kept
                .entry(release.name)
                .or_insert(Offered { since, gone: None });
            offered.since = offered.since.min(since);
        }
        self.packages.retain(|_, releases| !releases.is_empty());
    }

    /// Since when the release `name` of `package` has been out, if it was
    /// offered here.
    #[must_use]
    pub fn since(&self, package: &str, name: &str) -> Option<i64> {
        let offered = self.packages.get(package)?.get(name)?;
        Some(offered.since)
    }

    /// The builds of `package` offered here that build the version of `build`
    /// again.
    pub fn built_again(&self, package: &str, build: &str) -> impl Iterator<Item = &str> {
        let offered = self
            .packages
            .get(package)
            .into_iter()
            .flat_map(BTreeMap::keys);
        offered
            .map(String::as_str)
            .filter(move |name| replaces(name, build))
    }

    /// Since when the version of `package` that `build` builds again has
    /// been out: its first build offered here, of a lower pkgrel.
    #[must_use]
    pub fn built_before(&self, package: &str, build: &str) -> Option<i64> {
        self.packages
            .get(package)?
            .iter()
            .filter(|(name, _)| replaces(build, name))
            .map(|(_, offered)| offered.since)
            .min()
    }
}

/// Whether the build `new` is of the same version as the build `old`, of a
/// higher pkgrel.
#[must_use]
pub fn replaces(new: &str, old: &str) -> bool {
    match (new.rsplit_once('-'), old.rsplit_once('-')) {
        (Some((new_version, _)), Some((old_version, _))) => {
            new_version == old_version && vercmp(new, old) == Ordering::Greater
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{FirstOffered, Release, replaces};

    const DAY: i64 = 86_400;

    fn mesa(name: &str, published: Option<i64>) -> Release {
        Release {
            package: "mesa".to_owned(),
            name: name.to_owned(),
            built: 0,
            published: published.map(|day| day * DAY),
        }
    }

    /// Since which day the release `name` has been out, after each of
    /// `offers`: a release, or none, the day its repository gives for it, and
    /// the day it was offered here.
    fn since(name: &str, offers: &[(Option<&str>, Option<i64>, i64)]) -> Option<i64> {
        let mut record = FirstOffered::default();
        for &(offered, published, day) in offers {
            record.update(offered.map(|name| mesa(name, published)), day * DAY);
        }
        record.since("mesa", name).map(|since| since / DAY)
    }

    /// Noticed on the 9th, and rebuilt on the 12th.
    #[test]
    fn a_series_counts_from_when_its_first_build_seen_was_published() {
        let series = Some("26.1");

        assert_eq!(
            since("26.1", &[(series, Some(4), 9), (series, Some(12), 13)]),
            Some(4)
        );
    }

    #[test]
    fn a_series_with_no_date_counts_from_when_it_was_noticed() {
        let series = Some("26.1");

        assert_eq!(
            since("26.1", &[(series, None, 9), (series, None, 13)]),
            Some(9)
        );
        // The date is found later, as when the database could be read again.
        assert_eq!(
            since("26.1", &[(series, None, 9), (series, Some(4), 13)]),
            Some(4)
        );
    }

    #[test]
    fn a_series_a_mirror_drops_for_a_day_keeps_its_date() {
        for between in [None, Some("26.0")] {
            assert_eq!(
                since(
                    "26.1",
                    &[
                        (Some("26.1"), Some(1), 1),
                        (between, Some(1), 2),
                        (Some("26.1"), Some(3), 3)
                    ]
                ),
                Some(1)
            );
        }
    }

    #[test]
    fn a_series_withdrawn_for_longer_starts_afresh_when_it_comes_back() {
        assert_eq!(
            since(
                "26.1",
                &[
                    (Some("26.1"), Some(1), 1),
                    (None, None, 2),
                    (None, None, 3),
                    (Some("26.1"), Some(5), 5)
                ]
            ),
            Some(5)
        );
    }

    #[test]
    fn a_build_keeps_its_date_while_the_archive_has_it() {
        let replaced = |day| {
            since(
                "7.4.0-5",
                &[
                    (Some("7.4.0-5"), Some(1), 1),
                    (Some("7.4.0-6"), Some(2), 2),
                    (Some("7.4.0-6"), Some(2), day),
                ],
            )
        };

        assert_eq!(replaced(40), Some(1));
        assert_eq!(replaced(62), None);
    }

    #[test]
    fn a_version_built_again_counts_from_its_first_build() {
        let mut record = FirstOffered::default();
        for (build, day) in [("7.4.0-1", 1), ("7.4.0-2", 5), ("7.4.0-10", 9)] {
            record.update([mesa(build, Some(day))], day * DAY);
        }

        assert_eq!(record.built_before("mesa", "7.4.0-10"), Some(DAY));
        assert_eq!(record.built_before("mesa", "7.4.0-1"), None);
        assert_eq!(record.built_before("mesa", "1:7.4.0-10"), None);
        assert_eq!(record.built_before("mesa", "7.4.1-2"), None);
        assert!(replaces("7.4.0-10", "7.4.0-9"));
        assert!(!replaces("7.4.0-9", "7.4.0-9"));
    }

    #[test]
    fn a_date_still_to_come_counts_from_when_it_was_noticed() {
        for ahead in [4_000, i64::MAX / DAY] {
            assert_eq!(
                since(
                    "26.1",
                    &[
                        (Some("26.1"), Some(ahead), 9),
                        (Some("26.1"), Some(ahead), 10)
                    ]
                ),
                Some(9)
            );
        }
    }

    #[test]
    fn a_clock_behind_the_build_dates_nothing() {
        let built = |published: Option<i64>| Release {
            built: 100 * DAY,
            ..mesa("26.1", published)
        };
        let mut record = FirstOffered::default();

        record.update([built(None)], 3 * DAY);
        assert_eq!(record.since("mesa", "26.1"), None);

        record.update([built(Some(109))], 101 * DAY);
        assert_eq!(record.since("mesa", "26.1"), None);

        record.update([built(Some(102))], 110 * DAY);
        record.update([built(Some(102))], 3 * DAY);
        record.update([built(Some(102))], 111 * DAY);
        assert_eq!(record.since("mesa", "26.1"), Some(102 * DAY));
    }

    #[test]
    fn a_date_noticed_by_a_clock_running_ahead_is_put_right() {
        assert_eq!(
            since(
                "26.1",
                &[(Some("26.1"), None, 900), (Some("26.1"), None, 2)]
            ),
            Some(2)
        );
    }

    #[test]
    fn a_record_reads_back_and_one_cut_short_is_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("first-offered.json");
        let mut record = FirstOffered::default();
        record.update([mesa("26.1", Some(1))], DAY);

        record.save(&path).unwrap();
        assert_eq!(FirstOffered::load(&path), record);

        let written = std::fs::read(&path).unwrap();
        std::fs::write(&path, &written[..written.len() / 2]).unwrap();
        assert_eq!(FirstOffered::load(&path), FirstOffered::default());
    }
}
