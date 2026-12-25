// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The boot rule: kernels and the packages it names start the machine, and
//! a new build of one waits until it has been out long enough, with no open
//! report in CachyOS's kernel tracker that it does not boot.

use super::graph::{Graph, Node};
use super::values::{DirectoryUrl, FreshMinutes, GitHubRepository, Phrase};
use super::{days, pkgver};
use crate::plan::HoldReason;
use crate::sources::{Issue, Tracker, Unavailable};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ops::Range;

/// What the tracker said, when a boot package was offered and it was asked.
pub(super) type TrackerAnswer = Result<Vec<Issue>, Unavailable>;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BootRules {
    /// Days from a build's date before it may install.
    pub(super) wait_days: u32,
    /// What starts the machine besides the kernels.
    pub(super) packages: Vec<String>,
    pub(super) tracker: TrackerRules,
    pub(super) archive: ArchiveRules,
}

/// Which issues in the tracker count as reports that a build does not boot.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrackerRules {
    /// The tracker on GitHub.
    pub(super) repository: GitHubRepository,
    /// How long its answer is used again without asking it.
    pub(super) fresh_minutes: FreshMinutes,
    /// What a title says when a build does not boot.
    pub(super) phrases: Vec<Phrase>,
    /// What a title can say that contains one of those and does not mean it.
    pub(super) excluded_phrases: Vec<Phrase>,
    /// What a title says next to a build that it names only to clear it.
    pub(super) clearing_phrases: Vec<Phrase>,
}

/// Where older builds are kept.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArchiveRules {
    pub(super) url: DirectoryUrl,
    /// The repositories whose builds it keeps.
    pub(super) repositories: Vec<String>,
}

impl BootRules {
    /// Whether a package starts the machine: an installed kernel, or one of
    /// the packages named.
    pub(super) fn starts_machine(&self, node: &Node<'_>) -> bool {
        let offer = node.offer();
        offer.kernel || self.packages.contains(&offer.package.name)
    }

    /// Asks the tracker for its open issues, when a boot package is offered.
    pub(super) fn read_tracker(
        &self,
        graph: &Graph<'_>,
        tracker: &mut dyn Tracker,
    ) -> Option<TrackerAnswer> {
        graph
            .nodes()
            .any(|node| self.starts_machine(node))
            .then(|| tracker.open_issues())
    }

    /// Holds each boot package whose build is reported, too new, or, with
    /// the tracker unreadable, could not be checked.
    pub(super) fn nominate(
        &self,
        graph: &Graph<'_>,
        tracker: Option<&TrackerAnswer>,
        now: i64,
        holds: &mut BTreeMap<String, HoldReason>,
    ) {
        let Some(tracker) = tracker else {
            return;
        };
        for node in graph.nodes().filter(|node| self.starts_machine(node)) {
            let package = &node.offer().package;
            let qualifies = package.build_date + days(self.wait_days);
            let reason = match tracker {
                Ok(issues) => {
                    let reports =
                        self.tracker
                            .reports(issues, &package.version, package.build_date);
                    if !reports.is_empty() {
                        HoldReason::ReportedBootBuild { reports }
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

    /// Whether a build dated `date` has been out long enough by `now`, with
    /// no report.
    pub(super) fn qualifies(&self, version: &str, date: i64, issues: &[Issue], now: i64) -> bool {
        date + days(self.wait_days) <= now && self.tracker.reports(issues, version, date).is_empty()
    }
}

impl TrackerRules {
    /// The numbers of the issues whose titles say that `version`, built at
    /// `built`, does not boot. A title names a series only for the builds
    /// out when the issue was opened: its reporter could not have seen a
    /// later one.
    pub(super) fn reports(&self, issues: &[Issue], version: &str, built: i64) -> Vec<u64> {
        issues
            .iter()
            .filter(|issue| {
                let title = issue.title.to_lowercase();
                self.names_build(&title, version, built <= issue.opened) && self.says_no_boot(title)
            })
            .map(|issue| issue.number)
            .collect()
    }

    /// Whether a title in lower case names the build `version` other than
    /// to clear it, counting its series only `by_series`.
    fn names_build(&self, title: &str, version: &str, by_series: bool) -> bool {
        mentions(title, version, by_series).any(|mention| !self.clears(title, mention))
    }

    /// Whether a clearing phrase stands flush against a mention of a build
    /// and the edge of its clause: after it, as `(7.3.5 ok)`, or before it,
    /// as `fixed in 7.3.8`. Anything between, as `7.3.7 not ok` or `no longer
    /// works on 7.3.7`, leaves the mention a report, and so does a title
    /// that goes on to say the machine does not boot, as `7.3.7 works (black
    /// screen at boot with nvidia)`.
    fn clears(&self, title: &str, mention: Range<usize>) -> bool {
        let before = title[..mention.start].trim_end();
        let after = title[mention.end..].trim_start();
        let closes = |rest: &str| {
            rest.trim_start().chars().next().is_none_or(ends_clause)
                && !self.says_no_boot(rest.to_owned())
        };
        self.clearing_phrases.iter().any(|phrase| {
            after.strip_prefix(&**phrase).is_some_and(closes)
                || before.strip_suffix(&**phrase).is_some_and(|rest| {
                    rest.trim_end().chars().next_back().is_none_or(ends_clause) && closes(after)
                })
        })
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

/// Whether `c` ends a clause in a title. A comma does not, so that `7.3.7
/// works, then hangs at boot` stays a report, and nor does a question mark.
fn ends_clause(c: char) -> bool {
    matches!(c, '(' | ')' | '[' | ']' | ';' | '.')
}

/// Whether `text` has `word` with no part of a word run into either end.
pub(super) fn has_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + word.len()..].chars().next();
        !before.is_some_and(in_word) && !after.is_some_and(in_word)
    })
}

/// Where a title in lower case names the build `version`: by its pkgver,
/// and if a release follows it, this build's; or by its series, as `7.0.x`,
/// `7.0.*` or `7.0` alone, which names every build of 7.0. Neither may be
/// run into other digits or dots, nor followed by a pre-release tag. Each
/// mention runs on to the end of its word, as `7.3.7-2-cachyos`. Series
/// are left out unless `by_series`.
fn mentions<'t>(
    title: &'t str,
    version: &'t str,
    by_series: bool,
) -> impl Iterator<Item = Range<usize>> + 't {
    let (pkgver, pkgrel) = pkgver(version);
    // A series of one number would find every lone 7 in a title.
    let series = pkgver
        .rsplit_once('.')
        .map(|(series, _)| series)
        .filter(|series| by_series && series.contains('.'));
    let builds = written(title, pkgver).filter_map(move |(start, after)| {
        let this_release = || pkgrel.is_some_and(|pkgrel| releases(after).any(|r| r == pkgrel));
        (!starts_release(after) || this_release())
            .then(|| start..start + pkgver.len() + word_end(after))
    });
    let series = series.into_iter().flat_map(move |series| {
        written(title, series).filter_map(move |(start, after)| {
            let end = start + series.len();
            let wildcard = after
                .strip_prefix('.')
                .and_then(|rest| rest.strip_prefix(['x', '*']));
            match wildcard {
                Some(rest) => (!rest.starts_with(in_word)).then(|| start..end + 2),
                None => (!starts_release(after)).then(|| start..end + word_end(after)),
            }
        })
    });
    builds.chain(series)
}

/// Where `text` stands in a title as a version of its own: not run into
/// other digits or dots, nor followed by more of a number or a pre-release
/// tag. Each with what follows it.
fn written<'t>(title: &'t str, text: &'t str) -> impl Iterator<Item = (usize, &'t str)> + 't {
    title.match_indices(text).filter_map(move |(start, _)| {
        let before = title[..start].chars().next_back();
        let after = &title[start + text.len()..];
        let tagged = after.strip_prefix(['-', '.', '~']).unwrap_or(after);
        (!before.is_some_and(|c| c.is_ascii_digit() || c == '.')
            && !continues_number(after)
            && !is_prerelease_tag(tagged))
        .then_some((start, after))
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

/// How far the word that text starts in runs.
fn word_end(text: &str) -> usize {
    text.find(|c: char| !(in_word(c) || c == '-'))
        .unwrap_or(text.len())
}

fn in_word(c: char) -> bool {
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
    use super::{Phrase, TrackerRules};
    use crate::rules::Rules;
    use crate::sources::Issue;

    fn tracker() -> TrackerRules {
        Rules::default().boot.tracker
    }

    fn names_build(title: &str, version: &str) -> bool {
        tracker().names_build(title, version, true)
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

    /// #1163 names 7.2.11-2 and, in shorthand, 7.2.11-3.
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

    /// #831: the black screen is on every 7.0 build, so a 7.0.2 named only
    /// to say vanilla Arch's boots does not clear CachyOS's, however its
    /// phrases are set.
    #[test]
    fn a_build_cleared_in_one_place_and_reported_by_its_series_is_reported() {
        let title =
            "[BUG] AMD laptop black screen on linux-cachyos 7.0.x; Arch vanilla 7.0.2 boots fine";
        let mut tracker = tracker();
        tracker
            .clearing_phrases
            .push(Phrase::try_from("boots fine".to_owned()).unwrap());

        assert_eq!(
            tracker.reports(&[issue(831, title, 0)], "7.0.2-1", 0),
            [831]
        );
    }

    /// #1010 names the 7.2 series, and 7.2.2-1 by itself. Its reporter saw
    /// only the builds out by then, so a 7.2 build after it waits only its
    /// days, unless a title names it.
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
    fn a_build_named_only_to_clear_it_is_not_named() {
        assert!(!names_build(
            "black screen on 7.1.4. lts 6.18.38 unaffected (rtx 5070 ti)",
            "6.18.38-1"
        ));
        assert!(!names_build("hangs boot on 7.3.6 (7.3.5 ok)", "7.3.5-2"));
        assert!(!names_build(
            "black screen on 7.3.0-4; lts 6.18.55 works",
            "6.18.55-2"
        ));
        assert!(!names_build(
            "black screen on 7.2.2; lts and 7.1.8 work",
            "7.1.8-1"
        ));
        assert!(!names_build(
            "black screen on 7.3.6. fixed in 7.3.7-2",
            "7.3.7-2"
        ));
        assert!(!names_build(
            "black screen on 7.3.6; 7.3.7-2-cachyos fine",
            "7.3.7-2"
        ));
    }

    #[test]
    fn a_clearing_word_names_only_the_build_beside_it() {
        assert!(names_build("hangs boot on 7.3.6 (7.3.5 ok)", "7.3.6-1"));
        assert!(names_build(
            "black screen on 7.3.7; vanilla 7.3.7 fine",
            "7.3.7-2"
        ));
    }

    /// A word between the build and the clearing phrase, or between the
    /// phrase and the end of its clause, leaves the build reported: a report
    /// missed can stop a machine starting, where a false one only delays it.
    #[test]
    fn a_clearing_word_that_does_not_close_its_clause_clears_nothing() {
        for title in [
            "7.3.7 not ok: black screen",
            "black screen: 7.3.7 no longer works",
            "nothing works on 7.3.7",
            "still not fixed in 7.3.7",
            "7.3.7 works, then hangs at boot",
            "7.3.7 works until reboot",
            "is 7.3.7 ok? black screen at boot",
            "7.3.7 okular crashes at boot",
        ] {
            assert!(names_build(title, "7.3.7-2"), "{title}");
        }
    }

    /// #940's bracket says which card it was tried on, and clears the LTS
    /// build. One that says the machine does not boot clears nothing.
    #[test]
    fn a_clearing_word_followed_by_a_failure_to_boot_clears_nothing() {
        let title = "black screen on 7.1.3; lts 6.18.38 unaffected (rtx 5070 ti)";
        assert!(!names_build(title, "6.18.38-1"));
        assert!(names_build(
            "7.3.7 works (black screen at boot with nvidia)",
            "7.3.7-2"
        ));
        assert!(names_build(
            "fixed in 7.3.8 (still no boot here)",
            "7.3.8-1"
        ));
    }

    #[test]
    fn a_report_that_clears_its_build_is_no_report() {
        let title = "7.3.6-1 hangs at boot; fixed in 7.3.7-2";

        assert!(reported(title, "7.3.6-1"));
        assert!(!reported(title, "7.3.7-2"));
    }
}
