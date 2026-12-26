// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The release rule: a new series of a watched package waits until it has
//! been out a while, and so does any new build of one, a little less.
//!
//! A series counts as out from when this machine was first offered it, if
//! that is later: the wait is for what others run into, and few run Arch's
//! testing repositories, where a series may have spent its first weeks. A
//! build counts from its own date alone. Avoid having it wait from when it
//! was offered too: a machine that is on once a week could be offered
//! another build each time and never install one, where a series keeps its
//! date through every build of it.

use super::graph::{Graph, Node};
use super::values::{DirectoryUrl, GroupPattern};
use super::{days, pkgver};
use crate::offered::FirstOffered;
use crate::plan::HoldReason;
use crate::sources::History;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReleaseRules {
    /// Days a series is out, and offered to this machine, before it may
    /// install.
    pub(super) series_wait_days: u32,
    /// Days from a build's date before it may install.
    pub(super) build_wait_days: u32,
    /// The address of Arch's archive of packages.
    pub(super) history: DirectoryUrl,
    /// Groups whose members are released together.
    pub(super) groups: Vec<GroupPattern>,
    pub(super) packages: BTreeMap<String, Watched>,
}

/// A package whose releases are watched.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Watched {
    /// How many leading parts of its version make a series.
    series: NonZeroUsize,
    #[serde(default)]
    holds: Scope,
}

/// What waits while a watched package does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Scope {
    /// Its release and what is built on it.
    #[default]
    Release,
    /// The whole update.
    Everything,
}

impl ReleaseRules {
    /// Whether the whole update waits while `package` does.
    pub(super) fn holds_everything(&self, package: &str) -> bool {
        self.packages
            .get(package)
            .is_some_and(|watched| watched.holds == Scope::Everything)
    }

    /// Whether the members of `group` are released together.
    pub(super) fn is_release_group(&self, group: &str) -> bool {
        self.groups.iter().any(|pattern| pattern.matches(group))
    }

    /// Notes in `offered` which series each watched package is offered in
    /// `now`.
    pub(super) fn note_offers(&self, graph: &Graph<'_>, offered: &mut FirstOffered, now: i64) {
        let offers = graph.nodes().filter_map(|node| {
            let watched = self.packages.get(node.name())?;
            let series = series(&node.offer().package.version, watched.series.get());
            Some((node.name().to_owned(), series))
        });
        offered.update(offers, now);
    }

    /// Holds each watched package that begins a series, or is a build, that
    /// has not been out long enough.
    pub(super) fn nominate(
        &self,
        graph: &Graph<'_>,
        history: &mut dyn History,
        offered: &FirstOffered,
        now: i64,
        holds: &mut BTreeMap<String, HoldReason>,
    ) {
        for node in graph.nodes() {
            if let Some(reason) = self.hold(node, history, offered, now) {
                holds.entry(node.name().to_owned()).or_insert(reason);
            }
        }
    }

    fn hold(
        &self,
        node: &Node<'_>,
        history: &mut dyn History,
        first_offered: &FirstOffered,
        now: i64,
    ) -> Option<HoldReason> {
        let watched = self.packages.get(node.name())?;
        let installed = node.installed_version()?;
        let package = &node.offer().package;
        let parts = watched.series.get();
        let build_qualifies = package.build_date + days(self.build_wait_days);
        let offered = series(&package.version, parts);
        if offered != series(installed, parts) {
            let first_seen =
                first_seen(history, node.name(), &offered, parts).unwrap_or(package.build_date);
            let since = first_offered.since(node.name(), &offered).unwrap_or(now);
            let qualifies = first_seen.max(since) + days(self.series_wait_days);
            if now < qualifies && qualifies >= build_qualifies {
                return Some(HoldReason::NewSeries {
                    series: offered,
                    qualifies,
                });
            }
        }
        (now < build_qualifies).then_some(HoldReason::NewBuild {
            qualifies: build_qualifies,
        })
    }
}

/// When Arch first published a version of `package` in `series`, leaving
/// out alpha, beta and release-candidate versions, and builds of a lower
/// epoch than its newest: raising the epoch is how Arch withdraws a series
/// it published too early. None when Arch has none, or its archive cannot be
/// read.
fn first_seen(history: &mut dyn History, package: &str, wanted: &str, parts: usize) -> Option<i64> {
    let mut published = history.published(package).ok()?;
    published.retain(|published| {
        !is_prerelease(&published.version) && series(&published.version, parts) == wanted
    });
    let newest = published
        .iter()
        .map(|published| epoch(&published.version))
        .max()?;
    published
        .iter()
        .filter(|published| epoch(&published.version) == newest)
        .map(|published| published.date)
        .min()
}

/// A version's epoch, zero when it states none.
fn epoch(version: &str) -> u32 {
    version
        .split_once(':')
        .and_then(|(epoch, _)| epoch.parse().ok())
        .unwrap_or_default()
}

/// The first `parts` parts of a version, its epoch and release left out
/// and a `+` read as a dot: `6.8` of `6.8.3-1.1`, `262` of `262.1-1`,
/// `2.44` of `2.44+r95+ga19add984c22-2`, `26.3` of `3:26.3.3-1`.
fn series(version: &str, parts: usize) -> String {
    let (pkgver, _) = pkgver(version);
    let parts: Vec<&str> = pkgver.split(['.', '+']).take(parts).collect();
    parts.join(".")
}

/// Whether a version is an alpha, beta or release candidate.
fn is_prerelease(version: &str) -> bool {
    let (pkgver, _) = pkgver(version);
    let tag = pkgver.trim_end_matches(|c: char| c.is_ascii_digit());
    ["alpha", "beta", "rc"]
        .iter()
        .any(|marker| tag.ends_with(marker))
}

#[cfg(test)]
mod tests {
    use super::{first_seen, is_prerelease, series};
    use crate::sources::{History, Published, Unavailable};
    use crate::web::published_in;

    /// A package's directory in Arch's archive.
    struct Directory(&'static str);

    impl History for Directory {
        fn published(&mut self, package: &str) -> Result<Vec<Published>, Unavailable> {
            Ok(published_in(self.0, package))
        }
    }

    #[test]
    fn a_series_is_dated_from_its_first_build_however_it_is_compressed() {
        let mut history = Directory(
            "<a href=\"mesa-19.2.0-1-x86_64.pkg.tar.xz\">mesa-19.2.0-1-x86_64.pkg.tar.xz</a> \
             01-Jan-1970 01:00     20M\n\
             <a href=\"mesa-19.2.1-1-x86_64.pkg.tar.zst\">mesa-19.2.1-1-x86_64.pkg.tar.zst</a> \
             02-Jan-1970 00:00     20M",
        );

        assert_eq!(first_seen(&mut history, "mesa", "19.2", 2), Some(3_600));
    }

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
    fn prereleases_are_told_apart() {
        assert!(is_prerelease("6.34.0rc1-1"));
        assert!(is_prerelease("6.9beta-1"));
        assert!(is_prerelease("26.0.0alpha2-1"));
        assert!(!is_prerelease("6.33.0-1"));
        assert!(!is_prerelease("2.44+r95+ga19add984c22-2"));
    }
}
