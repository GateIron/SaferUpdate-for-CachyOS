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
//!
//! The news since 2018 is replayed too, in `news`.

mod blocked_nights;
mod corpus;
mod machine;
mod news;
mod news_corpus;
mod recorded;

use alpm::vercmp;
use corpus::Corpus;
use jiff::Timestamp;
use jiff::civil::{Date, date};
use machine::{EVERYTHING_ELSE, Night, nights, replay};
use recorded::ARCHIVED_BUILDS;
use saferupdate_core::plan::{HoldReason, Plan, Status};
use saferupdate_core::planner::Pick;
use saferupdate_core::rules::Rules;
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
    as_recorded("decisions.txt", &decisions(&YEAR));
}

/// Fails unless `text` is what the file `name` beside this one records;
/// writes it there first with `SAFERUPDATE_WRITE_REPLAY` set.
fn as_recorded(name: &str, text: &str) {
    let path = format!("{DIR}/{name}");
    if env::var_os("SAFERUPDATE_WRITE_REPLAY").is_some() {
        fs::write(&path, text).expect("the record is written");
    }
    let recorded = fs::read_to_string(&path).unwrap_or_default();
    if let Some((line, (recorded, now))) = recorded
        .lines()
        .chain(std::iter::repeat(""))
        .zip(text.lines().chain(std::iter::repeat("")))
        .take(recorded.lines().count().max(text.lines().count()))
        .enumerate()
        .find(|(_, (recorded, now))| recorded != now)
    {
        panic!(
            "tests/replay/{name} differs at line {}:\n  recorded: {recorded}\n  now:      \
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
                "{} {}, an earlier build",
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

/// With what it needs and the rest of its set, and nothing else.
#[test]
fn what_can_be_picked_installs_the_first_night_it_waits() {
    let mut seen = BTreeSet::new();
    let mut tried = 0;
    for (at, night) in YEAR.iter().enumerate() {
        for entry in night.plan.packages() {
            let package = &entry.package;
            let waits = entry.status != Status::Install;
            if !waits || !seen.insert((&package.name, &package.version)) {
                continue;
            }
            let together = with_what_it_needs(&night.plan, &package.name);
            let picks = together
                .iter()
                .map(|name| Pick {
                    name: (*name).to_owned(),
                    version: night.plan.package(name).unwrap().package.version.clone(),
                    told_waits: true,
                })
                .collect();
            let plan = machine::picked(&CORPUS, &Rules::default(), &YEAR, at, picks);
            let installs = |name: &str| plan.package(name).unwrap().status == Status::Install;
            let case = format!(
                "{}: {} {}, picked with {together:?}",
                night.date(),
                package.name,
                package.version
            );
            assert_eq!(
                installs(&package.name),
                entry.picking.may_be_picked,
                "{case}"
            );
            for other in plan.packages().iter().map(|entry| &*entry.package.name) {
                let expected = together.contains(other);
                let installs = installs(other);
                assert!(!installs || expected, "{other} installs on {case}");
                assert!(
                    installs || !expected || !entry.picking.may_be_picked,
                    "{other} waits on {case}"
                );
            }
            tried += 1;
        }
    }
    assert!(tried > 500, "only {tried} were tried");
}

/// With what the plan says it installs with, and nothing else.
#[test]
fn each_older_build_that_waits_installs_the_first_night_when_picked() {
    let mut seen = BTreeSet::new();
    let mut tried = 0;
    for (at, night) in YEAR.iter().enumerate() {
        for group in night.plan.upcoming() {
            let mut picks: BTreeSet<(String, String)> = group
                .builds
                .iter()
                .map(|entry| (entry.build.name.clone(), entry.build.version.clone()))
                .collect();
            if !seen.insert(picks.clone()) {
                continue;
            }
            for name in &group.with {
                let offered = &night.plan.package(name).unwrap().package;
                picks.insert((name.clone(), offered.version.clone()));
            }
            let told = picks.iter().map(|(name, version)| Pick {
                name: name.clone(),
                version: version.clone(),
                told_waits: true,
            });
            let plan = machine::picked(&CORPUS, &Rules::default(), &YEAR, at, told.collect());
            assert_eq!(installs(&plan), picks, "{}", night.date());
            tried += 1;
        }
    }
    assert!(tried > 100, "only {tried} were tried");
}

/// Every build that installs with `plan`, by name and version.
fn installs(plan: &Plan) -> BTreeSet<(String, String)> {
    let packages = plan.packages().iter();
    packages
        .filter(|entry| entry.status == Status::Install)
        .map(|entry| &entry.package)
        .map(|package| (package.name.clone(), package.version.clone()))
        .chain(
            plan.archived()
                .iter()
                .map(|entry| (entry.build.name.clone(), entry.build.version.clone())),
        )
        .collect()
}

/// The window installs all that is ready by naming it.
#[test]
fn what_is_ready_installs_the_same_when_picked() {
    let mut tried = 0;
    for (at, night) in YEAR.iter().enumerate() {
        let ready = installs(&night.plan);
        if ready.is_empty() {
            continue;
        }
        let picks = ready.iter().map(|(name, version)| Pick {
            name: name.clone(),
            version: version.clone(),
            told_waits: false,
        });
        let plan = machine::picked(&CORPUS, &Rules::default(), &YEAR, at, picks.collect());
        assert_eq!(installs(&plan), ready, "{}", night.date());
        tried += 1;
    }
    assert!(tried > 300, "only {tried} were tried");
}

/// `name` with the updates `plan` says must install with it.
fn with_what_it_needs<'p>(plan: &'p Plan, name: &'p str) -> BTreeSet<&'p str> {
    let mut together = BTreeSet::new();
    let mut queue = vec![name];
    while let Some(name) = queue.pop() {
        if !together.insert(name) {
            continue;
        }
        let entry = plan.package(name).unwrap();
        queue.extend(entry.picking.needs.iter().map(String::as_str));
        let sets = plan.sets().iter().map(|set| &set.packages);
        let set = sets.filter(|set| set.iter().any(|member| member == name));
        queue.extend(set.flatten().map(String::as_str));
    }
    together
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
/// planner: 149 installs, 2.45 days apart on average (362 over 148) and 24
/// at most. The count blocked from each upload to Arch's archive, testing
/// included, where the planner counts from when each release was offered.
#[test]
fn the_same_packages_holding_everything_through_the_planner() {
    let rules = Rules::layered(
        include_str!("whole-update-rules.toml"),
        Path::new("/dev/null"),
    )
    .expect("the rules read");
    let year = replay(&CORPUS, &rules, &nights(FIRST_NIGHT, LAST_NIGHT));
    assert_eq!(install_nights(&year).len(), 149);
    assert_eq!(gap_figures(&gaps(&year)), (148, 362, 24));
}

/// Under the rules as shipped, a release of the desktop, systemd or
/// mkinitcpio holds back only itself and what depends on it, so something
/// installs on 340 of the 366 nights, 1.07 days apart on average (363 over
/// 339) and 8 at most. What still holds everything is a new series of glibc,
/// on 25 nights.
#[test]
fn only_glibc_holds_everything() {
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
    assert_eq!(install_nights(&YEAR).len(), 340);
    assert_eq!(gap_figures(&gaps(&YEAR)), (339, 363, 8));
    assert_eq!(everything_waits, 25);
}

/// Packages the shipped rules watch, each with how many parts of its
/// version make a series.
const WATCHED: [(&str, usize); 10] = [
    ("qt6-base", 2),
    ("qt6-declarative", 2),
    ("kcoreaddons", 2),
    ("plasma-workspace", 2),
    ("kwin", 2),
    ("plasma-login-manager", 2),
    ("mesa", 2),
    ("glibc", 2),
    ("systemd", 1),
    ("mkinitcpio", 1),
];

/// On a machine that updates nightly, one that does once a week, and one
/// left off for nine months.
#[test]
fn nothing_installs_before_it_has_been_out_its_wait() {
    let series = |version: &str, parts: usize| {
        let version = version.split_once(':').map_or(version, |(_, rest)| rest);
        version
            .split(['.', '-', '+'])
            .take(parts)
            .collect::<Vec<_>>()
            .join(".")
    };
    let weekly = nights(FIRST_NIGHT, LAST_NIGHT).into_iter().step_by(7);
    let mut left_off = nights(date(2026, 9, 9), LAST_NIGHT);
    left_off.insert(0, YEAR[0].at);
    let years = [
        &*YEAR,
        &replay(&CORPUS, &Rules::default(), &weekly.collect::<Vec<_>>()),
        &replay(&CORPUS, &Rules::default(), &left_off),
    ];

    for year in years {
        let (mut new_series, mut boot_builds) = (0, 0);
        for pair in year.windows(2) {
            let (before, night) = (&pair[0], &pair[1]);
            for (name, version) in night.installs() {
                let Some(package) = CORPUS.packages.iter().find(|package| package.name == name)
                else {
                    continue;
                };
                let out_for = |release: &dyn Fn(&str) -> bool| {
                    let first = package.builds.iter().find(|build| release(&build.version));
                    night.at.as_second() - first.expect("a build").offered.as_second()
                };
                if package.kernel || name == "nvidia-utils" {
                    boot_builds += 1;
                    let out = out_for(&|build| build == version);
                    let pkgver = |build: &str| build.rsplit_once('-').map(|(v, _)| v.to_owned());
                    let version_out = out_for(&|build| pkgver(build) == pkgver(version));
                    let own_wait = if version_out > out { 7 } else { 14 };
                    assert!(
                        out >= own_wait * DAY && version_out >= 14 * DAY,
                        "{name} {version} on {}",
                        night.date()
                    );
                }
                let watched = WATCHED.iter().find(|(watched, _)| *watched == name);
                if let Some(&(_, parts)) = watched {
                    let new = series(version, parts);
                    if new != series(&before.installed[name], parts) {
                        new_series += 1;
                        let out = out_for(&|build| series(build, parts) == new);
                        assert!(out >= 7 * DAY, "{name} {version} on {}", night.date());
                    }
                }
            }
        }
        assert!(new_series >= WATCHED.len() / 2 && boot_builds >= 3);
    }
}

/// What it keeps while it waits installs as the archive's builds do.
#[test]
fn a_machine_whose_repositories_have_no_archive_installs_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rules.toml");
    fs::write(&path, "[boot.archive]\nrepositories = []\n").unwrap();
    let rules = Rules::with_overrides(&path).unwrap();
    let year = replay(&CORPUS, &rules, &nights(FIRST_NIGHT, LAST_NIGHT));
    let installs = |year: &[Night]| -> Vec<(Date, String)> {
        year.iter()
            .flat_map(|night| {
                let mut names: Vec<_> = night
                    .installs()
                    .map(|(name, version)| (night.date(), format!("{name} {version}")))
                    .collect();
                names.sort();
                names
            })
            .collect()
    };
    let kernels = installs(&year)
        .iter()
        .filter(|(_, build)| build.starts_with("linux-cachyos "))
        .count();
    assert!(kernels > 40, "{kernels}");
    assert_eq!(installs(&year), installs(&YEAR));
}

/// How long the machine went without a newer kernel it could have had: one
/// in the repositories or among the archive's last three, with no open
/// report naming it, counted from when it was offered. It waits its 14 days,
/// and a series of glibc can hold everything until the next install, at
/// most 8 days later, so 22 at most. A walkback that
/// left the driver's 32-bit libraries behind, which need its exact version,
/// would take longer. Builds an open report names wait while it is open,
/// which this leaves out.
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
/// days from the build to the issue). 46 of these 61 came within the 14
/// days a boot build waits. A title naming a series, as #843's "7.0.x",
/// names the builds of it out when the issue was opened. A title reports
/// every build it names, even one it says works: #940's "LTS 6.18.38
/// unaffected", #1007's "LTS and 7.1.8 work", #1103's "LTS 6.18.55 works"
/// and #1177's "(7.3.5 OK)".
const REPORTS: [(&str, u64, i64); 61] = [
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
    ("linux-cachyos 7.1.8-1", 1007, 18),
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
/// the tracker reports that it does not boot. The machine installed 10
/// builds before a report named them, each more than 14 days after the
/// build: the wait can only catch what is reported within it. 7.0.0-1
/// and 7.0.1-1 installed before #843 named the 7.0 series, #831 having closed
/// the day it opened. 7.1.3-2 and NVIDIA's 610.43.03-1 installed on
/// 2026-07-22, a day before #940 named them with lts 6.18.38, 15 days
/// after their builds. 7.1.8-1 installed before #1007 named it, lts
/// 6.18.55-1 before #1103, and #1117 named 7.2.6-1 43 days after its build.
#[test]
fn no_build_installs_while_a_report_names_it() {
    let reports = reports(&Rules::default());
    let pinned: Vec<(String, u64, i64)> = REPORTS
        .iter()
        .map(|&(build, number, after)| (build.to_owned(), number, after))
        .collect();
    assert_eq!(reports, pinned);
    assert_eq!(reports.iter().filter(|report| report.2 < 14).count(), 46);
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
            "linux-cachyos 7.1.8-1",
            "linux-cachyos 7.2.6-1",
            "linux-cachyos-lts 6.18.38-1",
            "linux-cachyos-lts 6.18.38-2",
            "linux-cachyos-lts 6.18.55-1",
            "nvidia-utils 610.43.03-1",
        ]
    );
}
