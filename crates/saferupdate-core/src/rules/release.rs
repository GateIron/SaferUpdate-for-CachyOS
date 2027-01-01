// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The release rule: a new series of a watched package waits, and so does any
//! new build of one, a little less. Both count from when it reached the
//! repository it comes from: few run a testing repository, where a series may
//! have spent its first weeks.

use super::graph::{Graph, Node};
use super::values::GroupPattern;
use super::{days, pkgver};
use crate::offered::{FirstOffered, Release};
use crate::plan::HoldReason;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReleaseRules {
    pub(super) series_wait_days: u32,
    /// For the system's foundation: [`Self::series_wait_days`] unless given.
    pub(super) foundation_wait_days: Option<u32>,
    pub(super) build_wait_days: u32,
    /// Groups whose members are released together.
    pub(super) groups: Vec<GroupPattern>,
    pub(super) packages: BTreeMap<String, Watched>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Watched {
    /// How many leading parts of its version make a series.
    series: NonZeroUsize,
    #[serde(default)]
    holds: Scope,
    /// Whether it is of the system's foundation, whose series have a wait of
    /// their own.
    #[serde(default)]
    foundation: bool,
}

/// What waits while a watched package does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Scope {
    /// Its release and what is built on it.
    #[default]
    Release,
    Everything,
}

impl ReleaseRules {
    pub(super) fn foundation_wait_days(&self) -> u32 {
        self.foundation_wait_days.unwrap_or(self.series_wait_days)
    }

    pub(super) fn holds_everything(&self, package: &str) -> bool {
        self.packages
            .get(package)
            .is_some_and(|watched| watched.holds == Scope::Everything)
    }

    pub(super) fn is_foundation(&self, package: &str) -> bool {
        self.packages
            .get(package)
            .is_some_and(|watched| watched.foundation)
    }

    /// What the rules say of the package `node` offers, or of one it replaces.
    fn watched(&self, node: &Node<'_>) -> Option<&Watched> {
        node.stands_for().find_map(|name| self.packages.get(name))
    }

    pub(super) fn is_release_group(&self, group: &str) -> bool {
        self.groups.iter().any(|pattern| pattern.matches(group))
    }

    /// The series and the build `graph` offers of each watched package.
    pub(super) fn offered(&self, graph: &Graph<'_>) -> impl Iterator<Item = Release> {
        graph
            .nodes()
            .filter_map(|node| {
                let watched = self.watched(node)?;
                let build = node.release();
                let series = Release {
                    name: counted_as(&build.name, watched.series.get()),
                    ..build.clone()
                };
                Some([series, build])
            })
            .flatten()
    }

    /// Holds each watched package that begins a series, or is a build, that
    /// has not been out long enough. Of two waits for time the later stands.
    pub(super) fn nominate(
        &self,
        graph: &Graph<'_>,
        offered: &FirstOffered,
        now: i64,
        holds: &mut BTreeMap<String, HoldReason>,
    ) {
        for node in graph.nodes() {
            let version = &node.offer().package.version;
            let Some(reason) = self.wait(node, version, offered, now) else {
                continue;
            };
            let ends = reason.waited_out();
            let stands = holds
                .get(node.name())
                .is_some_and(|hold| hold.waited_out().is_none_or(|until| Some(until) >= ends));
            if ends > Some(now) && !stands {
                holds.insert(node.name().to_owned(), reason);
            }
        }
    }

    /// Why `version` of the package `node` offers waits, if it is watched, and
    /// until when, over by now or not. What was never offered here counts as
    /// out since `or_since`.
    pub(super) fn wait(
        &self,
        node: &Node<'_>,
        version: &str,
        first_offered: &FirstOffered,
        or_since: i64,
    ) -> Option<HoldReason> {
        let watched = self.watched(node)?;
        let installed = node.installed_version();
        if installed.is_none() && node.replaces().is_empty() {
            return None;
        }
        let parts = watched.series.get();
        let since = |release: &str| {
            let since = first_offered.since(node.name(), release);
            since.unwrap_or(or_since)
        };
        let build_qualifies = since(version) + days(self.build_wait_days);
        let offered = series(version, parts);
        if installed.is_none_or(|installed| offered != series(installed, parts)) {
            let wait = if watched.foundation {
                self.foundation_wait_days()
            } else {
                self.series_wait_days
            };
            let qualifies = since(&counted_as(version, parts)) + days(wait);
            if qualifies >= build_qualifies {
                return Some(HoldReason::NewSeries {
                    series: offered,
                    qualifies,
                });
            }
        }
        Some(HoldReason::NewBuild {
            qualifies: build_qualifies,
        })
    }
}

/// What a version's wait is recorded under: its series, or an alpha, beta
/// or release candidate by itself, so that the release after it does not
/// count from it; and its epoch, since raising that is how Arch withdraws a
/// series, which counts afresh when it comes back.
fn counted_as(version: &str, parts: usize) -> String {
    let epoch = version.split_once(':').map_or("0", |(epoch, _)| epoch);
    let release = if is_prerelease(version) {
        pkgver(version).0.to_owned()
    } else {
        series(version, parts)
    };
    format!("{epoch}:{release}")
}

/// The first `parts` parts of a version, its epoch and release left out
/// and a `+` read as a dot: `6.8` of `6.8.3-1.1`, `262` of `262.1-1`,
/// `2.44` of `2.44+r95+ga19add984c22-2`, `26.3` of `3:26.3.3-1`.
fn series(version: &str, parts: usize) -> String {
    let (pkgver, _) = pkgver(version);
    let parts: Vec<&str> = pkgver.split(['.', '+']).take(parts).collect();
    parts.join(".")
}

pub(super) fn is_prerelease(version: &str) -> bool {
    let (pkgver, _) = pkgver(version);
    let tag = pkgver.trim_end_matches(|c: char| c.is_ascii_digit());
    ["alpha", "beta", "rc"]
        .iter()
        .any(|marker| tag.ends_with(marker))
}

#[cfg(test)]
mod tests {
    use super::{counted_as, is_prerelease, series};

    #[test]
    fn a_series_is_the_leading_parts_of_the_version() {
        assert_eq!(series("6.8.3-1.1", 2), "6.8");
        assert_eq!(series("262.1-1", 1), "262");
        assert_eq!(series("263-1", 1), "263");
        assert_eq!(series("2.44+r95+ga19add984c22-2", 2), "2.44");
        assert_eq!(series("3:26.3.3-1", 2), "26.3");
        assert_eq!(series("1:26.3.3-1", 2), series("3:26.3.2-3", 2));
        assert_eq!(series("6.33.0-1", 2), "6.33");
    }

    #[test]
    fn a_release_does_not_count_from_its_candidate() {
        assert_eq!(counted_as("6.34.0rc1-1", 2), "0:6.34.0rc1");
        assert_eq!(counted_as("3:6.34.0-1", 2), "3:6.34");
    }

    #[test]
    fn prereleases_are_told_apart() {
        assert!(is_prerelease("6.34.0rc1-1"));
        assert!(is_prerelease("6.9beta-1"));
        assert!(is_prerelease("26.0.0alpha2-1"));
        assert!(!is_prerelease("6.33.0-1"));
        assert!(!is_prerelease("2.44+r95+ga19add984c22-2"));
    }
}
