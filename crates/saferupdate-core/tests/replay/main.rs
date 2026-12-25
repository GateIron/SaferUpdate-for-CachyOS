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
use jiff::civil::{Date, date};
use machine::{EVERYTHING_ELSE, Night, nights, replay};
use saferupdate_core::plan::{HoldReason, Status};
use saferupdate_core::rules::Rules;
use std::cmp::Ordering;
use std::collections::BTreeMap;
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
        installs.extend(
            night
                .plan
                .archived()
                .iter()
                .map(|build| format!("{} {} from the archive", build.name, build.version)),
        );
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

/// How long the machine went without a newer kernel that was in the
/// repositories, counted from the first one offered. The longest was 71
/// days, from 2026-07-08 to 2026-09-17: #940 held NVIDIA's 610.43.03 and
/// every kernel built for it, and once 610.57.04 qualified, on 2026-08-17,
/// the walkback still found no kernel. It moves only packages that wait,
/// and that driver waited only because the installed module needed the old
/// one, so the archived kernel built for it (7.1.6-1, qualified the same
/// day) did not fit.
#[test]
fn how_long_the_kernel_goes_without_a_newer_build() {
    let package = CORPUS
        .packages
        .iter()
        .find(|package| package.name == "linux-cachyos")
        .expect("the kernel is in the corpus");
    let longest = YEAR
        .iter()
        .filter_map(|night| {
            let installed = &night.installed[&package.name];
            let next = package
                .builds
                .iter()
                .skip_while(|build| &build.version != installed)
                .nth(1)?;
            (next.offered <= night.at).then(|| {
                (
                    (night.at.as_second() - next.offered.as_second()) / DAY,
                    night.date(),
                )
            })
        })
        .max();
    assert_eq!(longest, Some((71, date(2026, 9, 17))));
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
fn reports() -> Vec<(String, u64, i64)> {
    let rules = Rules::default();
    let mut reports = Vec::new();
    for package in CORPUS
        .packages
        .iter()
        .filter(|package| package.kernel || package.name == "nvidia-utils")
    {
        for build in &package.builds {
            for number in machine::reports(&rules, &CORPUS, package, build) {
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

fn issue(number: u64) -> &'static corpus::Issue {
    CORPUS
        .tracker
        .issues
        .iter()
        .find(|issue| issue.number == number)
        .expect("the issue is in the tracker")
}

/// Every report the rules read in the tracker's titles, as (build, issue,
/// days from the build to the issue). 30 of these 42 came within the 14
/// days a boot build waits. Some name a build only to say it works: #940
/// says LTS 6.18.38 is unaffected, #1103 that LTS 6.18.55 works.
const REPORTS: [(&str, u64, i64); 42] = [
    ("linux-cachyos 6.17.3-2", 588, 0),
    ("linux-cachyos 6.17.4-1", 597, 4),
    ("linux-cachyos 6.17.8-1", 655, 38),
    ("linux-cachyos 6.19.9-1", 774, 1),
    ("linux-cachyos 6.19.10-1", 791, 8),
    ("linux-cachyos 7.0.2-1", 831, 3),
    ("linux-cachyos 7.0.2-2", 831, 2),
    ("linux-cachyos 7.1.1-2", 905, 9),
    ("linux-cachyos 7.1.3-1", 940, 18),
    ("linux-cachyos 7.1.3-2", 940, 15),
    ("linux-cachyos 7.1.4-1", 940, 4),
    ("linux-cachyos 7.1.4-2", 940, 2),
    ("linux-cachyos 7.1.8-1", 974, 1),
    ("linux-cachyos 7.1.8-1", 1007, 18),
    ("linux-cachyos 7.2.0-1", 992, 1),
    ("linux-cachyos 7.2.0-1", 1007, 8),
    ("linux-cachyos 7.2.2-1", 1007, 0),
    ("linux-cachyos 7.2.2-1", 1010, 2),
    ("linux-cachyos 7.2.5-1", 1054, 4),
    ("linux-cachyos 7.2.6-1", 1117, 43),
    ("linux-cachyos 7.2.9-2", 1085, 9),
    ("linux-cachyos 7.2.11-1", 1117, 14),
    ("linux-cachyos 7.3.0-4", 1103, 0),
    ("linux-cachyos 7.3.1-1", 1127, 5),
    ("linux-cachyos 7.3.1-2", 1127, -2),
    ("linux-cachyos 7.3.4-1", 1154, 4),
    ("linux-cachyos 7.3.5-1", 1177, 10),
    ("linux-cachyos 7.3.5-2", 1177, 9),
    ("linux-cachyos 7.3.6-1", 1177, 4),
    ("linux-cachyos 7.3.6-1", 1199, 10),
    ("linux-cachyos 7.3.6-3", 1177, 1),
    ("linux-cachyos 7.3.6-3", 1199, 7),
    ("linux-cachyos 7.3.7-1", 1214, 5),
    ("linux-cachyos 7.3.7-2", 1199, 1),
    ("linux-cachyos 7.3.7-2", 1214, 4),
    ("linux-cachyos-lts 6.12.58-1", 655, 38),
    ("linux-cachyos-lts 6.18.19-1", 774, 1),
    ("linux-cachyos-lts 6.18.38-1", 940, 16),
    ("linux-cachyos-lts 6.18.38-2", 940, 15),
    ("linux-cachyos-lts 6.18.55-1", 1103, 20),
    ("linux-cachyos-lts 6.18.55-2", 1103, 15),
    ("nvidia-utils 610.43.03-1", 940, 15),
];

/// The rules never install a kernel or driver build while an open issue in
/// the tracker reports that it does not boot. The machine installed 4
/// builds before their report was filed, each more than 14 days after the
/// build: the wait can only catch what is reported within it.
#[test]
fn no_build_installs_while_a_report_names_it() {
    let reports = reports();
    let pinned: Vec<(String, u64, i64)> = REPORTS
        .iter()
        .map(|&(build, number, after)| (build.to_owned(), number, after))
        .collect();
    assert_eq!(reports, pinned);
    assert_eq!(reports.iter().filter(|report| report.2 < 14).count(), 30);
    for night in YEAR.iter() {
        for (name, version) in night.installs() {
            let build = format!("{name} {version}");
            for (_, number, _) in reports.iter().filter(|report| report.0 == build) {
                let issue = issue(*number);
                let open =
                    issue.opened <= night.at && issue.closed.is_none_or(|closed| night.at < closed);
                assert!(
                    !open,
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
        .collect();
    assert_eq!(
        before_reports,
        [
            "linux-cachyos 7.1.3-1",
            "linux-cachyos 7.2.6-1",
            "linux-cachyos-lts 6.18.38-1",
            "linux-cachyos-lts 6.18.55-1",
        ]
    );
}
