// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The security flaws known: what fixes each, from Arch's security tracker
//! and, for the kernel's, from its CVE record, and which are under attack,
//! from CISA's catalog.

use super::{Http, now};
use crate::rules::{FlawRules, Rules};
use crate::sources::{Flaw, Flaws, KernelFlaw, KernelRange, KnownFlaws, Unavailable};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(super) struct FlawLists {
    rules: FlawRules,
    http: Http,
    /// Where the answer is kept between runs, if it is.
    kept: Option<PathBuf>,
    read: Option<KnownFlaws>,
}

/// The flaws as last read, kept between runs.
#[derive(Default, Serialize, Deserialize)]
struct Answer {
    /// When, in seconds since the Unix epoch.
    read_at: i64,
    flaws: Vec<Flaw>,
    kernel: Vec<KernelFlaw>,
}

impl FlawLists {
    /// The lists where `rules` say they are.
    pub(super) fn new(rules: &Rules) -> Self {
        Self {
            rules: rules.flaw_lists().clone(),
            http: Http::default(),
            kept: None,
            read: None,
        }
    }

    /// Keeps the answer in `dir` between runs.
    pub(super) fn keep_in(&mut self, dir: &Path) {
        self.kept = Some(dir.join("flaws.json"));
    }

    fn read_known(&mut self) -> KnownFlaws {
        let now = now();
        let last: Answer = self
            .kept
            .as_deref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let fresh_for = i64::from(self.rules.fresh_minutes.get()) * 60;
        if (0..fresh_for).contains(&(now - last.read_at)) {
            return KnownFlaws {
                flaws: last.flaws,
                kernel: last.kernel,
                missing: Vec::new(),
            };
        }
        match self.ask(now) {
            Ok(answer) => {
                if let Some(path) = &self.kept {
                    // Losing the answer costs only asking again.
                    let _ = keep(path, &answer);
                }
                KnownFlaws {
                    flaws: answer.flaws,
                    kernel: answer.kernel,
                    missing: Vec::new(),
                }
            }
            Err(missing) => KnownFlaws {
                flaws: last.flaws,
                kernel: last.kernel,
                missing: vec![missing],
            },
        }
    }

    fn ask(&mut self, now: i64) -> Result<Answer, Unavailable> {
        let catalog = get(&mut self.http, &self.rules.exploited, parse_catalog)?;
        let exploited: BTreeSet<String> = catalog.iter().map(|entry| entry.id.clone()).collect();
        let severities = self.rules.severities.clone();
        let flaws = get(&mut self.http, &self.rules.tracker, |body| {
            parse_tracker(body, &severities, &exploited)
        })?;
        let first = now - i64::from(self.rules.exploited_days) * 86_400;
        let mut kernel = Vec::new();
        for entry in catalog {
            if entry.kernel && entry.added >= first {
                let url = format!("{}{}", &*self.rules.records, entry.id);
                kernel.extend(
                    get(&mut self.http, &url, parse_record)?.map(|fixed| KernelFlaw {
                        id: entry.id,
                        fixed,
                    }),
                );
            }
        }
        Ok(Answer {
            read_at: now,
            flaws,
            kernel,
        })
    }
}

/// What `parse` reads from the answer at `url`.
fn get<T>(
    http: &mut Http,
    url: &str,
    parse: impl FnOnce(&[u8]) -> Result<T, serde_json::Error>,
) -> Result<T, Unavailable> {
    let response = http.get(url, &[]).map_err(|failure| failure.at(url))?;
    parse(&response.body).map_err(|error| Unavailable::new(url, error))
}

fn keep(path: &Path, answer: &Answer) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec(answer).map_err(std::io::Error::other)?;
    crate::atomic::write(path, &json, 0o644)
}

impl Flaws for FlawLists {
    fn known_flaws(&mut self) -> KnownFlaws {
        if self.read.is_none() {
            self.read = Some(self.read_known());
        }
        self.read.clone().unwrap_or_default()
    }
}

/// A flaw in CISA's catalog.
struct Exploited {
    id: String,
    /// Whether it is the kernel's.
    kernel: bool,
    /// When it was added, in seconds since the Unix epoch.
    added: i64,
}

fn parse_catalog(body: &[u8]) -> Result<Vec<Exploited>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Catalog {
        vulnerabilities: Vec<Entry>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        #[serde(rename = "cveID")]
        cve_id: String,
        vendor_project: String,
        product: String,
        date_added: Date,
    }
    let catalog: Catalog = serde_json::from_slice(body)?;
    Ok(catalog
        .vulnerabilities
        .into_iter()
        .map(|entry| Exploited {
            kernel: entry.vendor_project == "Linux" && entry.product.contains("Kernel"),
            added: TimeZone::UTC
                .to_timestamp(entry.date_added.at(0, 0, 0, 0))
                .map_or(0, jiff::Timestamp::as_second),
            id: entry.cve_id,
        })
        .collect())
}

/// The flaws in Arch's tracker that a version fixes, of one of `severities` or
/// among those `exploited`.
fn parse_tracker(
    body: &[u8],
    severities: &[String],
    exploited: &BTreeSet<String>,
) -> Result<Vec<Flaw>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Entry {
        packages: Vec<String>,
        severity: String,
        affected: String,
        fixed: Option<String>,
        issues: Vec<String>,
    }
    let entries: Vec<Entry> = serde_json::from_slice(body)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| {
            let attacked = entry.issues.iter().find(|id| exploited.contains(*id));
            let fixed = entry.fixed.as_ref()?;
            if !is_version(&entry.affected) || !is_version(fixed) {
                return None;
            }
            let id = attacked.or_else(|| {
                entry
                    .issues
                    .first()
                    .filter(|_| severities.contains(&entry.severity))
            })?;
            Some(Flaw {
                id: id.clone(),
                exploited: attacked.is_some(),
                packages: entry.packages.clone(),
                affected: entry.affected.clone(),
                fixed: fixed.clone(),
            })
        })
        .collect())
}

/// The kernels a CVE record says do not have its flaw, or none when it lists
/// them no other way than by commit.
fn parse_record(body: &[u8]) -> Result<Option<Vec<KernelRange>>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Record {
        containers: Containers,
    }
    #[derive(Deserialize)]
    struct Containers {
        cna: Cna,
    }
    #[derive(Deserialize)]
    struct Cna {
        #[serde(default)]
        affected: Vec<Affected>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Affected {
        product: Option<String>,
        default_status: Option<String>,
        #[serde(default)]
        versions: Vec<Range>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Range {
        version: String,
        status: String,
        less_than: Option<String>,
        less_than_or_equal: Option<String>,
    }
    let record: Record = serde_json::from_slice(body)?;
    let listed = record.containers.cna.affected.into_iter().find(|affected| {
        affected.product.as_deref() == Some("Linux")
            && affected.default_status.as_deref() == Some("affected")
    });
    Ok(listed.map(|affected| {
        affected
            .versions
            .into_iter()
            .filter(|range| range.status == "unaffected")
            .map(|range| {
                let before = match (range.less_than, range.less_than_or_equal) {
                    (Some(before), _) => Some(before),
                    (None, Some(last)) => after(&last),
                    (None, None) => after(&range.version),
                };
                (range.version, before)
            })
            .filter(|(from, before)| is_version(from) && before.as_deref().is_none_or(is_version))
            .collect()
    }))
}

/// Whether `text` can be compared as a version: `vercmp` panics on a NUL.
fn is_version(text: &str) -> bool {
    !text.contains(char::is_control)
}

/// The first version after all that `last` takes in: `6.13` after `6.12.*`,
/// none after `*`.
fn after(last: &str) -> Option<String> {
    let Some(series) = last.strip_suffix('*') else {
        return Some(format!("{last}.0"));
    };
    let (rest, number) = series
        .trim_end_matches('.')
        .rsplit_once('.')
        .map_or((None, series.trim_end_matches('.')), |(rest, number)| {
            (Some(rest), number)
        });
    let next = number.parse::<u64>().ok()? + 1;
    Some(rest.map_or(next.to_string(), |rest| format!("{rest}.{next}")))
}

#[cfg(test)]
mod tests {
    use super::{after, parse_catalog, parse_record, parse_tracker};
    use std::collections::BTreeSet;

    #[test]
    fn the_catalog_says_which_flaws_are_the_kernel_s() {
        let body = r#"{"title": "CISA", "vulnerabilities": [
            {"cveID": "CVE-2026-52910", "vendorProject": "Linux", "product": "Kernel", "dateAdded": "2026-12-09"},
            {"cveID": "CVE-2026-1", "vendorProject": "Acme", "product": "Door", "dateAdded": "2026-12-10"}
        ]}"#;

        let catalog = parse_catalog(body.as_bytes()).unwrap();

        assert_eq!(catalog[0].id, "CVE-2026-52910");
        assert!(catalog[0].kernel && !catalog[1].kernel);
        assert_eq!(catalog[0].added, 1_796_774_400);
    }

    #[test]
    fn the_tracker_s_flaws_that_count_are_fixed_and_serious_or_under_attack() {
        let entry = |issue: &str, severity: &str, fixed: &str| {
            format!(
                r#"{{"packages": ["php"], "severity": "{severity}", "affected": "5.3.0-1",
                    "fixed": {fixed}, "issues": ["CVE-0", "{issue}"]}}"#
            )
        };
        let body = format!(
            "[{},{},{},{}]",
            entry("CVE-1", "Critical", r#""8.5.12-1""#),
            entry("CVE-2", "Low", r#""8.5.12-1""#),
            entry("CVE-3", "Low", r#""8.5.12-1""#),
            entry("CVE-4", "Critical", "null"),
        );
        let exploited = BTreeSet::from(["CVE-3".to_owned()]);

        let flaws = parse_tracker(body.as_bytes(), &["Critical".to_owned()], &exploited).unwrap();

        let found: Vec<_> = flaws
            .iter()
            .map(|flaw| (flaw.id.as_str(), flaw.exploited))
            .collect();
        assert_eq!(found, [("CVE-0", false), ("CVE-3", true)]);
    }

    /// The record of CVE-2026-52910, shortened.
    #[test]
    fn a_kernel_flaw_s_record_gives_the_kernels_without_it() {
        let body = r#"{"containers": {"cna": {"affected": [
            {"vendor": "Linux", "product": "Linux", "defaultStatus": "unaffected", "versions": [
                {"version": "538950a1b752", "lessThan": "08264d5bba0b", "status": "affected", "versionType": "git"}]},
            {"vendor": "Linux", "product": "Linux", "defaultStatus": "affected", "versions": [
                {"version": "4.5", "status": "affected"},
                {"version": "0", "lessThan": "4.5", "status": "unaffected", "versionType": "semver"},
                {"version": "6.18.36", "lessThanOrEqual": "6.18.*", "status": "unaffected", "versionType": "semver"},
                {"version": "7.1", "lessThanOrEqual": "*", "status": "unaffected", "versionType": "original_commit_for_fix"}]}
        ]}}}"#;

        let fixed = parse_record(body.as_bytes()).unwrap().unwrap();

        let range = |from: &str, before: Option<&str>| (from.to_owned(), before.map(str::to_owned));
        assert_eq!(
            fixed,
            [
                range("0", Some("4.5")),
                range("6.18.36", Some("6.19")),
                range("7.1", None),
            ]
        );
    }

    #[test]
    fn a_record_that_lists_commits_alone_gives_no_kernels() {
        let body = r#"{"containers": {"cna": {"affected": [
            {"product": "Linux", "defaultStatus": "unaffected", "versions": []}]}}}"#;

        assert_eq!(parse_record(body.as_bytes()).unwrap(), None);
    }

    #[test]
    fn a_range_ends_before_the_first_version_after_it() {
        assert_eq!(after("6.12.*").as_deref(), Some("6.13"));
        assert_eq!(after("6.*").as_deref(), Some("7"));
        assert_eq!(after("6.12.4").as_deref(), Some("6.12.4.0"));
        assert_eq!(after("*"), None);
    }

    #[test]
    fn what_cannot_be_compared_as_a_version_is_left_out() {
        let entry = |affected: &str| {
            format!(
                r#"{{"packages": ["a"], "severity": "High", "affected": "{affected}", "fixed": "2-1", "issues": ["CVE-1"]}}"#
            )
        };
        let body = format!("[{}, {}]", entry(r"1\u0000-1"), entry("1-1"));

        let flaws = parse_tracker(body.as_bytes(), &["High".to_owned()], &BTreeSet::new()).unwrap();

        assert_eq!(flaws.len(), 1);
        assert_eq!(flaws[0].affected, "1-1");
    }
}
