// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The boot rule: kernels and the packages it names start the machine, and
//! a new build of one waits until it has been out long enough, with no open
//! report in CachyOS's kernel tracker that it does not boot.

use super::graph::{Graph, Node};
use super::values::{DirectoryUrl, GitHubRepository, Phrase};
use super::{days, pkgver};
use crate::plan::HoldReason;
use crate::sources::{Issue, Tracker, Unavailable};
use serde::Deserialize;
use std::collections::BTreeMap;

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
    /// What a title says when a build does not boot.
    pub(super) phrases: Vec<Phrase>,
    /// What a title can say that contains one of those and does not mean it.
    pub(super) excluded_phrases: Vec<Phrase>,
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
                    let reports = self.tracker.reports(issues, &package.version);
                    if !reports.is_empty() {
                        HoldReason::ReportedBootBuild { reports }
                    } else if now < qualifies {
                        HoldReason::NewBootBuild { qualifies }
                    } else {
                        continue;
                    }
                }
                Err(_) if now < qualifies => HoldReason::NewBootBuild { qualifies },
                Err(_) => HoldReason::UncheckedBootBuild,
            };
            holds.entry(package.name.clone()).or_insert(reason);
        }
    }
}

impl TrackerRules {
    /// The numbers of the issues whose titles say that `version` does not
    /// boot.
    pub(super) fn reports(&self, issues: &[Issue], version: &str) -> Vec<u64> {
        issues
            .iter()
            .filter(|issue| {
                let title = issue.title.to_lowercase();
                names_build(&title, version) && self.says_no_boot(title)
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
fn has_word(text: &str, word: &str) -> bool {
    let in_word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(word).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + word.len()..].chars().next();
        !before.is_some_and(in_word) && !after.is_some_and(in_word)
    })
}

/// Whether a title in lower case names the build `version`: its pkgver,
/// not run into other digits or dots, nor followed by a pre-release tag,
/// and if a release follows it, this build's.
fn names_build(title: &str, version: &str) -> bool {
    let (pkgver, Some(pkgrel)) = pkgver(version) else {
        return false;
    };
    title.match_indices(pkgver).any(|(start, _)| {
        let before = title[..start].chars().next_back();
        let after = &title[start + pkgver.len()..];
        let tagged = after.strip_prefix(['-', '.', '~']).unwrap_or(after);
        !before.is_some_and(|c| c.is_ascii_digit() || c == '.')
            && !continues_number(after)
            && !is_prerelease_tag(tagged)
            && after
                .strip_prefix('-')
                .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
                .is_none_or(|rest| {
                    rest.strip_prefix(pkgrel)
                        .is_some_and(|rest| !continues_number(rest))
                })
    })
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
    use super::{TrackerRules, names_build};
    use crate::rules::Rules;
    use crate::sources::Issue;

    fn tracker() -> TrackerRules {
        Rules::default().boot.tracker
    }

    fn reported(title: &str, version: &str) -> bool {
        let issue = Issue {
            number: 1,
            title: title.to_owned(),
        };
        tracker().reports(&[issue], version) == [1]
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
}
