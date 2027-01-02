// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The boot rule: kernels and the packages it names start the machine, and
//! a new build of one waits until it has been out long enough, with no open
//! report in CachyOS's kernel tracker that it does not boot.

use super::flaws::Fixes;
use super::graph::{Graph, Node};
use super::locks::Locks;
use super::values::{DirectoryUrl, FreshMinutes, GitHubRepository, Phrase};
use super::{days, pkgver};
use crate::offered::{FirstOffered, Release};
use crate::plan::HoldReason;
use crate::sources::{Issue, Tracker, Unavailable};
use serde::Deserialize;
use std::collections::BTreeMap;

pub(super) type TrackerAnswer = Result<Vec<Issue>, Unavailable>;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BootRules {
    pub(super) wait_days: u32,
    /// For a build that builds again a version already waiting, whose wait it
    /// otherwise takes over.
    pub(super) replacement_wait_days: u32,
    /// For a build that fixes a serious security flaw.
    pub(super) urgent_wait_days: u32,
    /// What starts the machine besides the kernels.
    pub(super) packages: Vec<String>,
    pub(super) tracker: TrackerRules,
    pub(super) archive: ArchiveRules,
}

/// Which issues in the tracker count as reports that a build does not boot.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrackerRules {
    pub(super) repository: GitHubRepository,
    pub(super) fresh_minutes: FreshMinutes,
    /// What a title says when a build does not boot.
    pub(super) phrases: Vec<Phrase>,
    /// What a title can say that contains one of those and does not mean it.
    pub(super) excluded_phrases: Vec<Phrase>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArchiveRules {
    pub(super) url: DirectoryUrl,
    /// The repositories whose builds it keeps.
    pub(super) repositories: Vec<String>,
}

impl BootRules {
    /// Whether a package is an installed kernel or one the rules name, or
    /// replaces one.
    pub(super) fn starts_machine(&self, node: &Node<'_>) -> bool {
        node.offer().kernel || node.stands_for().any(|package| self.names(package))
    }

    pub(super) fn names(&self, package: &str) -> bool {
        self.packages.iter().any(|named| named == package)
    }

    /// Whether a new build of a package waits as what starts the machine does:
    /// that itself, and what goes with the modules made for an installed kernel.
    pub(super) fn waits(&self, graph: &Graph<'_>, node: &Node<'_>) -> bool {
        self.starts_machine(node) || graph.is_part(node.name())
    }

    /// The releases of what waits, and of what requires one of them at its
    /// exact version: a build of either that is kept counts its days from when
    /// it was offered.
    pub(super) fn offered(&self, graph: &Graph<'_>) -> impl Iterator<Item = Release> {
        let waiting = graph.nodes().filter(|node| self.waits(graph, node));
        let waiting: Vec<&str> = waiting.map(Node::name).collect();
        graph
            .nodes()
            .filter(move |node| {
                waiting.contains(&node.name())
                    || waiting.iter().any(|other| node.offered().pins(other))
            })
            .map(Node::release)
    }

    /// None when nothing offered waits as what starts the machine does.
    pub(super) fn read_tracker(
        &self,
        graph: &Graph<'_>,
        tracker: &mut dyn Tracker,
    ) -> Option<TrackerAnswer> {
        graph
            .nodes()
            .any(|node| self.waits(graph, node))
            .then(|| tracker.open_issues())
    }

    /// Holds each boot package, and what goes with the modules made for a
    /// kernel, whose build is reported, too new, or, with the tracker
    /// unreadable, could not be checked.
    pub(super) fn nominate(
        &self,
        graph: &Graph<'_>,
        tracker: Option<&TrackerAnswer>,
        offered: &FirstOffered,
        now: i64,
        locks: Locks<'_>,
        holds: &mut BTreeMap<String, HoldReason>,
    ) {
        let Some(tracker) = tracker else {
            return;
        };
        for node in graph.nodes().filter(|node| self.waits(graph, node)) {
            let package = &node.offer().package;
            let since = offered
                .since(&package.name, &package.version)
                .unwrap_or(now);
            let qualifies = self.qualifies(&package.name, &package.version, since, offered);
            let reason = match tracker {
                Ok(issues) => {
                    let reports = self.reports(node, issues, &package.version, package.build_date);
                    let reported = (!reports.is_empty())
                        .then_some(HoldReason::ReportedBootBuild { reports })
                        .filter(|reason| {
                            !locks.are_lifted(&package.name, &package.version, reason)
                        });
                    if let Some(reason) = reported {
                        reason
                    } else if now < qualifies {
                        HoldReason::NewBootBuild { qualifies }
                    } else {
                        continue;
                    }
                }
                Err(_) if now < qualifies => HoldReason::NewBootBuild { qualifies },
                Err(unavailable) => HoldReason::UncheckedBootBuild {
                    readable_from: unavailable.readable_from,
                },
            };
            holds.entry(package.name.clone()).or_insert(reason);
        }
    }

    /// The tracker's numbers for the reports that `version` of the package
    /// `node` offers, built at `built`, does not boot. It is about kernels and
    /// the packages named, and a module's version can be that of a kernel.
    pub(super) fn reports(
        &self,
        node: &Node<'_>,
        issues: &[Issue],
        version: &str,
        built: i64,
    ) -> Vec<u64> {
        if self.starts_machine(node) {
            self.tracker.reports(issues, version, built)
        } else {
            Vec::new()
        }
    }

    /// When the wait of the build `version` of `package`, out since `since`,
    /// ends. One that builds a version again takes over the wait of the
    /// build it replaces, and is out for its own shorter one at least.
    pub(super) fn qualifies(
        &self,
        package: &str,
        version: &str,
        since: i64,
        offered: &FirstOffered,
    ) -> i64 {
        let own = since + days(self.wait_days);
        offered.built_before(package, version).map_or(own, |first| {
            let taken_over = first + days(self.wait_days);
            own.min(taken_over.max(since + days(self.replacement_wait_days)))
        })
    }
}

impl BootRules {
    /// When the wait of `version` of the package `node` offers ends, as
    /// [`Self::qualifies`] says, or sooner if it fixes a serious flaw.
    pub(super) fn ready(
        &self,
        node: &Node<'_>,
        version: &str,
        since: i64,
        offered: &FirstOffered,
        fixes: &Fixes,
    ) -> i64 {
        let qualifies = self.qualifies(node.name(), version, since, offered);
        if fixes.of(node, version).is_some() {
            qualifies.min(since + days(self.urgent_wait_days))
        } else {
            qualifies
        }
    }
}

impl TrackerRules {
    /// The numbers of the issues whose titles say that `version`, built at
    /// `built`, does not boot. A title names a series only for the builds made
    /// when the issue was opened: its reporter could not have seen a later one.
    /// Avoid asking which were out by then: a repository dates a build again
    /// when it is moved, and a report would stop counting.
    ///
    /// Avoid reading "works" or "OK" beside a build as clearing it: no rule
    /// reads every title right ("6.17 boots to a black screen. Revert to 6.16
    /// works"), and a build cleared wrongly can stop a machine starting, where
    /// one held wrongly only waits.
    pub(super) fn reports(&self, issues: &[Issue], version: &str, built: i64) -> Vec<u64> {
        issues
            .iter()
            .filter(|issue| {
                let title = issue.title.to_lowercase();
                names_build(&title, version, built <= issue.opened) && self.says_no_boot(title)
            })
            .map(|issue| issue.number)
            .collect()
    }

    /// Whether a title in lower case has one of the phrases, as words of
    /// their own, outside every excluded phrase.
    fn says_no_boot(&self, mut title: String) -> bool {
        for excluded in &self.excluded_phrases {
            title = title.replace(&**excluded, " ");
        }
        self.phrases.iter().any(|phrase| has_word(&title, phrase))
    }
}

/// Whether `text` has `word` with no part of a word run into either end.
pub(super) fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + word.len()..].chars().next();
        !before.is_some_and(in_word) && !after.is_some_and(in_word)
    })
}

/// Whether a title in lower case names the build `version`: by its pkgver,
/// and if a release follows it, this build's; or by its series, as `7.0.x`,
/// `7.0.*` or `7.0` alone, which names every build of 7.0. Neither may be
/// run into other digits or dots, nor followed by a pre-release tag. Series
/// are left out unless `by_series`.
fn names_build(title: &str, version: &str, by_series: bool) -> bool {
    let (pkgver, pkgrel) = pkgver(version);
    let this_release = |after| pkgrel.is_some_and(|pkgrel| releases(after).any(|r| r == pkgrel));
    let names_pkgver =
        written(title, pkgver).any(|after| !starts_release(after) || this_release(after));
    // A series of one number would find every lone 7 in a title.
    let series = pkgver
        .rsplit_once('.')
        .map(|(series, _)| series)
        .filter(|series| by_series && series.contains('.'));
    let names_series = series.is_some_and(|series| {
        written(title, series).any(|after| {
            let wildcard = after
                .strip_prefix('.')
                .and_then(|rest| rest.strip_prefix(['x', '*']));
            match wildcard {
                Some(rest) => !rest.starts_with(in_word),
                None => !starts_release(after),
            }
        })
    });
    names_pkgver || names_series
}

/// What follows each place where `text` stands in a title as a version of its
/// own: not run into other digits or dots, nor followed by more of a number or
/// a pre-release tag.
fn written<'t>(title: &'t str, text: &'t str) -> impl Iterator<Item = &'t str> + 't {
    title.match_indices(text).filter_map(move |(start, _)| {
        let before = title[..start].chars().next_back();
        let after = &title[start + text.len()..];
        let tagged = after.strip_prefix(['-', '.', '~']).unwrap_or(after);
        (!before.is_some_and(|c| c.is_ascii_digit() || c == '.')
            && !continues_number(after)
            && !is_prerelease_tag(tagged))
        .then_some(after)
    })
}

/// The releases text starts with: `-2`, or a list in shorthand, as
/// `-2/-3`.
fn releases(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text.strip_prefix('-');
    std::iter::from_fn(move || {
        let text = rest.take()?;
        let end = text
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(text.len());
        let (release, after) = text.split_at(end);
        if release.is_empty() || continues_number(after) {
            return None;
        }
        rest = after.strip_prefix("/-");
        Some(release)
    })
}

/// Whether text starts with a release, as `-2`.
fn starts_release(text: &str) -> bool {
    text.strip_prefix('-')
        .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

pub(super) fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether text starts with a pre-release tag, as `rc1` or `beta`, which
/// makes the version before it another one.
fn is_prerelease_tag(text: &str) -> bool {
    let word: String = text.chars().take_while(char::is_ascii_alphabetic).collect();
    matches!(word.as_str(), "rc" | "alpha" | "beta")
}

/// Whether text goes on with more of a version number: a digit, or a dot
/// and a digit. A dot ending a sentence does not.
fn continues_number(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) if c.is_ascii_digit() => true,
        Some('.') => chars.next().is_some_and(|c| c.is_ascii_digit()),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::TrackerRules;
    use crate::rules::Rules;
    use crate::sources::Issue;

    fn tracker() -> TrackerRules {
        Rules::default().boot.tracker
    }

    fn names_build(title: &str, version: &str) -> bool {
        super::names_build(title, version, true)
    }

    fn issue(number: u64, title: &str, opened: i64) -> Issue {
        Issue {
            number,
            title: title.to_owned(),
            opened,
        }
    }

    fn reported(title: &str, version: &str) -> bool {
        tracker().reports(&[issue(1, title, 0)], version, 0) == [1]
    }

    #[test]
    fn a_title_names_a_build_by_its_version() {
        assert!(names_build("Black screen on 7.3.7-2", "7.3.7-2"));
        assert!(names_build("hangs on 7.3.7-cachyos", "7.3.7-2"));
        assert!(names_build("7.4.0-3-cachyos: hang after login", "7.4.0-3"));
        assert!(names_build("linux-cachyos 7.3.7 hangs", "7.3.7-2"));
        assert!(names_build("hangs on 7.3.7.", "7.3.7-2"));
    }

    #[test]
    fn a_title_naming_another_build_does_not_count() {
        assert!(!names_build("Black screen on 7.3.7-1", "7.3.7-2"));
        assert!(!names_build("Black screen on 7.3.70", "7.3.7-2"));
        assert!(!names_build("Black screen on 17.3.7", "7.3.7-2"));
        assert!(!names_build("Black screen on 7.3.7.1", "7.3.7-2"));
        assert!(!names_build("Black screen on 7.3.7-21", "7.3.7-2"));
        assert!(!names_build("Black screen on 6.18.66", "7.3.7-2"));
        assert!(!names_build("black screen on 7.3.7-rc1", "7.3.7-2"));
        assert!(!names_build("black screen on 7.3.7rc1", "7.3.7-2"));
    }

    #[test]
    fn a_title_that_names_the_build_and_says_it_does_not_boot_is_a_report() {
        assert!(reported(
            "[BUG] 7.3.7-2 does not boot on a hybrid laptop",
            "7.3.7-2"
        ));
        assert!(reported("7.4.0-2: black screen on RX 6600 XT", "7.4.0-2"));
        assert!(reported(
            "7.3.9-1-cachyos: kernel panic in the scheduler",
            "7.3.9-1"
        ));
        assert!(reported("Machine won't start after 7.3.7", "7.3.7-2"));
        assert!(reported("7.3.7-2 unbootable", "7.3.7-2"));
        assert!(reported("7.3.7-2 hangs while booting", "7.3.7-2"));
    }

    #[test]
    fn a_title_about_something_else_is_not_a_report() {
        assert!(!reported("7.3.7-2: Wi-Fi drops after resume", "7.3.7-2"));
        assert!(!reported("7.3.7-2 breaks Secure Boot enrolment", "7.3.7-2"));
        assert!(!reported("7.3.7-2: boot-time regression", "7.3.7-2"));
        assert!(!reported("7.3.7-2: wrong boot_order variable", "7.3.7-2"));
        assert!(!reported("7.3.7-2 reboots slowly", "7.3.7-2"));
        assert!(!reported("Does not boot on 7.3.6-1", "7.3.7-2"));
    }

    #[test]
    fn a_release_in_shorthand_names_that_build_too() {
        let title = "linux-cachyos-hardened 7.2.11-2/-3: boot panic";
        assert!(names_build(title, "7.2.11-2"));
        assert!(names_build(title, "7.2.11-3"));
        assert!(!names_build(title, "7.2.11-1"));
        assert!(!names_build(title, "7.2.11-4"));
        assert!(!names_build("hangs on 7.2.11-2/-31", "7.2.11-3"));
    }

    #[test]
    fn a_series_names_every_build_of_it() {
        for version in ["7.0.2-1", "7.0.12-1"] {
            assert!(names_build("black screen on linux-cachyos 7.0.x", version));
            assert!(names_build("black screen on linux-cachyos 7.0.*", version));
            assert!(names_build("kernel 7.0 hangs at boot", version));
            assert!(names_build("[linux-cachyos 7.0] black screen", version));
        }
        assert!(names_build("6.18-lts: black screen at boot", "6.18.38-1"));
    }

    #[test]
    fn a_series_of_another_version_names_nothing() {
        for title in [
            "black screen on 7.1.x",
            "black screen on 17.0.x",
            "black screen on 7.0-2",
            "black screen on 7.0-rc5",
            "black screen on 7.0.rc5-1",
            "black screen on 7.0.xe",
            "ryzen 7 hangs at boot",
        ] {
            assert!(!names_build(title, "7.0.2-1"), "{title}");
        }
    }

    #[test]
    fn a_series_names_only_the_builds_out_when_its_issue_was_opened() {
        let title =
            "[Bug] Kernel 7.2 series (7.2.2-1) causes boot failure / crash on ASUS TUF / laptops";
        let opened = 1_000;
        let issues = [issue(1010, title, opened)];
        let tracker = tracker();

        assert_eq!(tracker.reports(&issues, "7.2.0-1", opened - 1), [1010]);
        assert_eq!(tracker.reports(&issues, "7.2.1-1", opened), [1010]);
        assert_eq!(tracker.reports(&issues, "7.2.2-1", opened + 1), [1010]);
        assert_eq!(
            tracker.reports(&issues, "7.2.5-1", opened + 1),
            Vec::<u64>::new()
        );
    }

    #[test]
    fn a_build_named_beside_works_or_ok_is_still_reported() {
        for (title, version) in [
            (
                "6.17 boots to black screen. Revert to 6.16 Works",
                "6.16.3-1",
            ),
            (
                "[BUG] 7.1.3/7.1.4 + nvidia-open 610.43.03: plymouthd hangs on quit, holds DRM \
                 master -> kwin_wayland 'Device or resource busy' black screen; separate hard \
                 freezes ~7s into boot. LTS 6.18.38 unaffected (RTX 5070 Ti)",
                "6.18.38-1",
            ),
            (
                "[BUG] [Regression] ASUS ProArt PX13 (ACP70): boot-time snd_pci_ps unbind oopses \
                 in release_resource (snd_acp63_remove) and hangs boot on 7.3.6 (7.3.5 OK)",
                "7.3.5-2",
            ),
            (
                "[BUG] linux-cachyos 7.3.0-4: black screen on RX 6750 XT (Navi 22) over \
                 DisplayPort, KWin sees no outputs; LTS 6.18.55 works",
                "6.18.55-2",
            ),
            (
                "[BUG] linux-cachyos 7.2.0/7.2.2: amdgpu DC REG_WAIT timeout \
                 (optc314_disable_crtc) causes black screen / greeter crash on Radeon 780M \
                 (HawkPoint); LTS and 7.1.8 work",
                "7.1.8-1",
            ),
            ("7.3.6-1 hangs at boot; fixed in 7.3.7-2", "7.3.7-2"),
            (
                "[BUG] AMD laptop black screen on linux-cachyos 7.0.x; Arch vanilla 7.0.2 boots \
                 fine",
                "7.0.2-1",
            ),
        ] {
            assert!(reported(title, version), "{title}");
        }
    }
}
