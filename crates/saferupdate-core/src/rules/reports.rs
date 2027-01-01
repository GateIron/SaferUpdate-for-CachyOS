// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The report rule: a build waits while a serious problem with it is
//! reported to Arch or to CachyOS.
//!
//! Arch files a report under the source package and gives it a label for how
//! serious it is; it may name no version. CachyOS keeps all its reports
//! together, so one counts only when its title names the package, the version
//! and what goes wrong.
//!
//! One whose title names a package that has nothing but firmware is about the
//! hardware that loads it, and counts only on a machine that may.

use super::graph::{Graph, Node};
use super::values::{DirectoryUrl, FreshMinutes, GitHubRepository, Phrase};
use super::{boot::has_word, days};
use crate::plan::{HoldReason, Problem};
use crate::sources::{Hardware, PackageChange, Report, Reports};
use crate::web::{percent_encode, reports::MAX_TEXT};
use alpm::vercmp;
use serde::Deserialize;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReportRules {
    /// Days a report counts, from when it was opened.
    pub(super) days: u32,
    /// Days a later version than the one reported is out before it may install,
    /// and a build CachyOS made itself before Arch closed the report. For as many
    /// after that, the report counts against a build that has the fault.
    pub(super) later_version_days: u32,
    /// A package made again within this many days of a report, or within
    /// [`Self::later_version_days`] where those are more, counts as the build
    /// reported.
    pub(super) made_again_days: u32,
    pub(super) fresh_minutes: FreshMinutes,
    pub(super) arch: ArchReports,
    pub(super) cachyos: CachyReports,
}

/// Arch's reports, one project for each source package on its GitLab.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchReports {
    pub(super) api: DirectoryUrl,
    /// The group on GitLab the projects are in.
    pub(super) group: String,
    /// The labels of a serious report.
    pub(super) labels: Vec<String>,
    /// The repositories whose builds are made as Arch's are, so that what
    /// Arch changed is in them.
    pub(super) repositories: Vec<String>,
    /// What the title of a change to a package says when it puts something
    /// right.
    pub(super) fix_words: Vec<Phrase>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CachyReports {
    pub(super) repository: GitHubRepository,
    /// The label of a problem, among requests.
    pub(super) label: String,
    /// What a title says when the problem is serious.
    pub(super) phrases: Vec<Phrase>,
}

/// The reports that count, as of now.
pub(super) struct OpenProblems<'r> {
    rules: &'r ReportRules,
    now: i64,
    /// Arch's, by project.
    by_project: HashMap<String, Vec<Report>>,
    /// CachyOS's, with a serious title.
    titled: Vec<Report>,
    /// What changed in a package since a report was opened, by the report's
    /// link.
    changes: HashMap<String, Vec<PackageChange>>,
    /// The links of those about hardware that this machine does not have.
    elsewhere: HashSet<String>,
}

/// How a report bears on a build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bearing {
    ThisBuild,
    /// It is about an earlier build of the same version, or about a build
    /// that this one may be made again from.
    EarlierBuild,
    /// It is about an earlier version, newer than the one installed.
    EarlierVersion,
}

impl ReportRules {
    /// The reports that count at `now`, with what changed since in each package
    /// `graph` offers a later build of.
    pub(super) fn read(
        &self,
        graph: &Graph<'_>,
        source: &mut dyn Reports,
        hardware: &mut dyn Hardware,
        now: i64,
        warnings: &mut Vec<String>,
    ) -> OpenProblems<'_> {
        let known = source.known_reports();
        warnings.extend(known.missing.iter().map(|missing| {
            format!(
                "Some problem reports could not be updated. Only those read before count: {missing}"
            )
        }));
        let mut problems = OpenProblems {
            rules: self,
            now,
            by_project: HashMap::new(),
            titled: Vec::new(),
            changes: HashMap::new(),
            elsewhere: HashSet::new(),
        };
        for report in known.reports {
            if report.opened + days(self.days) <= now {
                continue;
            }
            match &report.project {
                Some(project) => problems
                    .by_project
                    .entry(project.clone())
                    .or_default()
                    .push(report),
                None if self.cachyos.is_serious(&report.title) => problems.titled.push(report),
                None => {}
            }
        }
        for node in graph
            .nodes()
            .filter(|node| !node.offer().firmware.is_empty())
        {
            let (version, published) = offered(node);
            let reports: Vec<Report> = problems
                .about(node, version, published)
                .map(|(report, _)| report.clone())
                .collect();
            for report in reports {
                let files = firmware_reported(&report, &graph.built_together(node));
                if !files.is_empty() && !hardware.may_load(&files) {
                    problems.elsewhere.insert(report.link);
                }
            }
        }
        for node in graph.nodes() {
            let (version, published) = offered(node);
            let rebuilt: Vec<Report> = problems
                .about(node, version, published)
                .filter(|(report, bearing)| {
                    *bearing == Bearing::EarlierBuild
                        && report.project.is_some()
                        && self.is_arch_s(node)
                })
                .map(|(report, _)| report.clone())
                .collect();
            for report in rebuilt {
                if problems.changes.contains_key(&report.link) {
                    continue;
                }
                let changes = source.changes_since(&report).unwrap_or_else(|missing| {
                    warnings.push(format!(
                        "Whether {} is fixed could not be checked: {missing}",
                        node.name()
                    ));
                    Vec::new()
                });
                problems.changes.insert(report.link, changes);
            }
        }
        problems
    }
}

impl ReportRules {
    /// Whether the build `node` offers is made as Arch's is.
    fn is_arch_s(&self, node: &Node<'_>) -> bool {
        let repository = &node.offer().package.repository;
        self.arch.repositories.contains(repository)
    }
}

impl ArchReports {
    /// Where the reports are listed, open and closed, the last opened first,
    /// one address for each label.
    pub(crate) fn addresses(&self) -> Vec<String> {
        self.listed("order_by=created_at&sort=desc")
    }

    /// Where 0.9.1 and before listed the reports, one address for each label,
    /// as [`Self::addresses`] has them.
    pub(crate) fn former_addresses(&self) -> Vec<String> {
        self.listed("state=opened")
    }

    fn listed(&self, asking: &str) -> Vec<String> {
        let group = percent_encode(&self.group);
        self.labels
            .iter()
            .map(|label| {
                format!(
                    "{}groups/{group}/issues?{asking}&per_page=100&labels={}",
                    &*self.api,
                    percent_encode(label)
                )
            })
            .collect()
    }

    /// Every address asked starts with it.
    pub(crate) fn api(&self) -> &str {
        &self.api
    }

    /// Lists the changes made to the package of `project` since `since`, a time
    /// as RFC 3339 writes it.
    pub(crate) fn changes(&self, project: &str, since: &str) -> String {
        let path = percent_encode(&format!("{}/{project}", self.group));
        format!(
            "{}projects/{path}/repository/commits?per_page=100&since={}",
            &*self.api,
            percent_encode(since)
        )
    }
}

impl CachyReports {
    fn is_serious(&self, title: &str) -> bool {
        let title = title.to_lowercase();
        self.phrases.iter().any(|phrase| has_word(&title, phrase))
    }
}

/// The version `node` offers, and since when it has been out.
fn offered<'a>(node: &Node<'a>) -> (&'a str, i64) {
    let offer = node.offer();
    let published = offer.published.unwrap_or(offer.package.build_date);
    (&offer.package.version, published)
}

impl OpenProblems<'_> {
    /// Adds to `holds` each package whose build is reported: of packages built
    /// from the same source, only those the reports name, if they name any. A
    /// report counts over a wait for time, and then ends with the later of the
    /// two.
    pub(super) fn nominate(&self, graph: &Graph<'_>, holds: &mut BTreeMap<String, HoldReason>) {
        for node in graph.nodes() {
            let (version, published) = offered(node);
            let Some(mut reason) = self.holding(node, version, published) else {
                continue;
            };
            match holds.get(node.name()).map(HoldReason::waited_out) {
                Some(None) => continue,
                Some(Some(waited)) => {
                    if let HoldReason::ReportedProblem { qualifies, .. } = &mut reason {
                        *qualifies = qualifies.map(|until| until.max(waited));
                    }
                }
                None => {}
            }
            if let HoldReason::ReportedProblem { problems, .. } = &reason {
                let is_named = |member: &Node<'_>| {
                    problems
                        .iter()
                        .any(|problem| names_package(&problem.title.to_lowercase(), member.name()))
                };
                if !is_named(node) && graph.built_together(node).into_iter().any(is_named) {
                    continue;
                }
            }
            holds.insert(node.name().to_owned(), reason);
        }
    }

    /// Why `version` of the package `node` offers waits, out since
    /// `published`, if it is reported.
    pub(super) fn holding(
        &self,
        node: &Node<'_>,
        version: &str,
        published: i64,
    ) -> Option<HoldReason> {
        let later = published + days(self.rules.later_version_days);
        let mut problems = Vec::new();
        let mut is_later = true;
        for (report, bearing) in self.about(node, version, published) {
            let counts = match bearing {
                Bearing::ThisBuild => true,
                Bearing::EarlierBuild => !self.is_fixed(report, node, version, published),
                Bearing::EarlierVersion => self.now < later,
            };
            if counts {
                is_later &= bearing == Bearing::EarlierVersion;
                problems.push(Problem {
                    title: report.title.clone(),
                    link: report.link.clone(),
                });
            }
        }
        (!problems.is_empty()).then(|| HoldReason::ReportedProblem {
            problems,
            qualifies: is_later.then_some(later),
        })
    }

    /// The reports about `version` of the package `node` offers, or about an
    /// earlier one that it takes the place of.
    fn about<'p>(
        &'p self,
        node: &'p Node<'_>,
        version: &'p str,
        published: i64,
    ) -> impl Iterator<Item = (&'p Report, Bearing)> {
        let installed = node.installed_version();
        let filed = self.by_project.get(&project(node.base()));
        // CachyOS builds Arch's packages again, some of them days later. A
        // machine with an earlier build of the version has the problem now.
        let has_version = installed.is_some_and(|installed| parts(installed).0 == parts(version).0);
        let is_again = !has_version && (!self.rules.is_arch_s(node) || is_built_again(version));
        let lag = days(
            self.rules
                .made_again_days
                .max(self.rules.later_version_days),
        );
        let filed = filed.into_iter().flatten();
        let filed = filed.filter_map(move |report| {
            let named = named(report).collect::<Vec<_>>();
            let of_build = |was_out| bearing(&named, installed, version, was_out, true);
            let bearing = of_build(published <= report.opened).or_else(|| {
                let may_be_same = is_again && published <= report.opened + lag;
                (may_be_same && of_build(true).is_some()).then_some(Bearing::EarlierBuild)
            })?;
            let has_it = match bearing {
                Bearing::ThisBuild => true,
                // One that names the release before it is fixed in this one.
                Bearing::EarlierBuild => {
                    is_again && !named.iter().any(|name| is_earlier_release(name, version))
                }
                Bearing::EarlierVersion => false,
            };
            (!self.is_over(report, node, version, published, has_it)).then_some((report, bearing))
        });
        let titled = self.titled.iter().filter_map(move |report| {
            let title = report.title.to_lowercase();
            if !names_package(&title, node.name()) && !names_package(&title, node.base()) {
                return None;
            }
            let named = versions(&report.title).collect::<Vec<_>>();
            let bearing = bearing(
                &named,
                installed,
                version,
                published <= report.opened,
                false,
            )?;
            Some((report, bearing))
        });
        filed
            .chain(titled)
            .filter(|(report, _)| !self.elsewhere.contains(&report.link))
    }

    /// Whether `report`, filed with Arch, was closed and so counts no more
    /// against `version` of the package `node` offers, out since `published`.
    /// Arch closes one once its own package is fixed, which leaves the fault in
    /// an older build that was out by then. The fix may not have arrived yet, so
    /// the report counts a while longer against the build offered when that
    /// `has_it`, as it does against one that CachyOS made before.
    fn is_over(
        &self,
        report: &Report,
        node: &Node<'_>,
        version: &str,
        published: i64,
        has_it: bool,
    ) -> bool {
        let Some(closed) = report.closed else {
            return false;
        };
        let offered = &node.offer().package;
        if self.rules.is_arch_s(node) {
            return if offered.version == version {
                !has_it || closed + days(self.rules.later_version_days) <= self.now
            } else {
                published > closed
            };
        }
        // When an older build was made is not known.
        let is_made_since = offered.version == version && offered.build_date > closed;
        let ends = closed.max(published) + days(self.rules.later_version_days);
        is_made_since || ends <= self.now
    }

    /// Whether a change to the package since `report`, and before the build out
    /// since `published`, says that it puts right what was reported. It gives
    /// the report's number, or says it fixes something and shares a word with
    /// the report's title, or a name with a number in it, such as `ath11k`,
    /// with its text: any other word there may be from its form or a log. A
    /// change that names a later build is not in this one, which may have come
    /// out after the change was made.
    fn is_fixed(&self, report: &Report, node: &Node<'_>, version: &str, published: i64) -> bool {
        let Some(changes) = self.changes.get(&report.link) else {
            return false;
        };
        if !self.rules.is_arch_s(node) {
            return false;
        }
        let (title, text) = (report.title.to_lowercase(), report.text.to_lowercase());
        let is_model = |word: &&str| {
            word.contains(|c: char| c.is_ascii_digit()) && word.contains(char::is_alphabetic)
        };
        let said: HashSet<&str> = words(&title).chain(words(&text).filter(is_model)).collect();
        let number = format!("#{}", report.number);
        let base = node.base().to_lowercase();
        let (version, release) = parts(version);
        let is_later = |title: &str| {
            versions(title).map(parts).any(|(named, its_release)| {
                let releases = its_release.zip(release);
                releases.is_some_and(|(its, own)| {
                    vercmp(named, version).then(vercmp(its, own)) == Ordering::Greater
                })
            })
        };
        changes
            .iter()
            .filter(|change| (report.opened..=published).contains(&change.made))
            .filter(|change| !is_later(&change.title))
            .any(|change| {
                let title = change.title.to_lowercase();
                let is_fix_word =
                    |word: &str| self.rules.arch.fix_words.iter().any(|fix| **fix == *word);
                if words(&title).any(|word| TRYING.contains(&word)) {
                    return false;
                }
                has_word(&title, &number)
                    || words(&title).any(is_fix_word)
                        && words(&title).any(|word| {
                            word.len() >= 4
                                && !is_fix_word(word)
                                && !GENERIC.contains(&word)
                                && !words(&base).any(|part| part == word)
                                && !word.starts_with(|c: char| c.is_ascii_digit())
                                && said.contains(word)
                        })
            })
    }
}

/// Words in the title of any change, which say nothing of what it changes.
const GENERIC: [&str; 17] = [
    "after", "build", "does", "from", "into", "package", "python3", "release", "that", "then",
    "this", "update", "upgpkg", "upstream", "version", "when", "with",
];

/// Words in the title of a change that may not put anything right.
const TRYING: [&str; 5] = ["attempt", "attempts", "tries", "try", "trying"];

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// The firmware that `report` is about, of the packages `members` built from
/// one source: the files that the kernel's messages in it say could not be
/// loaded, or else all of each package its title names. None when that may not
/// be all it is about.
fn firmware_reported(report: &Report, members: &[&Node<'_>]) -> Vec<String> {
    let title = report.title.to_lowercase();
    let named: Vec<&[String]> = members
        .iter()
        .filter(|member| names_package(&title, member.name()))
        .map(|member| member.offer().firmware.as_slice())
        .collect();
    let names_all = members
        .iter()
        .any(|member| names_package(&title, member.base()));
    if names_all || named.iter().any(|files| files.is_empty()) {
        return Vec::new();
    }
    let files = named.concat();
    let failed: BTreeSet<&str> = report.text.lines().filter_map(not_loaded).collect();
    let is_whole = report.text.chars().count() < MAX_TEXT;
    let has = |file: &&str| files.iter().any(|has| without_compression(has) == *file);
    if is_whole && !failed.is_empty() && failed.iter().all(has) {
        return failed.into_iter().map(str::to_owned).collect();
    }
    files
        .iter()
        .map(|file| without_compression(file).to_owned())
        .collect()
}

/// The file that `line`, a message of the kernel's, says it could not load,
/// as a path under `/usr/lib/firmware`. One it did not find is often one that
/// the driver goes on without, or finds later in the start.
fn not_loaded(line: &str) -> Option<&str> {
    const NOT_FOUND: &str = "-2";
    let (said, error) = line.split_once(" failed with error ")?;
    let (said, path) = said.rsplit_once(' ')?;
    if error.trim() == NOT_FOUND
        || !["loading", "Direct firmware load for"]
            .iter()
            .any(|start| said.ends_with(start))
    {
        return None;
    }
    let path = path
        .trim_start_matches("/usr")
        .trim_start_matches("/lib/firmware/");
    Some(without_compression(path))
}

/// The kernel asks for a file by its name without this.
fn without_compression(file: &str) -> &str {
    file.strip_suffix(".zst")
        .or_else(|| file.strip_suffix(".xz"))
        .unwrap_or(file)
}

/// Whether `text` has the package `name`, apart from any other package whose
/// name has it as a part, such as `firefox` in `firefox-nightly`.
fn names_package(text: &str, name: &str) -> bool {
    let in_name = |c: char| c.is_alphanumeric() || "@._+-".contains(c);
    text.match_indices(name).any(|(start, _)| {
        let rest = &text[start + name.len()..];
        let rest = rest
            .strip_prefix(['-', '.'])
            .filter(|rest| !rest.starts_with(char::is_alphabetic))
            .map_or(rest, |_| "");
        !text[..start].ends_with(in_name) && !rest.starts_with(in_name)
    })
}

/// The project of a source package on Arch's GitLab, as Arch's devtools
/// (`gitlab_project_name_to_path`) name it.
fn project(base: &str) -> String {
    if base == "tree" {
        return "unix-tree".to_owned();
    }
    let chars: Vec<char> = base.chars().collect();
    let mut path = String::new();
    for (at, &c) in chars.iter().enumerate() {
        let after_name = at > 0 && chars[at - 1].is_ascii_alphanumeric();
        let before_name = chars.get(at + 1).is_some_and(char::is_ascii_alphabetic);
        match c {
            '+' if after_name && before_name => path.push('-'),
            '+' => path.push_str("plus"),
            '_' | '.' | '-' => path.push(c),
            c if c.is_ascii_alphanumeric() => path.push(c),
            _ => path.push('-'),
        }
    }
    let mut short = String::new();
    let mut run = String::new();
    for c in path.chars().chain(['\0']) {
        if matches!(c, '_' | '-') {
            run.push(c);
            continue;
        }
        short.push_str(if run.len() > 1 { "-" } else { &run });
        run.clear();
        if c != '\0' {
            short.push(c);
        }
    }
    short
}

/// The versions a report names: in its title, and where its form asks.
fn named(report: &Report) -> impl Iterator<Item = &str> {
    versions(&report.title).chain(report.versions.iter().flat_map(|line| versions(line)))
}

/// What reads as a version in `text`: `1.2-3`, `v1.2`, or the end of
/// `name-1.2-3`.
fn versions(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || c.is_control() || "()[]{}<>=,;'\"`/|*".contains(c))
        .filter_map(|word| {
            // A package's file is named for its architecture last.
            let word = word.split("-x86_64").next().unwrap_or(word);
            let word = word.split("-any").next().unwrap_or(word);
            let word = word.trim_end_matches(['.', ':', '-', '!', '?']);
            let starts = |at: usize| {
                let rest = &word[at..];
                let rest = rest.strip_prefix('v').unwrap_or(rest);
                rest.starts_with(|c: char| c.is_ascii_digit())
                    .then_some(rest)
            };
            starts(0).or_else(|| {
                word.match_indices('-')
                    .find_map(|(dash, _)| starts(dash + 1))
            })
        })
}

/// A version apart from its epoch, and its release, less what CachyOS adds
/// to it as it builds Arch's package again: `1:7.4-2.1` is `7.4` and `2`.
fn parts(version: &str) -> (&str, Option<&str>) {
    let version = version
        .split_once(':')
        .map_or(version, |(_, version)| version);
    match version.rsplit_once('-') {
        Some((version, release)) => (version, release.split('.').next()),
        None => (version, None),
    }
}

/// Whether `version` was built before, by its release: `2` is Arch's second
/// build, and `1.1` is CachyOS's of Arch's first.
fn is_built_again(version: &str) -> bool {
    version
        .rsplit_once('-')
        .is_some_and(|(_, release)| release != "1")
}

/// Whether `named` is of the same version as `version`, and of an earlier
/// release that Arch made of it.
fn is_earlier_release(named: &str, version: &str) -> bool {
    let ((named, its_release), (version, release)) = (parts(named), parts(version));
    let releases = its_release.zip(release);
    named == version && releases.is_some_and(|(its, own)| vercmp(its, own) == Ordering::Less)
}

/// How a report that names the versions `named`, if any, bears on the build
/// `offered`, which `was_out` when the report was opened or came since. One
/// that names no version, and `may_name_none`, is about what was out; and so is
/// one whose numbers are of something else.
fn bearing(
    named: &[&str],
    installed: Option<&str>,
    offered: &str,
    was_out: bool,
    may_name_none: bool,
) -> Option<Bearing> {
    let (version, release) = parts(offered);
    let is_exactly = |name: &&&str| {
        let (named, its_release) = parts(name);
        named == version && its_release.is_some() && its_release == release
    };
    // By its version alone, or its series.
    let covers = |name: &str, build: &str| {
        let ((named, its_release), (version, release)) = (parts(name), parts(build));
        match its_release {
            Some(_) => named == version && its_release == release,
            None => version
                .strip_prefix(named)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '+', '_'])),
        }
    };
    if named.iter().any(|name| is_exactly(&name))
        || was_out && named.iter().any(|name| covers(name, offered))
    {
        return Some(Bearing::ThisBuild);
    }
    // One that also names the build installed may say that it works.
    let is_installed = |name: &&&str| installed.is_some_and(|installed| covers(name, installed));
    let (of_installed, named): (Vec<&str>, Vec<&str>) =
        named.iter().partition(|name| is_installed(name));
    if named.iter().any(|name| parts(name).0 == version) {
        return Some(Bearing::EarlierBuild);
    }
    let (installed_epoch, installed) = match installed {
        Some(installed) => (epoch(installed), parts(installed).0),
        None => (epoch(offered), "0"),
    };
    let between = named.iter().any(|name| {
        let name = parts(name).0;
        vercmp(name, version) == Ordering::Less
            && (installed_epoch != epoch(offered) || vercmp(name, installed) == Ordering::Greater)
    });
    if between {
        return Some(Bearing::EarlierVersion);
    }
    if !of_installed.is_empty() {
        return None;
    }
    let first = |version: &str| version.split('.').next().map(str::to_owned);
    let names_later = named.iter().any(|name| {
        let name = parts(name).0;
        first(name) == first(version) && vercmp(name, version) == Ordering::Greater
    });
    if names_later {
        return None;
    }
    (may_name_none && was_out).then_some(Bearing::ThisBuild)
}

fn epoch(version: &str) -> &str {
    version.split_once(':').map_or("0", |(epoch, _)| epoch)
}

#[cfg(test)]
mod tests {
    use super::{Bearing, bearing, names_package, project, versions};
    use crate::rules::Rules;

    /// Asked for a state, the lists would lack the reports in the other.
    #[test]
    fn arch_s_reports_are_listed_open_and_closed_the_last_opened_first() {
        let rules = Rules::default();
        let listed = |label| {
            format!(
                "https://gitlab.archlinux.org/api/v4/groups/archlinux%2Fpackaging%2Fpackages/issues\
                 ?order_by=created_at&sort=desc&per_page=100&labels={label}"
            )
        };

        assert_eq!(
            rules.arch_reports().addresses(),
            [
                "scope%3A%3Aregression",
                "severity%3A%3A1-critical",
                "severity%3A%3A2-high"
            ]
            .map(listed)
        );
    }

    #[test]
    fn a_project_is_named_as_arch_s_tools_name_it() {
        assert_eq!(project("linux-firmware"), "linux-firmware");
        assert_eq!(project("gtk+extra"), "gtk-extra");
        assert_eq!(project("libsigc++"), "libsigcplusplus");
        assert_eq!(project("gtk2+"), "gtk2plus");
        assert_eq!(project("lib--name"), "lib-name");
        assert_eq!(project("tree"), "unix-tree");
    }

    #[test]
    fn the_versions_in_a_text_are_found_among_its_words() {
        let found = |text| versions(text).collect::<Vec<_>>();

        assert_eq!(found("wifi fails on 20261224-2."), ["20261224-2"]);
        assert_eq!(found("Firefox v162 (161 works)"), ["162", "161"]);
        assert_eq!(
            found("linux-firmware-atheros-20261224-1-any.pkg.tar.zst"),
            ["20261224-1"]
        );
        assert_eq!(found("mesa 1:26.3.0-1"), ["1:26.3.0-1"]);
        assert_eq!(found("no version here"), [""; 0]);
    }

    #[test]
    fn a_package_is_named_apart_from_those_named_after_it() {
        for text in [
            "firefox 162",
            "[bug]:firefox: crash",
            "firefox-162",
            "use firefox.",
        ] {
            assert!(names_package(text, "firefox"), "{text}");
        }
        for text in ["firefox-nightly 162", "firefoxpwa", "lib32-firefox", "foxy"] {
            assert!(!names_package(text, "firefox"), "{text}");
        }
    }

    #[test]
    fn a_report_bears_on_the_builds_it_names_and_those_after() {
        let filed = |named: &[&str], was_out| {
            bearing(named, Some("1:7.3.8-1"), "1:7.4.2-2.1", was_out, true)
        };

        // Its build, whatever its epoch and CachyOS's own number.
        assert_eq!(filed(&["7.4.2-2"], false), Some(Bearing::ThisBuild));
        assert_eq!(filed(&["1:7.4.2-2.1"], false), Some(Bearing::ThisBuild));
        assert_eq!(filed(&["7.4.2"], true), Some(Bearing::ThisBuild));
        assert_eq!(filed(&["7.4"], true), Some(Bearing::ThisBuild));
        assert_eq!(filed(&["7.4.2-1"], true), Some(Bearing::EarlierBuild));
        assert_eq!(filed(&["7.4.2"], false), Some(Bearing::EarlierBuild));
        assert_eq!(filed(&["7.4.1"], false), Some(Bearing::EarlierVersion));
        assert_eq!(filed(&["7.3.8"], true), None);
        assert_eq!(filed(&["7.4.3"], true), None);
        // The number of something else.
        assert_eq!(filed(&["2"], true), Some(Bearing::ThisBuild));
        assert_eq!(filed(&[], false), None);
    }
}
