// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What is very unlikely to break, tested every week.

use super::*;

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
                .map(|name| {
                    let version = &night.plan.package(name).unwrap().package.version;
                    pick_from(&night.plan, name, version)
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
            reasons: Vec::new(),
            provider: None,
        });
        let plan = machine::picked(&CORPUS, &Rules::default(), &YEAR, at, picks.collect());
        assert_eq!(installs(&plan), ready, "{}", night.date());
        tried += 1;
    }
    assert!(tried > 300, "only {tried} were tried");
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
            let told = picks
                .iter()
                .map(|(name, version)| pick_from(&night.plan, name, version));
            let plan = machine::picked(&CORPUS, &Rules::default(), &YEAR, at, told.collect());
            assert_eq!(installs(&plan), picks, "{}", night.date());
            tried += 1;
        }
    }
    assert!(tried > 100, "only {tried} were tried");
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

/// The kernel waits its days, and a series of glibc can hold everything until
/// the next install after that. A newer kernel it could have had is one in
/// the repositories or among the archive's last three, with no open report
/// naming it.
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

/// A release of the desktop, systemd or mkinitcpio holds back only itself and
/// what depends on it.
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

/// The count above blocks from each upload to Arch's archive, testing
/// included; the planner counts from when each release was offered.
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

/// Counted without the planner, so only a change to the corpus moves these.
#[test]
fn blocking_the_whole_update_on_every_release_gives_160_updates() {
    let counted = blocked_nights::measure(&CORPUS, &nights(FIRST_NIGHT, LAST_NIGHT));
    assert_eq!(counted.blocked, 206);
    assert_eq!(counted.longest_blocked, 17);
    assert_eq!(gap_figures(&counted.gaps), (159, 364, 18));
}
