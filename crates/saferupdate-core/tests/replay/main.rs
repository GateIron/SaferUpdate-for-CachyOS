// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! A year of real releases, replayed night by night through the planner and
//! the rules: every night at 03:00 UTC from 2025-12-09 to 2026-12-09, 366
//! nights. The releases are in `corpus.json`, written by
//! `examples/replay-corpus.rs`, which says where each fact comes from.
//!
//! `decisions.txt` records what installed and what waited on each night,
//! in the plan's own words. After changing the rules or the corpus,
//! regenerate it with `SAFERUPDATE_WRITE_REPLAY=1 cargo test --test replay`
//! and read the difference.

mod blocked_nights;
mod corpus;
mod machine;

use alpm::vercmp;
use corpus::Corpus;
use jiff::Timestamp;
use jiff::civil::{Date, date};
use machine::{ARCHIVED_BUILDS, EVERYTHING_ELSE, Night, nights, replay};
use saferupdate_core::plan::{HoldReason, Status};
use saferupdate_core::rules::Rules;
use serde::Deserialize;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::LazyLock;
use std::{env, fs};

const FIRST_NIGHT: Date = date(2025, 12, 9);
const LAST_NIGHT: Date = date(2026, 12, 9);

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/replay");

static CORPUS: LazyLock<Corpus> = LazyLock::new(|| {
    let json = fs::read_to_string(format!("{DIR}/corpus.json")).expect("the corpus is there");
    serde_json::from_str(&json).expect("the corpus reads")
});

/// The year under the rules as shipped.
static YEAR: LazyLock<Vec<Night>> =
    LazyLock::new(|| replay(&CORPUS, &Rules::default(), &nights(FIRST_NIGHT, LAST_NIGHT)));

#[test]
fn the_year_decides_as_recorded() {
    let decisions = decisions(&YEAR);
    let path = format!("{DIR}/decisions.txt");
    if env::var_os("SAFERUPDATE_WRITE_REPLAY").is_some() {
        fs::write(&path, &decisions).expect("the decisions are written");
    }
    let recorded = fs::read_to_string(&path).unwrap_or_default();
    if let Some((line, (recorded, now))) = recorded
        .lines()
        .chain(std::iter::repeat(""))
        .zip(decisions.lines().chain(std::iter::repeat("")))
        .take(recorded.lines().count().max(decisions.lines().count()))
        .enumerate()
        .find(|(_, (recorded, now))| recorded != now)
    {
        panic!(
            "tests/replay/decisions.txt differs at line {}:\n  recorded: {recorded}\n  now:      \
             {now}\nregenerate it with SAFERUPDATE_WRITE_REPLAY=1 cargo test --test replay \
             and read the difference",
            line + 1
        );
    }
}

/// What installs each night, and each package that starts to wait, or
/// waits for another reason than the night before.
fn decisions(year: &[Night]) -> String {
    let mut text = String::new();
    let mut waiting: BTreeMap<(String, String), HoldReason> = BTreeMap::new();
    for night in year {
        let day = night.date();
        let mut installs: Vec<String> = night
            .plan
            .packages()
            .iter()
            .filter(|entry| entry.status == Status::Install)
            .map(|entry| format!("{} {}", entry.package.name, entry.package.version))
            .collect();
        installs.extend(night.plan.archived().iter().map(|entry| {
            format!(
                "{} {} from the archive",
                entry.build.name, entry.build.version
            )
        }));
        if !installs.is_empty() {
            writeln!(text, "{day} installs {}", installs.join(", ")).unwrap();
        }
        let mut now = BTreeMap::new();
        for entry in night.plan.packages() {
            if let Status::Hold { reason } = &entry.status {
                let key = (entry.package.name.clone(), entry.package.version.clone());
                if entry.package.name != EVERYTHING_ELSE && waiting.get(&key) != Some(reason) {
                    writeln!(text, "{day} waits {} {}: {reason}", key.0, key.1).unwrap();
                }
                now.insert(key, reason.clone());
            }
        }
        waiting = now;
    }
    text
}

/// pacman offers a package only in a newer build than the one installed,
/// so each package's builds come in order.
#[test]
fn every_build_is_newer_than_the_one_before() {
    for package in &CORPUS.packages {
        for pair in package.builds.windows(2) {
            assert_eq!(
                vercmp(pair[1].version.as_str(), pair[0].version.as_str()),
                Ordering::Greater,
                "{} {} follows {}",
                package.name,
                pair[1].version,
                pair[0].version
            );
            assert!(
                pair[0].offered <= pair[1].offered,
                "{} {}",
                package.name,
                pair[1].version
            );
        }
    }
}

const DAY: i64 = 86_400;

/// The nights on which anything installed.
fn install_nights(year: &[Night]) -> Vec<&Night> {
    year.iter()
        .filter(|night| night.installs().next().is_some())
        .collect()
}

/// The days between each install and the next.
fn gaps(year: &[Night]) -> Vec<i64> {
    install_nights(year)
        .windows(2)
        .map(|pair| (pair[1].at.as_second() - pair[0].at.as_second()) / DAY)
        .collect()
}

/// How many gaps there are, how many days they add up to, and the longest:
/// the average is the second over the first.
fn gap_figures(gaps: &[i64]) -> (usize, i64, i64) {
    (
        gaps.len(),
        gaps.iter().sum(),
        gaps.iter().copied().max().unwrap_or_default(),
    )
}

/// The count the waits were first weighed by, made without the planner:
/// 160 updates in the 366 nights, 2.29 days apart on average (364 days over
/// 159 gaps) and 18 at most, with 206 nights blocked and 17 in a row at
/// most. These are the figures that count gave when it was first made, so
/// the corpus holds the releases it read.
#[test]
fn blocking_the_whole_update_on_every_release_gives_160_updates() {
    let counted = blocked_nights::measure(&CORPUS, &nights(FIRST_NIGHT, LAST_NIGHT));
    assert_eq!(counted.blocked, 206);
    assert_eq!(counted.longest_blocked, 17);
    assert_eq!(gap_figures(&counted.gaps), (159, 364, 18));
}

/// The same eight packages, each holding the whole update, run through the
/// planner: 191 installs, 1.91 days apart on average (362 over 190) and 17
/// at most. More than the count's 160, because a machine holds a release
/// only once it is offered. The count blocked from each upload to Arch's
/// archive, testing included, so a build that spent days in testing or
/// kde-unstable blocked nights on which no machine could have installed it,
/// and its 7 days had partly run by the time it reached the stable
/// repositories.
#[test]
fn the_same_packages_holding_everything_through_the_planner() {
    let rules = Rules::from_files(
        Path::new(&format!("{DIR}/whole-update-rules.toml")),
        Path::new("/dev/null"),
    )
    .expect("the rules read");
    let year = replay(&CORPUS, &rules, &nights(FIRST_NIGHT, LAST_NIGHT));
    assert_eq!(install_nights(&year).len(), 191);
    assert_eq!(gap_figures(&gaps(&year)), (190, 362, 17));
}

/// Under the rules as shipped, a release of the desktop holds back only
/// itself and what depends on it, so something installs on 306 of the 366
/// nights, 1.19 days apart on average (363 over 305). What still holds
/// everything is a new series of glibc, systemd or mkinitcpio: each holds
/// the whole update, kernels and all, for its 7 days and the day after,
/// which makes the longest gap 8 days and 59 nights on which nothing
/// installs.
#[test]
fn only_the_base_of_the_system_holds_everything() {
    let everything_waits = YEAR
        .iter()
        .filter(|night| {
            night.plan.package(EVERYTHING_ELSE).is_some_and(|entry| {
                matches!(
                    entry.status,
                    Status::Hold {
                        reason: HoldReason::EverythingWaits { .. }
                    }
                )
            })
        })
        .count();
    assert_eq!(install_nights(&YEAR).len(), 306);
    assert_eq!(gap_figures(&gaps(&YEAR)), (305, 363, 8));
    assert_eq!(everything_waits, 59);
}

/// How long the machine went without a newer kernel it could have had: one
/// in the repositories or among the archive's last three, with no open
/// report naming it, counted from when it was offered. It waits its 14 days,
/// and a series of glibc, systemd or mkinitcpio can hold everything until
/// the next install, at most 8 days later, so 22 at most. The year's
/// longest is 21 days, to 2026-01-09; the walkback that missed a kernel
/// fitting a driver that qualified reached 32 by 2026-08-27. Builds an open
/// report names wait while it is open, which this leaves out: #720 named
/// 6.19.0-1 to 6.19.3-1, by their series, from 2026-02-20 to 2026-03-27,
/// leaving the kernel 42 days behind its first newer build on 2026-03-14.
#[test]
fn how_long_the_kernel_goes_without_a_newer_build_it_could_have() {
    let rules = Rules::default();
    let package = CORPUS
        .packages
        .iter()
        .find(|package| package.name == "linux-cachyos")
        .expect("the kernel is in the corpus");
    let reports: BTreeMap<&str, Vec<u64>> = package
        .builds
        .iter()
        .map(|build| {
            let reports = machine::reports(&rules, &CORPUS, package, build);
            (build.version.as_str(), reports)
        })
        .collect();
    let longest = YEAR
        .iter()
        .filter_map(|night| {
            let installed = night.installed[&package.name].as_str();
            let offered: Vec<&corpus::Build> = package
                .builds
                .iter()
                .take_while(|build| build.offered <= night.at)
                .collect();
            let first = offered[offered.len().saturating_sub(ARCHIVED_BUILDS + 1)..]
                .iter()
                .find(|build| {
                    vercmp(build.version.as_str(), installed) == Ordering::Greater
                        && !reports[build.version.as_str()]
                            .iter()
                            .any(|&number| is_open(number, night.at))
                })?;
            Some((
                (night.at.as_second() - first.offered.as_second()) / DAY,
                night.date(),
            ))
        })
        .max();
    let (_, _, longest_gap) = gap_figures(&gaps(&YEAR));
    let bound = i64::from(rules.boot_wait_days()) + longest_gap;
    assert!(
        longest.is_some_and(|(days, _)| days <= bound),
        "{longest:?}"
    );
}

/// The night three new ways to start the machine came at once, and one of
/// them did not boot.
#[test]
fn on_2026_12_04_every_new_boot_build_waits() {
    let night = YEAR
        .iter()
        .find(|night| night.date() == date(2026, 12, 4))
        .expect("the night is replayed");
    for (name, version) in [
        ("linux-cachyos", "7.3.7-2"),
        ("linux-cachyos-lts", "6.18.66-2"),
        ("nvidia-utils", "620.85.02-1"),
    ] {
        let entry = night.plan.package(name).expect("it is offered");
        assert_eq!(entry.package.version, version);
        assert!(
            night.at.as_second() - entry.package.build_date < 2 * DAY,
            "{name} {version} is under two days old"
        );
        let Status::Hold { reason } = &entry.status else {
            panic!("{name} {version} installs");
        };
        if name == "linux-cachyos" {
            assert_eq!(
                reason,
                &HoldReason::ReportedBootBuild {
                    reports: vec![1199]
                }
            );
        } else {
            assert!(
                matches!(reason, HoldReason::NewBootBuild { .. }),
                "{name} {version} waits by age, not {reason:?}"
            );
        }
        assert!(
            YEAR.iter().all(|night| night.installed[name] != version),
            "{name} {version} never installs"
        );
    }
}

/// Each kernel and driver build the rules read a tracker issue as a report
/// against, whenever the issue was open: the build, the issue, and the
/// days from the build reaching the repositories to the issue.
fn reports(rules: &Rules) -> Vec<(String, u64, i64)> {
    let mut reports = Vec::new();
    for package in CORPUS
        .packages
        .iter()
        .filter(|package| package.kernel || package.name == "nvidia-utils")
    {
        for build in &package.builds {
            for number in machine::reports(rules, &CORPUS, package, build) {
                let issue = issue(number);
                reports.push((
                    format!("{} {}", package.name, build.version),
                    number,
                    (issue.opened.as_second() - build.offered.as_second()) / DAY,
                ));
            }
        }
    }
    reports
}

/// Whether the tracker's issue `number` was open at `at`.
fn is_open(number: u64, at: Timestamp) -> bool {
    let issue = issue(number);
    issue.opened <= at && issue.closed.is_none_or(|closed| at < closed)
}

fn issue(number: u64) -> &'static corpus::Issue {
    CORPUS
        .tracker
        .issues
        .iter()
        .find(|issue| issue.number == number)
        .expect("the issue is in the tracker")
}

/// Every report the rules read in the tracker's titles, as (build, issue,
/// days from the build to the issue). 44 of these 54 came within the 14
/// days a boot build waits. A title naming a series, as #843's "7.0.x",
/// names the builds of it out when the issue was opened. A title that names
/// a build only to clear it is no report of it: #940's "LTS 6.18.38
/// unaffected", #1007's "LTS and 7.1.8 work", #1103's "LTS 6.18.55 works"
/// and #1177's "(7.3.5 OK)".
const REPORTS: [(&str, u64, i64); 54] = [
    ("linux-cachyos 6.17.3-2", 588, 0),
    ("linux-cachyos 6.17.4-1", 597, 4),
    ("linux-cachyos 6.17.8-1", 655, 38),
    ("linux-cachyos 6.19.0-1", 720, 10),
    ("linux-cachyos 6.19.1-1", 720, 4),
    ("linux-cachyos 6.19.2-1", 720, 4),
    ("linux-cachyos 6.19.3-1", 720, 1),
    ("linux-cachyos 6.19.9-1", 774, 1),
    ("linux-cachyos 6.19.10-1", 791, 8),
    ("linux-cachyos 7.0.0-1", 831, 16),
    ("linux-cachyos 7.0.0-1", 843, 25),
    ("linux-cachyos 7.0.1-1", 831, 8),
    ("linux-cachyos 7.0.1-1", 843, 16),
    ("linux-cachyos 7.0.2-1", 831, 3),
    ("linux-cachyos 7.0.2-1", 843, 12),
    ("linux-cachyos 7.0.2-2", 831, 2),
    ("linux-cachyos 7.0.2-2", 843, 10),
    ("linux-cachyos 7.0.3-1", 843, 8),
    ("linux-cachyos 7.0.4-1", 843, 2),
    ("linux-cachyos 7.0.4-2", 843, 1),
    ("linux-cachyos 7.0.5-1", 843, 1),
    ("linux-cachyos 7.1.1-2", 905, 9),
    ("linux-cachyos 7.1.3-1", 940, 18),
    ("linux-cachyos 7.1.3-2", 940, 15),
    ("linux-cachyos 7.1.4-1", 940, 4),
    ("linux-cachyos 7.1.4-2", 940, 2),
    ("linux-cachyos 7.1.8-1", 974, 1),
    ("linux-cachyos 7.2.0-1", 992, 1),
    ("linux-cachyos 7.2.0-1", 1007, 8),
    ("linux-cachyos 7.2.0-1", 1010, 10),
    ("linux-cachyos 7.2.1-1", 1010, 3),
    ("linux-cachyos 7.2.2-1", 1007, 0),
    ("linux-cachyos 7.2.2-1", 1010, 2),
    ("linux-cachyos 7.2.5-1", 1054, 4),
    ("linux-cachyos 7.2.6-1", 1117, 43),
    ("linux-cachyos 7.2.9-2", 1085, 9),
    ("linux-cachyos 7.2.11-1", 1117, 14),
    ("linux-cachyos 7.3.0-2", 1108, 4),
    ("linux-cachyos 7.3.0-3", 1108, 2),
    ("linux-cachyos 7.3.0-4", 1103, 0),
    ("linux-cachyos 7.3.0-4", 1108, 2),
    ("linux-cachyos 7.3.1-1", 1127, 5),
    ("linux-cachyos 7.3.1-2", 1127, -2),
    ("linux-cachyos 7.3.4-1", 1154, 4),
    ("linux-cachyos 7.3.6-1", 1177, 4),
    ("linux-cachyos 7.3.6-1", 1199, 10),
    ("linux-cachyos 7.3.6-3", 1177, 1),
    ("linux-cachyos 7.3.6-3", 1199, 7),
    ("linux-cachyos 7.3.7-1", 1214, 5),
    ("linux-cachyos 7.3.7-2", 1199, 1),
    ("linux-cachyos 7.3.7-2", 1214, 4),
    ("linux-cachyos-lts 6.12.58-1", 655, 38),
    ("linux-cachyos-lts 6.18.19-1", 774, 1),
    ("nvidia-utils 610.43.03-1", 940, 15),
];

/// What the clearing phrases clear: the reports read without them that
/// are not read with them. Each was checked by hand, so a phrase that comes
/// to clear a real report shows here.
#[test]
fn the_clearing_phrases_clear_only_what_was_checked() {
    let mut table: toml::Table = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/rules.toml"
    ))
    .parse()
    .expect("the shipped rules are TOML");
    let tracker = table
        .get_mut("boot")
        .and_then(|boot| boot.get_mut("tracker"))
        .and_then(toml::Value::as_table_mut)
        .expect("the shipped rules have [boot.tracker]");
    tracker.insert(
        "clearing_phrases".to_owned(),
        toml::Value::Array(Vec::new()),
    );
    let without_clearing = Rules::deserialize(table).expect("the rules are valid");

    let cleared: Vec<(String, u64)> = reports(&without_clearing)
        .into_iter()
        .filter(|(build, number, _)| {
            !REPORTS
                .iter()
                .any(|report| report.0 == build && report.1 == *number)
        })
        .map(|(build, number, _)| (build, number))
        .collect();

    assert_eq!(
        cleared,
        [
            ("linux-cachyos 7.1.8-1".to_owned(), 1007),
            ("linux-cachyos 7.3.5-1".to_owned(), 1177),
            ("linux-cachyos 7.3.5-2".to_owned(), 1177),
            ("linux-cachyos-lts 6.18.38-1".to_owned(), 940),
            ("linux-cachyos-lts 6.18.38-2".to_owned(), 940),
            ("linux-cachyos-lts 6.18.55-1".to_owned(), 1103),
            ("linux-cachyos-lts 6.18.55-2".to_owned(), 1103),
        ]
    );
}

/// The rules never install a kernel or driver build while an open issue in
/// the tracker reports that it does not boot. The machine installed 6
/// builds before a report named them, each more than 14 days after the
/// build: the wait can only catch what is reported within it. 7.0.0-1 and
/// 7.0.1-1 installed before #843 named the 7.0 series, #831 having closed
/// the day it opened. 7.1.3-2 and NVIDIA's 610.43.03-1 installed on
/// 2026-07-22, a day before #940 named them, 15 days after their builds.
/// #1117 named 7.2.6-1 43 days after its build.
#[test]
fn no_build_installs_while_a_report_names_it() {
    let reports = reports(&Rules::default());
    let pinned: Vec<(String, u64, i64)> = REPORTS
        .iter()
        .map(|&(build, number, after)| (build.to_owned(), number, after))
        .collect();
    assert_eq!(reports, pinned);
    assert_eq!(reports.iter().filter(|report| report.2 < 14).count(), 44);
    for night in YEAR.iter() {
        for (name, version) in night.installs() {
            let build = format!("{name} {version}");
            for (_, number, _) in reports.iter().filter(|report| report.0 == build) {
                assert!(
                    !is_open(*number, night.at),
                    "{build} installs on {} while #{number} is open",
                    night.date()
                );
            }
        }
    }
    let before_reports: Vec<&str> = REPORTS
        .iter()
        .filter(|(build, number, _)| {
            YEAR.iter().any(|night| {
                night.at < issue(*number).opened
                    && night
                        .installs()
                        .any(|(name, version)| *build == format!("{name} {version}"))
            })
        })
        .map(|(build, _, _)| *build)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(
        before_reports,
        [
            "linux-cachyos 7.0.0-1",
            "linux-cachyos 7.0.1-1",
            "linux-cachyos 7.1.3-1",
            "linux-cachyos 7.1.3-2",
            "linux-cachyos 7.2.6-1",
            "nvidia-utils 610.43.03-1",
        ]
    );
}
