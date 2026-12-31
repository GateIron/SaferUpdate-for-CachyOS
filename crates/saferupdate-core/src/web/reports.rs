// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The problems reported to Arch, on its GitLab, and to CachyOS, on GitHub.

use super::{GITHUB_API, GITHUB_HEADERS, Http, Pages, now, percent_encode};
use crate::rules::{ArchReports, Rules};
use crate::sources::{KnownReports, PackageChange, Report, Reports, Unavailable};
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The most of a report's text kept, in characters: the start says what is
/// wrong, and logs follow.
pub(crate) const MAX_TEXT: usize = 4_000;

const MAX_VERSION_LINES: usize = 6;

pub(super) struct ProblemReports {
    arch: ArchReports,
    /// CachyOS's list, if any of it counts.
    cachyos: Option<String>,
    http: Http,
    /// How long pages kept are used again without asking.
    fresh_for: Duration,
    /// How long a report counts, from when it was opened.
    counts_for: Duration,
    /// Where the pages are kept between runs, if they are.
    kept: Option<PathBuf>,
    read: Option<KnownReports>,
}

impl ProblemReports {
    pub(super) fn new(rules: &Rules) -> Self {
        let cachyos = rules.cachyos_reports().map(|(repository, label)| {
            format!(
                "{GITHUB_API}repos/{repository}/issues?state=open&per_page=100&labels={}",
                percent_encode(label)
            )
        });
        Self {
            arch: rules.arch_reports().clone(),
            cachyos,
            http: Http::default(),
            fresh_for: rules.reports_fresh_for(),
            counts_for: rules.reports_count_for(),
            kept: None,
            read: None,
        }
    }

    pub(super) fn keep_in(&mut self, dir: &Path) {
        self.kept = Some(dir.join("reports.json"));
    }

    fn read_known(&mut self) -> KnownReports {
        // Each list under its first page's address.
        let mut lists: BTreeMap<String, Pages<Report>> = self
            .kept
            .as_deref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let mut known = KnownReports::default();
        let addresses = self.arch.addresses();
        let former: BTreeMap<String, String> = addresses
            .iter()
            .cloned()
            .zip(self.arch.former_addresses())
            .collect();
        let counts_for = i64::try_from(self.counts_for.as_secs()).unwrap_or(i64::MAX);
        let oldest = now().saturating_sub(counts_for);
        let is_cachyos = |address: &String| self.cachyos.as_ref() == Some(address);
        lists.retain(|address, _| {
            addresses.contains(address)
                || former.values().any(|former| former == address)
                || is_cachyos(address)
        });
        for address in addresses.iter().chain(&self.cachyos) {
            let is_wanted = |report: &Report| is_cachyos(address) || report.opened > oldest;
            let pages = lists.entry(address.clone()).or_default();
            let read = if is_cachyos(address) {
                let headers = &GITHUB_HEADERS;
                pages.read(
                    address,
                    GITHUB_API,
                    &mut self.http,
                    headers,
                    self.fresh_for,
                    is_wanted,
                    parse_github,
                )
            } else {
                let api = self.arch.api();
                pages.read(
                    address,
                    api,
                    &mut self.http,
                    &[],
                    self.fresh_for,
                    is_wanted,
                    parse_gitlab,
                )
            };
            let former = former.get(address);
            let reports = match read {
                Ok(reports) => {
                    if let Some(former) = former {
                        lists.remove(former);
                    }
                    reports
                }
                Err(missing) => {
                    known.missing.push(missing);
                    let mut reports = pages.last(address, is_wanted).issues;
                    // Kept until the list is first read at its new address.
                    if let Some((former, pages)) =
                        former.and_then(|former| lists.get_key_value(former))
                    {
                        reports.extend(pages.last(former, |_| true).issues);
                    }
                    reports
                }
            };
            for report in reports {
                add(&mut known.reports, report);
            }
        }
        if let Some(path) = &self.kept {
            // Losing the pages costs only their sending again.
            let _ = serde_json::to_vec(&lists)
                .map_err(std::io::Error::other)
                .and_then(|json| {
                    if let Some(dir) = path.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    crate::atomic::write(path, &json, 0o644)
                });
        }
        known
    }
}

/// Adds `report` to `reports`. One with two of the labels is on two lists, and
/// is open if either has it so: the other may be older.
fn add(reports: &mut Vec<Report>, report: Report) {
    match reports.iter_mut().find(|known| known.link == report.link) {
        Some(known) if report.closed.is_none() => *known = report,
        Some(_) => {}
        None => reports.push(report),
    }
}

impl Reports for ProblemReports {
    fn known_reports(&mut self) -> KnownReports {
        if self.read.is_none() {
            self.read = Some(self.read_known());
        }
        self.read.clone().unwrap_or_default()
    }

    fn changes_since(&mut self, report: &Report) -> Result<Vec<PackageChange>, Unavailable> {
        let Some(project) = &report.project else {
            return Ok(Vec::new());
        };
        let since = Timestamp::from_second(report.opened)
            .map_err(|error| Unavailable::new(&report.link, error))?;
        let url = self.arch.changes(project, &since.to_string());
        let response = self
            .http
            .get(&url, &[])
            .map_err(|failure| failure.at(&url))?;
        parse_changes(&response.body).map_err(|error| Unavailable::new(&url, error))
    }
}

fn parse_gitlab(body: &[u8]) -> Result<Vec<Report>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Item {
        iid: u64,
        title: String,
        description: Option<String>,
        created_at: Timestamp,
        closed_at: Option<Timestamp>,
        web_url: String,
        references: References,
    }
    #[derive(Deserialize)]
    struct References {
        full: String,
    }
    let items: Vec<Item> = serde_json::from_slice(body)?;
    Ok(items
        .into_iter()
        .map(|item| {
            let text = without_comments(&item.description.unwrap_or_default());
            let project = item.references.full.rsplit('/').next().unwrap_or_default();
            Report {
                project: project
                    .split_once('#')
                    .map(|(project, _)| project.to_owned()),
                number: item.iid,
                title: item.title,
                versions: version_lines(&text),
                text: text.chars().take(MAX_TEXT).collect(),
                link: item.web_url,
                opened: item.created_at.as_second(),
                closed: item.closed_at.map(Timestamp::as_second),
            }
        })
        .collect())
}

fn parse_github(body: &[u8]) -> Result<Vec<Report>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Item {
        number: u64,
        title: String,
        html_url: String,
        created_at: Timestamp,
        pull_request: Option<IgnoredAny>,
    }
    let items: Vec<Item> = serde_json::from_slice(body)?;
    Ok(items
        .into_iter()
        .filter(|item| item.pull_request.is_none())
        .map(|item| Report {
            number: item.number,
            title: item.title,
            link: item.html_url,
            opened: item.created_at.as_second(),
            ..Report::default()
        })
        .collect())
}

fn parse_changes(body: &[u8]) -> Result<Vec<PackageChange>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Item {
        title: String,
        committed_date: Timestamp,
    }
    let items: Vec<Item> = serde_json::from_slice(body)?;
    Ok(items
        .into_iter()
        .map(|item| PackageChange {
            title: item.title,
            made: item.committed_date.as_second(),
        })
        .collect())
}

/// Markdown without its comments, which in a form say how to fill it in.
fn without_comments(text: &str) -> String {
    let mut left = String::new();
    let mut rest = text;
    while let Some((before, comment)) = rest.split_once("<!--") {
        left.push_str(before);
        rest = comment.split_once("-->").map_or("", |(_, after)| after);
    }
    left + rest
}

/// What Arch's form for a report has under "package version(s):", by line.
fn version_lines(text: &str) -> Vec<String> {
    let is_label = |line: &str| line.to_lowercase().contains("package version");
    let mut lines = text
        .lines()
        .map(str::trim)
        .skip_while(|line| !is_label(line));
    let Some(first) = lines.next() else {
        return Vec::new();
    };
    let ends = |line: &str| {
        let line = line.to_lowercase();
        line.starts_with(['#', '*'])
            || line.starts_with("```")
            || line.contains("http")
            || line.contains("log files")
            || line.contains("upstream bug")
    };
    let after_label = first.split_once(':').map_or("", |(_, after)| after.trim());
    std::iter::once(after_label)
        .chain(lines.take_while(|line| !ends(line)))
        .filter(|line| !line.is_empty() && !line.contains("http"))
        .take(MAX_VERSION_LINES)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{ProblemReports, now, parse_changes, parse_github, parse_gitlab};
    use crate::rules::Rules;
    use crate::sources::Reports as _;
    use serde_json::{Value, json};
    use std::fs;
    use std::path::Path;

    const LISTS: &str = "https://127.0.0.1:1/groups/archlinux%2Fpackaging%2Fpackages/issues";

    /// The reports as read from the lists kept in `dir`, where nothing answers:
    /// each by its link, with whether it is closed.
    fn reports_offline(dir: &Path) -> Vec<(String, bool)> {
        let settings = dir.join("saferupdate.conf");
        let text =
            "[reports.arch]\napi = \"https://127.0.0.1:1/\"\n[reports.cachyos]\nphrases = []\n";
        fs::write(&settings, text).unwrap();
        let mut reports = ProblemReports::new(&Rules::with_overrides(&settings).unwrap());
        reports.keep_in(dir);
        let known = reports.known_reports().reports.into_iter();
        known
            .map(|report| (report.link, report.closed.is_some()))
            .collect()
    }

    /// The list at `address` with the report `link`, read at `read_at`.
    fn list(address: &str, link: &str, closed: Option<i64>, read_at: i64) -> Value {
        let mut report = json!({
            "project": "linux-firmware", "number": 59, "title": "wifi fails",
            "versions": ["20261224-1"], "text": "", "link": link, "opened": now() - 86_400
        });
        if let Some(closed) = closed {
            report["closed"] = closed.into();
        }
        let page = json!({"etag": "W/\"a\"", "issues": [report], "next": null});
        json!({"by_address": {address: page}, "read_at": read_at, "limited_until": null})
    }

    #[test]
    fn what_0_9_1_kept_counts_until_the_lists_are_read_anew() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("reports.json");
        let label = "scope%3A%3Aregression";
        let former = format!("{LISTS}?state=opened&per_page=100&labels={label}");
        let address = format!("{LISTS}?order_by=created_at&sort=desc&per_page=100&labels={label}");
        let mut lists = json!({&former: list(&former, "old", None, 0)});
        fs::write(&kept, lists.to_string()).unwrap();

        for _ in 0..2 {
            assert_eq!(reports_offline(dir.path()), [("old".to_owned(), false)]);
        }

        lists[&address] = list(&address, "new", None, now());
        fs::write(&kept, lists.to_string()).unwrap();
        assert_eq!(reports_offline(dir.path()), [("new".to_owned(), false)]);
        let left: Value = serde_json::from_slice(&fs::read(&kept).unwrap()).unwrap();
        assert!(left.get(&former).is_none());
    }

    /// The list that cannot be read now has it from before it was reopened.
    #[test]
    fn a_report_open_on_one_list_and_closed_on_another_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let [first, second] = ["scope%3A%3Aregression", "severity%3A%3A2-high"].map(|label| {
            format!("{LISTS}?order_by=created_at&sort=desc&per_page=100&labels={label}")
        });
        let closed = (Some(now() - 3_600), 0);
        let open = (None, now());

        for (one, other) in [(closed, open), (open, closed)] {
            let lists = json!({
                &first: list(&first, "report", one.0, one.1),
                &second: list(&second, "report", other.0, other.1),
            });
            fs::write(dir.path().join("reports.json"), lists.to_string()).unwrap();
            assert_eq!(reports_offline(dir.path()), [("report".to_owned(), false)]);
        }
    }

    /// An issue as Arch's GitLab gave it, its text shortened.
    #[test]
    fn a_report_to_arch_is_read_with_its_project_and_versions() {
        let body = r##"[{
            "iid": 59,
            "title": "Linux-firmware-atheros 20261224 wifi fails to initialize",
            "description": "# Description:\nNo wifi. Downgrading to 20261124 works.\n\n# Additional info:\n<!-- * package version(s) is compulsory. -->\n* package version(s): linux-firmware-atheros-20261224\n\n* Here are other users:\n- https://bbs.archlinux.org/viewtopic.php?id=315910\n\n# Steps to reproduce:\n1. Reboot",
            "created_at": "2026-12-29T19:26:20.098Z",
            "closed_at": "2026-12-30T01:02:03.000Z",
            "web_url": "https://gitlab.archlinux.org/archlinux/packaging/packages/linux-firmware/-/work_items/59",
            "references": {"full": "archlinux/packaging/packages/linux-firmware#59"}
        }]"##;

        let reports = parse_gitlab(body.as_bytes()).unwrap();

        let [report] = &reports[..] else {
            panic!("{reports:?}")
        };
        assert_eq!(report.project.as_deref(), Some("linux-firmware"));
        assert_eq!(report.number, 59);
        assert_eq!(report.opened, 1_798_572_380);
        assert_eq!(report.closed, Some(1_798_592_523));
        assert_eq!(report.versions, ["linux-firmware-atheros-20261224"]);
        assert!(!report.text.contains("compulsory"));
    }

    #[test]
    fn a_report_to_cachyos_is_an_issue_and_not_a_pull_request() {
        let body = r#"[
            {"number": 7, "title": "[Bug]: Firefox v162 crashes", "html_url": "https://github.example/7",
             "created_at": "2026-12-01T00:00:00Z"},
            {"number": 8, "title": "Fix it", "html_url": "https://github.example/8",
             "created_at": "2026-12-01T00:00:00Z", "pull_request": {"url": "x"}}
        ]"#;

        let reports = parse_github(body.as_bytes()).unwrap();

        assert_eq!(reports.len(), 1);
        assert_eq!((reports[0].number, &reports[0].project), (7, &None));
    }

    #[test]
    fn a_change_is_dated_when_it_was_committed() {
        let body = r#"[{"title": "20261224-2: Revert ath11k update",
            "committed_date": "2026-12-29T21:49:42.000+01:00", "id": "0"}]"#;

        let changes = parse_changes(body.as_bytes()).unwrap();

        assert_eq!(changes[0].title, "20261224-2: Revert ath11k update");
        assert_eq!(changes[0].made, 1_798_577_382);
    }
}
