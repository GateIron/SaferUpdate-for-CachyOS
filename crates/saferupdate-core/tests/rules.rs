// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The hold rules on small made-up machines, through the real libalpm, with
//! recorded answers from the tracker and the archives: each test is one way
//! an update has broken machines, or one way the rules must not overreach.

mod support;

use saferupdate_core::kept::{Kept, KeptBuild};
use saferupdate_core::learned::LearnedNeed;
use saferupdate_core::offered::FirstOffered;
use saferupdate_core::plan::{ArchivedBuild, HoldReason, Plan, Status};
use saferupdate_core::planner::{KernelFiles, Local, Pick};
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{Acknowledged, NewsItem};
use support::{Machine, Pkg, Recorded, days_ago, foreign, holds, installs, pkg, rules_with};

const DAY: i64 = 86_400;

fn waits_for(plan: &Plan, name: &str) -> String {
    match holds(plan, name) {
        HoldReason::SameSource { waits_for }
        | HoldReason::SameGroup { waits_for, .. }
        | HoldReason::DependsOnHeld { waits_for, .. }
        | HoldReason::NeededByHeld { waits_for, .. }
        | HoldReason::EverythingWaits { waits_for } => waits_for.clone(),
        other => panic!("{name} should wait for another package, but waits because {other}"),
    }
}

fn held_names(plan: &Plan) -> Vec<&str> {
    plan.packages()
        .iter()
        .filter(|entry| matches!(entry.status, Status::Hold { .. }))
        .map(|entry| entry.package.name.as_str())
        .collect()
}

// --- Releases: what waits with a release that waits.

/// KDE Frameworks and apps, a browser and its libraries, and gcc's and
/// systemd's split packages, with those named in `upgraded` offered newer
/// than installed.
fn desktop(upgraded: &[&str]) -> Machine {
    let packages = [
        pkg("kcoreaddons", "6.33.0-1")
            .group("kf6")
            .depends("glibc")
            .depends("qt6-base")
            .provides("libKF6CoreAddons.so=6-64"),
        pkg("ki18n", "6.33.0-1").group("kf6").depends("qt6-base"),
        pkg("kio", "6.33.0-1").group("kf6").depends("kcoreaddons"),
        pkg("dolphin", "26.12.0-1")
            .group("kde-applications")
            .group("kde-system")
            .depends("kio"),
        pkg("okular", "26.12.0-1")
            .group("kde-applications")
            .depends("libKF6CoreAddons.so=6-64"),
        pkg("kate", "26.12.0-1")
            .group("kde-applications")
            .depends("kxmlgui"),
        pkg("krita", "6.0-1").depends("kcoreaddons>=6.33"),
        pkg("firefox", "148-1").depends("gtk3").depends("ffmpeg"),
        pkg("gtk3", "1-2").depends("glibc"),
        pkg("ffmpeg", "8-2").depends("glibc"),
        pkg("libgcc", "16.1-1").base("gcc").depends("glibc"),
        pkg("libstdc++", "16.1-1").base("gcc").depends("libgcc"),
        pkg("systemd", "263-1")
            .base("systemd")
            .depends("systemd-libs"),
        pkg("systemd-libs", "263-1")
            .base("systemd")
            .depends("glibc"),
    ];
    let mut installed: Vec<Pkg> = [
        pkg("kcoreaddons", "6.32.0-1").provides("libKF6CoreAddons.so=6-64"),
        pkg("ki18n", "6.32.0-1"),
        pkg("kio", "6.32.0-1"),
        pkg("dolphin", "26.08.3-1"),
        pkg("okular", "26.08.3-1"),
        pkg("kate", "26.08.3-1"),
        pkg("krita", "5.9-1"),
        pkg("firefox", "147-1"),
        pkg("gtk3", "1-1"),
        pkg("ffmpeg", "8-1"),
        pkg("libgcc", "16.0-1").base("gcc"),
        pkg("libstdc++", "16.0-1").base("gcc"),
        pkg("systemd", "262.3-1").base("systemd"),
        pkg("systemd-libs", "262.3-1").base("systemd"),
    ]
    .into_iter()
    .collect();
    let foundations = [
        pkg("glibc", "2.44-1"),
        pkg("qt6-base", "6.12.1-1"),
        pkg("kxmlgui", "6.32.0-1"),
    ];
    installed.extend(foundations.clone());
    let offered = packages
        .into_iter()
        .map(|package| {
            if upgraded.contains(&package.name()) {
                package
            } else {
                installed
                    .iter()
                    .find(|old| old.name() == package.name())
                    .unwrap()
                    .clone()
            }
        })
        .chain(foundations)
        .collect::<Vec<_>>();
    Machine::new().installed(installed).repo("extra", offered)
}

const EVERYTHING: [&str; 14] = [
    "kcoreaddons",
    "ki18n",
    "kio",
    "dolphin",
    "okular",
    "kate",
    "krita",
    "firefox",
    "gtk3",
    "ffmpeg",
    "libgcc",
    "libstdc++",
    "systemd",
    "systemd-libs",
];

#[test]
fn a_wait_lasts_its_days_from_the_release_to_the_second() {
    let ends = days_ago(3) + 7 * DAY;
    let machine = desktop(&EVERYTHING).published("kcoreaddons", days_ago(3));
    let held = |moment: i64| {
        let rules = Rules::default();
        let plan = machine.plan_at(&rules, &mut Recorded::new(), &mut Local::default(), moment);
        held_names(&plan).contains(&"kcoreaddons")
    };

    assert!(held(ends - 1));
    assert!(!held(ends));
}

#[test]
fn a_frameworks_release_holds_its_release_and_what_is_built_on_it() {
    let plan = desktop(&EVERYTHING)
        .published("kcoreaddons", days_ago(3))
        .plan_with(&Rules::default(), &mut Recorded::new());

    assert_eq!(
        held_names(&plan),
        [
            "dolphin",
            "kate",
            "kcoreaddons",
            "ki18n",
            "kio",
            "krita",
            "okular"
        ]
    );
    assert_eq!(
        holds(&plan, "kcoreaddons"),
        &HoldReason::NewSeries {
            series: "6.33".to_owned(),
            qualifies: days_ago(3) + 7 * DAY,
        }
    );
    // Its release, by group.
    assert_eq!(
        holds(&plan, "ki18n"),
        &HoldReason::SameGroup {
            waits_for: "kcoreaddons".to_owned(),
            group: "kf6".to_owned(),
        }
    );
    // Built on it, by soname and by version.
    assert_eq!(
        holds(&plan, "okular"),
        &HoldReason::DependsOnHeld {
            waits_for: "kcoreaddons".to_owned(),
            dependency: "libKF6CoreAddons.so=6-64".to_owned(),
        }
    );
    assert_eq!(
        holds(&plan, "krita"),
        &HoldReason::DependsOnHeld {
            waits_for: "kcoreaddons".to_owned(),
            dependency: "kcoreaddons>=6.33".to_owned(),
        }
    );
    // Built on what waits with it, by name, and that one's release.
    assert_eq!(
        holds(&plan, "dolphin"),
        &HoldReason::DependsOnHeld {
            waits_for: "kio".to_owned(),
            dependency: "kio".to_owned(),
        }
    );
    assert_eq!(waits_for(&plan, "kate"), "okular");
    for name in ["firefox", "gtk3", "ffmpeg", "libgcc", "systemd"] {
        installs(&plan, name);
    }
}

#[test]
fn an_app_that_reaches_it_only_through_a_package_not_upgraded_goes_ahead() {
    let plan = desktop(&["kcoreaddons", "kate", "firefox"])
        .published("kcoreaddons", days_ago(3))
        .plan_with(&Rules::default(), &mut Recorded::new());

    assert_eq!(held_names(&plan), ["kcoreaddons"]);
    installs(&plan, "kate");
    installs(&plan, "firefox");
}

#[test]
fn what_is_built_from_the_same_source_waits_with_it() {
    let plan = desktop(&["systemd", "systemd-libs", "firefox"])
        .published("systemd", days_ago(2))
        .plan_with(&Rules::default(), &mut Recorded::new());

    assert!(matches!(
        holds(&plan, "systemd"),
        HoldReason::NewSeries { .. }
    ));
    assert_eq!(
        holds(&plan, "systemd-libs"),
        &HoldReason::SameSource {
            waits_for: "systemd".to_owned(),
        }
    );
    installs(&plan, "firefox");
}

#[test]
fn a_library_that_waits_holds_what_depends_on_it_not_what_it_depends_on() {
    let rules = rules_with("[releases.packages]\nlibgcc = { series = 2 }\n");

    let plan = desktop(&["libgcc", "libstdc++", "gtk3"])
        .published("libgcc", days_ago(1))
        .plan_with(&rules, &mut Recorded::new());

    assert_eq!(held_names(&plan), ["libgcc", "libstdc++"]);
    installs(&plan, "gtk3");
}

// --- Releases: how long they wait.

/// A framework, something built on it, and a browser with its library.
fn frameworks_and_browser(kcoreaddons: Pkg) -> Machine {
    Machine::new()
        .installed([
            pkg("kcoreaddons", "6.32.0-1"),
            pkg("kio", "6.32.0-1").depends("kcoreaddons"),
            pkg("firefox", "147-1").depends("gtk3"),
            pkg("gtk3", "1-1"),
        ])
        .repo(
            "extra",
            [
                kcoreaddons,
                pkg("kio", "6.33.0-1").depends("kcoreaddons"),
                pkg("firefox", "148-1").depends("gtk3"),
                pkg("gtk3", "1-2"),
            ],
        )
}

#[test]
fn a_new_series_three_days_old_holds_its_set_and_the_rest_goes_ahead() {
    let plan = frameworks_and_browser(pkg("kcoreaddons", "6.33.0-1"))
        .published("kcoreaddons", days_ago(3))
        .plan_with(&Rules::default(), &mut Recorded::new());

    assert_eq!(held_names(&plan), ["kcoreaddons", "kio"]);
    installs(&plan, "firefox");
    installs(&plan, "gtk3");
}

#[test]
fn a_series_nine_days_old_waits_no_more() {
    let plan = frameworks_and_browser(pkg("kcoreaddons", "6.33.0-1"))
        .published("kcoreaddons", days_ago(9))
        .plan_with(&Rules::default(), &mut Recorded::new());

    assert_eq!(held_names(&plan), Vec::<&str>::new());
}

/// The plan made today for a machine with Mesa's build `installed`, whose
/// repository got each of `offered` some days ago and offered it from then
/// until the next. The machine made a plan each of `plans` days ago, with
/// the record kept between them, and makes one today.
fn mesa_offered(installed: &str, offered: &[(&str, i64)], plans: &[i64]) -> Plan {
    let mut local = Local::default();
    plans
        .iter()
        .chain(&[0])
        .map(|&day| {
            let (version, published) = offered
                .iter()
                .rfind(|(_, published)| *published >= day)
                .expect("a build offered that day");
            Machine::new()
                .installed([pkg("mesa", installed)])
                .repo("extra", [pkg("mesa", version)])
                .published("mesa", days_ago(*published))
                .plan_at(
                    &Rules::default(),
                    &mut Recorded::new(),
                    &mut local,
                    days_ago(day),
                )
        })
        .last()
        .expect("a plan")
}

/// Built weeks before, while it was in Arch's testing repositories.
#[test]
fn a_series_waits_from_when_it_reached_its_repository() {
    let out_for = |days| mesa_offered("1:26.0.6-1", &[("1:26.1.0-1", days)], &[]);

    assert_eq!(
        holds(&out_for(6), "mesa"),
        &HoldReason::NewSeries {
            series: "26.1".to_owned(),
            qualifies: days_ago(6) + 7 * DAY,
        }
    );
    installs(&out_for(7), "mesa");
}

#[test]
fn a_series_noticed_late_has_been_out_as_long_as_for_anyone() {
    let plan = mesa_offered("1:26.0.6-1", &[("1:26.1.0-1", 30)], &[]);

    installs(&plan, "mesa");
}

/// Its machine was off while the series was gone.
#[test]
fn a_series_that_comes_back_unseen_is_dated_from_its_return() {
    let builds = [("1:26.1.0-1", 20), ("3:26.1.1-1", 2)];

    assert_eq!(
        holds(&mesa_offered("1:26.0.6-1", &builds, &[19]), "mesa"),
        &HoldReason::NewSeries {
            series: "26.1".to_owned(),
            qualifies: days_ago(2) + 7 * DAY,
        }
    );
}

#[test]
fn a_release_waits_its_own_days_after_its_candidate() {
    let builds = [("1:26.1.0rc1-1", 30), ("1:26.1.0-1", 2)];

    assert_eq!(
        holds(&mesa_offered("1:26.0.6-1", &builds, &[29]), "mesa"),
        &HoldReason::NewSeries {
            series: "26.1".to_owned(),
            qualifies: days_ago(2) + 7 * DAY,
        }
    );
}

/// 0.8.6 kept a candidate's date as its series'.
#[test]
fn a_date_the_old_record_has_for_a_series_is_not_taken() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("first-offered.json");
    let old = format!(r#"{{"mesa":{{"26.1":{{"since":{}}}}}}}"#, days_ago(30));
    std::fs::write(&path, old).unwrap();
    let mut local = Local {
        first_offered: FirstOffered::load(&path),
        ..Local::default()
    };
    assert_eq!(
        local.first_offered.since("mesa", "26.1"),
        Some(days_ago(30))
    );

    let plan = Machine::new()
        .installed([pkg("mesa", "1:26.0.6-1")])
        .repo("extra", [pkg("mesa", "1:26.1.0-1").built(days_ago(2))])
        .plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

    assert!(matches!(holds(&plan, "mesa"), HoldReason::NewSeries { .. }));
}

/// As from a repository whose entries are all dated alike.
#[test]
fn a_date_from_before_the_build_is_not_believed() {
    let plan = Machine::new()
        .installed([pkg("mesa", "1:26.0.6-1")])
        .repo("extra", [pkg("mesa", "1:26.1.0-1").built(days_ago(3))])
        .published("mesa", 1)
        .plan();

    assert_eq!(
        holds(&plan, "mesa"),
        &HoldReason::NewSeries {
            series: "26.1".to_owned(),
            qualifies: days_ago(0) + 7 * DAY,
        }
    );
}

/// Every night, by a repository made afresh each time.
#[test]
fn a_build_dated_again_and_again_waits_once() {
    let mut local = Local::default();
    let mut plan = |day| {
        Machine::new()
            .installed([pkg("mesa", "1:26.1.0-1")])
            .repo("extra", [pkg("mesa", "1:26.1.0-2")])
            .published("mesa", days_ago(day))
            .plan_at(
                &Rules::default(),
                &mut Recorded::new(),
                &mut local,
                days_ago(day),
            )
    };

    assert!(matches!(
        holds(&plan(3), "mesa"),
        HoldReason::NewBuild { .. }
    ));
    installs(&plan(2), "mesa");
}

#[test]
fn a_series_keeps_its_date_through_a_later_build_of_it() {
    let builds = [("1:26.1.0-1", 5), ("1:26.1.1-1", 2)];

    assert_eq!(
        holds(&mesa_offered("1:26.0.6-1", &builds, &[4]), "mesa"),
        &HoldReason::NewSeries {
            series: "26.1".to_owned(),
            qualifies: days_ago(5) + 7 * DAY,
        }
    );
}

/// The database entry's date is left out.
#[test]
fn a_series_its_repository_does_not_date_waits_from_when_it_was_noticed() {
    let machine = Machine::new()
        .installed([pkg("mesa", "1:26.0.6-1")])
        .repo("extra", [pkg("mesa", "1:26.1.0-1")])
        .published("mesa", 0);
    let after = |days| {
        let mut local = Local::default();
        let mut plan = |day| {
            machine.plan_at(
                &Rules::default(),
                &mut Recorded::new(),
                &mut local,
                days_ago(day),
            )
        };
        plan(days);
        plan(0)
    };

    assert_eq!(
        holds(&after(6), "mesa"),
        &HoldReason::NewSeries {
            series: "26.1".to_owned(),
            qualifies: days_ago(6) + 7 * DAY,
        }
    );
    installs(&after(7), "mesa");
}

/// A machine that is on once a week would otherwise wait afresh for each.
#[test]
fn a_build_counts_from_when_it_was_out_though_first_noticed_now() {
    let plan = mesa_offered("1:26.1.0-1", &[("1:26.1.1-1", 2)], &[]);

    installs(&plan, "mesa");
}

#[test]
fn skipping_the_waits_as_chosen_nothing_waits() {
    let plan = frameworks_and_browser(pkg("kcoreaddons", "6.33.0-1"))
        .published("kcoreaddons", days_ago(3))
        .plan_with(&Rules::default().without_time_waits(), &mut Recorded::new());

    assert_eq!(held_names(&plan), Vec::<&str>::new());
}

/// A snapshot of GRUB can write configuration files that the GRUB already in
/// the boot sector cannot read, and Arch packages several to a release.
#[test]
fn a_new_snapshot_of_grub_is_a_series_of_its_own() {
    let plan = Machine::new()
        .installed([pkg("grub", "2:2.06.r297.g0c6c1aff2-1")])
        .repo(
            "core",
            [pkg("grub", "2:2.06.r322.gd9b4638c5-1").built(days_ago(4))],
        )
        .plan();

    assert_eq!(
        holds(&plan, "grub"),
        &HoldReason::NewSeries {
            series: "2.06.r322".to_owned(),
            qualifies: days_ago(4) + 7 * DAY,
        }
    );
}

/// Raising the epoch is how Arch goes back to an earlier series. The one it
/// withdrew counts from when it is published again.
#[test]
fn a_series_arch_withdrew_is_dated_from_its_return() {
    let builds = [("1:23.2.0-1", 62), ("2:23.1.8-1", 60), ("2:23.2.1-1", 2)];

    let plan = mesa_offered("1:23.1.7-1", &builds, &[61, 59, 40]);

    assert_eq!(
        holds(&plan, "mesa"),
        &HoldReason::NewSeries {
            series: "23.2".to_owned(),
            qualifies: days_ago(2) + 7 * DAY,
        }
    );
}

#[test]
fn a_new_build_waits_a_day() {
    let machine = |built| {
        Machine::new()
            .installed([pkg("kcoreaddons", "6.33.0-1")])
            .repo("extra", [pkg("kcoreaddons", "6.33.0-2").built(built)])
    };
    let built = days_ago(0) - 3600;

    assert_eq!(
        holds(&machine(built).plan(), "kcoreaddons"),
        &HoldReason::NewBuild {
            qualifies: built + DAY,
        }
    );
    installs(&machine(days_ago(2)).plan(), "kcoreaddons");
}

/// CachyOS's build of mesa carries another epoch than Arch's, which is no
/// new series.
#[test]
fn an_epoch_is_not_part_of_a_series() {
    let plan = Machine::new()
        .installed([pkg("mesa", "1:26.3.2-1")])
        .repo("extra", [pkg("mesa", "3:26.3.3-1").built(days_ago(2))])
        .plan();

    installs(&plan, "mesa");
}

#[test]
fn glibc_waiting_holds_the_whole_update() {
    let plan = Machine::new()
        .installed([
            pkg("glibc", "2.44-1"),
            pkg("firefox", "147-1"),
            pkg("gtk3", "1-1"),
        ])
        .repo(
            "core",
            [
                pkg("glibc", "2.45-1"),
                pkg("firefox", "148-1"),
                pkg("gtk3", "1-2"),
            ],
        )
        .published("glibc", days_ago(2))
        .plan_with(&Rules::default(), &mut Recorded::new());

    assert!(matches!(
        holds(&plan, "glibc"),
        HoldReason::NewSeries { .. }
    ));
    for name in ["firefox", "gtk3"] {
        assert_eq!(
            holds(&plan, name),
            &HoldReason::EverythingWaits {
                waits_for: "glibc".to_owned(),
            }
        );
    }
}

// --- Boot: kernels and the NVIDIA driver.

const KERNEL_REPO: &str = "cachyos-v3";

/// A kernel, its headers and, with `driver`, its NVIDIA module requiring
/// that driver version, all at `version`.
fn kernel(name: &str, version: &str, driver: Option<&str>) -> Vec<Pkg> {
    let mut packages = vec![
        pkg(name, version).kernel(),
        pkg(&format!("{name}-headers"), version)
            .base(name)
            .depends(name),
    ];
    if let Some(driver) = driver {
        packages.push(
            pkg(&format!("{name}-nvidia"), version)
                .base(name)
                .depends(&format!("{name}={version}"))
                .depends(&format!("nvidia-utils={driver}")),
        );
    }
    packages
}

/// As a repository offers them, built at `built`: sync databases carry no
/// files.
fn offered(packages: Vec<Pkg>, built: i64) -> Vec<Pkg> {
    packages
        .into_iter()
        .map(|package| package.without_files().built(built))
        .collect()
}

/// The NVIDIA driver, with its `OpenCL` part built from the same source.
fn driver(version: &str) -> Vec<Pkg> {
    vec![
        pkg("nvidia-utils", version),
        pkg("opencl-nvidia", version).base("nvidia-utils"),
    ]
}

#[test]
fn a_new_kernel_waits_its_days_with_its_headers_on_its_own() {
    let plan = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None))
        .installed(kernel("linux-b", "6.18.67-1", None))
        .installed([pkg("editor", "1.0-1")])
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.2-1", None), days_ago(3))
                .into_iter()
                .chain(offered(kernel("linux-b", "6.18.68-1", None), days_ago(20)))
                .chain([pkg("editor", "1.1-1")]),
        )
        .plan();

    assert_eq!(
        holds(&plan, "linux-a"),
        &HoldReason::NewBootBuild {
            qualifies: days_ago(3) + 14 * DAY,
        }
    );
    assert_eq!(waits_for(&plan, "linux-a-headers"), "linux-a");
    for name in ["linux-b", "linux-b-headers", "editor"] {
        installs(&plan, name);
    }
}

#[test]
fn a_kernel_is_known_by_its_files_not_its_name() {
    let plan = Machine::new()
        .installed([pkg("linux-firmware", "1-1"), pkg("custom", "1-1").kernel()])
        .repo(
            KERNEL_REPO,
            [
                pkg("linux-firmware", "2-1").built(days_ago(1)),
                pkg("custom", "2-1").built(days_ago(1)),
            ],
        )
        .plan();

    installs(&plan, "linux-firmware");
    assert!(matches!(
        holds(&plan, "custom"),
        HoldReason::NewBootBuild { .. }
    ));
}

#[test]
fn a_reported_build_waits_however_old() {
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.7-1", None))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.3.7-2", None), days_ago(20)),
        );

    let plan = machine.plan_with(
        &Rules::default(),
        &mut Recorded::new()
            .issue(1199, "[BUG] 7.3.7-2 hangs early in boot on a hybrid laptop")
            .issue(1200, "[BUG] 7.3.7-2: Wi-Fi drops after resume")
            .issue(1201, "[BUG] 7.3.6-1 does not boot"),
    );

    assert_eq!(
        holds(&plan, "linux-a"),
        &HoldReason::ReportedBootBuild {
            reports: vec![1199],
        }
    );
    assert_eq!(waits_for(&plan, "linux-a-headers"), "linux-a");
}

#[test]
fn skipping_the_waits_lifts_a_new_build_s_days_but_not_a_report() {
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.7-1", None))
        .installed(kernel("linux-b", "6.18.67-1", None))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.3.7-2", None), days_ago(1))
                .into_iter()
                .chain(offered(kernel("linux-b", "6.18.68-1", None), days_ago(1))),
        );

    let plan = machine.plan_with(
        &Rules::default().without_time_waits(),
        &mut Recorded::new().issue(1199, "[BUG] 7.3.7-2 hangs early in boot"),
    );

    assert_eq!(
        holds(&plan, "linux-a"),
        &HoldReason::ReportedBootBuild {
            reports: vec![1199],
        }
    );
    installs(&plan, "linux-b");
}

#[test]
fn skipping_the_waits_does_not_let_an_unchecked_boot_build_through() {
    let plan = Machine::new()
        .installed(kernel("linux-a", "7.3.7-1", None))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.3.7-2", None), days_ago(1)),
        )
        .plan_with(
            &Rules::default().without_time_waits(),
            &mut Recorded::new().tracker_down(),
        );

    assert!(matches!(
        holds(&plan, "linux-a"),
        HoldReason::UncheckedBootBuild { .. }
    ));
}

#[test]
fn the_tracker_is_read_only_when_a_boot_package_is_offered() {
    let mut recorded = Recorded::new();

    Machine::new()
        .installed([pkg("editor", "1.0-1")])
        .repo("extra", [pkg("editor", "1.1-1")])
        .plan_with(&Rules::default(), &mut recorded);

    assert_eq!(recorded.tracker.reads, 0);
}

#[test]
fn without_the_tracker_a_boot_build_past_its_wait_still_waits() {
    let machine = |built| {
        Machine::new()
            .installed(kernel("linux-a", "7.3.8-1", None))
            .repo(
                KERNEL_REPO,
                offered(kernel("linux-a", "7.3.9-1", None), built),
            )
    };
    let plan =
        |built| machine(built).plan_with(&Rules::default(), &mut Recorded::new().tracker_down());

    assert_eq!(
        holds(&plan(days_ago(20)), "linux-a"),
        &HoldReason::UncheckedBootBuild {
            readable_from: None
        }
    );
    assert!(matches!(
        holds(&plan(days_ago(3)), "linux-a"),
        HoldReason::NewBootBuild { .. }
    ));
}

#[test]
fn a_shorter_wait_set_by_the_administrator_lets_a_kernel_through() {
    let plan = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.3.9-1", None), days_ago(3)),
        )
        .plan_with(&rules_with("[boot]\nwait_days = 2\n"), &mut Recorded::new());

    installs(&plan, "linux-a");
}

/// Two kernels with NVIDIA modules, both old enough, and a driver offered at
/// `new_driver`, built three days ago.
fn nvidia_machine(new_driver: &str, module_driver: &str) -> Machine {
    Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", Some("620.85.02")))
        .installed(kernel("linux-b", "6.18.67-1", Some("620.85.02")))
        .installed(driver("620.85.02-1"))
        .repo(
            KERNEL_REPO,
            offered(
                kernel("linux-a", "7.3.9-1", Some(module_driver)),
                days_ago(20),
            )
            .into_iter()
            .chain(offered(
                kernel("linux-b", "6.18.68-1", Some(module_driver)),
                days_ago(20),
            ))
            .chain(offered(driver(new_driver), days_ago(3))),
        )
}

#[test]
fn a_new_driver_version_holds_every_kernel_with_a_module() {
    let plan = nvidia_machine("625.10.01-1", "625.10.01").plan();

    assert!(matches!(
        holds(&plan, "nvidia-utils"),
        HoldReason::NewBootBuild { .. }
    ));
    assert_eq!(waits_for(&plan, "opencl-nvidia"), "nvidia-utils");
    for kernel in ["linux-a", "linux-b"] {
        assert_eq!(
            holds(&plan, &format!("{kernel}-nvidia")),
            &HoldReason::DependsOnHeld {
                waits_for: "nvidia-utils".to_owned(),
                dependency: "nvidia-utils=625.10.01".to_owned(),
            }
        );
        assert_eq!(waits_for(&plan, kernel), format!("{kernel}-nvidia"));
        assert_eq!(
            waits_for(&plan, &format!("{kernel}-headers")),
            format!("{kernel}-nvidia")
        );
    }
}

/// Every module requires the driver's version, which a rebuild of the
/// driver keeps.
#[test]
fn a_rebuild_of_the_driver_does_not_hold_the_kernels() {
    let plan = nvidia_machine("620.85.02-2", "620.85.02").plan();

    assert!(matches!(
        holds(&plan, "nvidia-utils"),
        HoldReason::NewBootBuild { .. }
    ));
    for name in ["linux-a", "linux-a-nvidia", "linux-b", "linux-b-nvidia"] {
        installs(&plan, name);
    }
}

#[test]
fn a_kernel_that_waits_holds_the_new_driver_version_its_module_needs() {
    let plan = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", Some("620.85.02")))
        .installed(kernel("linux-b", "6.18.67-1", Some("620.85.02")))
        .installed(driver("620.85.02-1"))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.2-1", Some("625.10.01")), days_ago(1))
                .into_iter()
                .chain(offered(
                    kernel("linux-b", "6.18.68-1", Some("625.10.01")),
                    days_ago(20),
                ))
                .chain(offered(driver("625.10.01-1"), days_ago(20))),
        )
        .plan();

    assert!(matches!(
        holds(&plan, "linux-a"),
        HoldReason::NewBootBuild { .. }
    ));
    assert_eq!(
        holds(&plan, "nvidia-utils"),
        &HoldReason::NeededByHeld {
            waits_for: "linux-a-nvidia".to_owned(),
            dependency: "nvidia-utils=620.85.02".to_owned(),
        }
    );
    assert_eq!(waits_for(&plan, "linux-b-nvidia"), "nvidia-utils");
    assert_eq!(waits_for(&plan, "linux-b"), "linux-b-nvidia");
}

/// A new NVIDIA driver waits. Both drivers answer to the virtual packages
/// the GL stack and games depend on, by name alone.
fn drivers_machine(mesa_offered: bool) -> Machine {
    let mesa = |version| {
        pkg("mesa", version)
            .provides("opengl-driver")
            .provides("vulkan-driver")
            .provides("libgl.so=1-64")
    };
    let nvidia = |version| {
        pkg("nvidia-utils", version)
            .provides("opengl-driver")
            .provides("vulkan-driver")
            .provides("libgl.so=1-64")
    };
    let mut repo = vec![
        nvidia("625.10.01-1").built(days_ago(3)),
        pkg("libglvnd", "1.7.1-1").depends("opengl-driver"),
        pkg("steam", "1.0.0.86-1").depends("vulkan-driver"),
        pkg("glxinfo", "9.1-1").depends("libgl.so=1-64"),
    ];
    if mesa_offered {
        repo.push(mesa("1:26.3.3-1").built(days_ago(3)));
    }
    Machine::new()
        .installed([
            nvidia("620.85.02-1"),
            mesa("1:26.3.2-1"),
            pkg("libglvnd", "1.7.0-1").depends("opengl-driver"),
            pkg("steam", "1.0.0.85-1").depends("vulkan-driver"),
            pkg("glxinfo", "9.0-1").depends("libgl.so=1-64"),
        ])
        .repo(KERNEL_REPO, repo)
}

#[test]
fn a_driver_that_waits_does_not_hold_what_any_driver_would_serve() {
    let plan = drivers_machine(false).plan();

    assert_eq!(held_names(&plan), ["nvidia-utils"]);
    for name in ["libglvnd", "steam", "glxinfo"] {
        installs(&plan, name);
    }
}

/// The other driver is upgraded too, and does not wait: its new build
/// answers to the same names and the same soname.
#[test]
fn a_second_provider_that_goes_ahead_serves_what_depends_on_both() {
    let plan = drivers_machine(true).plan();

    assert_eq!(held_names(&plan), ["nvidia-utils"]);
    for name in ["mesa", "libglvnd", "steam", "glxinfo"] {
        installs(&plan, name);
    }
}

/// Only the driver that waits has the soname at a version.
#[test]
fn a_soname_only_the_held_package_has_ties_what_depends_on_it() {
    let plan = Machine::new()
        .installed([
            pkg("nvidia-utils", "620.85.02-1").provides("libnvidia-ml.so=1-64"),
            pkg("nvtop", "3.2-1").depends("libnvidia-ml.so=1-64"),
        ])
        .repo(
            KERNEL_REPO,
            [
                pkg("nvidia-utils", "625.10.01-1")
                    .provides("libnvidia-ml.so=1-64")
                    .built(days_ago(3)),
                pkg("nvtop", "3.3-1").depends("libnvidia-ml.so=1-64"),
            ],
        )
        .plan();

    assert_eq!(
        holds(&plan, "nvtop"),
        &HoldReason::DependsOnHeld {
            waits_for: "nvidia-utils".to_owned(),
            dependency: "libnvidia-ml.so=1-64".to_owned(),
        }
    );
}

// --- Boot: the walkback to an archived build.

/// A kernel and its headers, installed at 7.3.8-1 and offered at 7.4.2-1,
/// built yesterday.
fn new_kernel() -> Machine {
    Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.2-1", None), days_ago(1)),
        )
}

/// The archive's last three builds of the kernel and its headers, as it
/// keeps them, published 20, 16 and 10 days ago.
fn three_archived(recorded: Recorded) -> Recorded {
    [("7.3.9-1", 20), ("7.4.0-1", 16), ("7.4.1-1", 10)]
        .into_iter()
        .fold(recorded, |recorded, (version, age)| {
            recorded
                .archived(KERNEL_REPO, "linux-a", version, days_ago(age), &[])
                .archived(
                    KERNEL_REPO,
                    "linux-a-headers",
                    version,
                    days_ago(age),
                    &["linux-a"],
                )
        })
}

fn archived_versions(plan: &Plan) -> Vec<(&str, &str)> {
    plan.archived()
        .iter()
        .map(|entry| (entry.build.name.as_str(), entry.build.version.as_str()))
        .collect()
}

/// The plan when 7.4.0-1 was out `first` days ago and 7.4.0-2, which builds
/// it again, is offered since `again` days ago. The archive has the first.
fn built_again(first: i64, again: i64) -> Plan {
    let machine = |version, age| {
        Machine::new()
            .installed(kernel("linux-a", "7.3.8-1", None))
            .repo(
                KERNEL_REPO,
                offered(kernel("linux-a", version, None), days_ago(age)),
            )
    };
    let rules = Rules::default();
    let mut local = Local::default();
    machine("7.4.0-1", first).plan_at(
        &rules,
        &mut Recorded::new(),
        &mut local,
        days_ago(again + 1),
    );
    let mut recorded = ["linux-a", "linux-a-headers"]
        .into_iter()
        .fold(Recorded::new(), |recorded, name| {
            recorded.archived(KERNEL_REPO, name, "7.4.0-1", days_ago(first), &[])
        });
    machine("7.4.0-2", again).plan_settled(&rules, &mut recorded, &mut local)
}

#[test]
fn a_build_made_again_takes_over_the_wait_and_waits_seven_days_at_least() {
    for (first, again, ends) in [
        (9, 6, days_ago(9) + 14 * DAY),
        (12, 3, days_ago(3) + 7 * DAY),
    ] {
        assert_eq!(
            holds(&built_again(first, again), "linux-a"),
            &HoldReason::NewBootBuild { qualifies: ends }
        );
    }
    installs(&built_again(14, 7), "linux-a");
}

#[test]
fn a_build_made_again_since_does_not_install_however_long_it_was_out() {
    assert_eq!(archived_versions(&built_again(20, 3)), []);
}

/// No build of the second is to be had.
#[test]
fn a_build_made_again_does_not_install_once_the_second_is_replaced_too() {
    for (seen, installs) in [(&["7.4.0-1"][..], true), (&["7.4.0-1", "7.4.0-2"], false)] {
        let machine = |version, age| {
            Machine::new()
                .installed(kernel("linux-a", "7.3.8-1", None))
                .repo(
                    KERNEL_REPO,
                    offered(kernel("linux-a", version, None), days_ago(age)),
                )
        };
        let (rules, mut local) = (Rules::default(), Local::default());
        for (version, age) in seen.iter().zip([20, 5]) {
            let (sources, at) = (&mut Recorded::new(), days_ago(age - 1));
            machine(version, age).plan_at(&rules, sources, &mut local, at);
        }
        let mut recorded = ["linux-a", "linux-a-headers"]
            .into_iter()
            .fold(Recorded::new(), |recorded, name| {
                recorded.archived(KERNEL_REPO, name, "7.4.0-1", days_ago(20), &[])
            });

        let plan = machine("7.4.1-1", 1).plan_settled(&rules, &mut recorded, &mut local);

        assert_eq!(!archived_versions(&plan).is_empty(), installs, "{seen:?}");
    }
}

/// 7.4.0-1, out 20 days, was built for the driver installed, and 7.4.0-2, out
/// 3, for `new_driver`.
fn module_built_again_for(new_driver: &str) -> Plan {
    let installed = "nvidia-utils=620.85.02";
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", Some("620.85.02")))
        .installed(driver("620.85.02-1"))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.0-2", Some(new_driver)), days_ago(3))
                .into_iter()
                .chain(offered(driver(&format!("{new_driver}-1")), days_ago(3))),
        );
    let mut recorded = [
        ("linux-a", vec![]),
        ("linux-a-headers", vec!["linux-a"]),
        ("linux-a-nvidia", vec!["linux-a=7.4.0-1", installed]),
    ]
    .into_iter()
    .fold(Recorded::new(), |recorded, (name, depends)| {
        recorded.archived(KERNEL_REPO, name, "7.4.0-1", days_ago(20), &depends)
    });
    machine.plan_with(&Rules::default(), &mut recorded)
}

#[test]
fn a_kernel_built_again_for_a_new_driver_leaves_the_build_for_the_old_one() {
    assert_eq!(
        archived_versions(&module_built_again_for("625.10.01")),
        [
            ("linux-a", "7.4.0-1"),
            ("linux-a-headers", "7.4.0-1"),
            ("linux-a-nvidia", "7.4.0-1"),
        ]
    );
    assert_eq!(archived_versions(&module_built_again_for("620.85.02")), []);
}

/// `versions` of a kernel and its headers, kept while they waited, each out
/// since that many days ago.
fn keeping(repository: &str, versions: &[(&str, i64)]) -> Kept {
    let mut kept = Kept::default();
    for &(version, age) in versions {
        for (name, depends) in [("linux-a", ""), ("linux-a-headers", "linux-a")] {
            kept.add(KeptBuild {
                build: ArchivedBuild {
                    name: name.to_owned(),
                    version: version.to_owned(),
                    repository: repository.to_owned(),
                    url: format!("https://mirror.example/{name}-{version}-any.pkg.tar.zst"),
                    published: days_ago(age),
                    size: Some(1),
                },
                base: "linux-a".to_owned(),
                depends: names_in(depends),
                provides: Vec::new(),
                kernels: KernelFiles::default(),
            });
        }
    }
    kept
}

fn names_in(list: &str) -> Vec<String> {
    list.split_whitespace().map(str::to_owned).collect()
}

/// No archive has this repository.
#[test]
fn each_build_kept_installs_as_its_own_wait_ends() {
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None))
        .repo(
            "other",
            offered(kernel("linux-a", "7.4.2-1", None), days_ago(1)),
        );
    let versions = [("7.4.0-1", 16), ("7.4.1-1", 10)];
    let plan = |days_on: i64| {
        let mut local = Local {
            kept: keeping("other", &versions),
            ..Local::default()
        };
        let at = days_ago(-days_on);
        machine.plan_at(&Rules::default(), &mut Recorded::new(), &mut local, at)
    };

    assert_eq!(
        archived_versions(&plan(0)),
        [("linux-a", "7.4.0-1"), ("linux-a-headers", "7.4.0-1")]
    );
    assert_eq!(
        archived_versions(&plan(4)),
        [("linux-a", "7.4.1-1"), ("linux-a-headers", "7.4.1-1")]
    );
}

#[test]
fn a_build_kept_and_archived_is_the_one_kept() {
    let mut local = Local {
        kept: keeping(KERNEL_REPO, &[("7.4.0-1", 16)]),
        ..Local::default()
    };

    let plan = new_kernel().plan_settled(
        &Rules::default(),
        &mut three_archived(Recorded::new()),
        &mut local,
    );

    assert_eq!(plan.archived().len(), 2);
    for entry in plan.archived() {
        assert!(entry.build.url.starts_with("https://mirror.example/"));
    }
}

#[test]
fn what_starts_the_machine_is_worth_keeping_with_what_fits_only_it() {
    let worth_keeping = |ignored: &[&str]| {
        let mut local = Local::default();
        let machine = nvidia_machine("625.10.01-1", "625.10.01")
            .installed([
                pkg("lib32-nvidia-utils", "620.85.02-1").depends("nvidia-utils=620.85.02"),
                pkg("qt6-base", "6.10.0-1"),
            ])
            .repo(
                "multilib",
                [
                    pkg("lib32-nvidia-utils", "625.10.01-1").depends("nvidia-utils=625.10.01"),
                    pkg("qt6-base", "6.11.0-1").built(days_ago(1)),
                ],
            );
        let machine = ignored
            .iter()
            .fold(machine, |machine, name| machine.ignoring(name));
        machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);
        let names = local.worth_keeping.into_iter().map(|kept| kept.build.name);
        names.collect::<Vec<_>>()
    };

    assert_eq!(
        worth_keeping(&[]),
        [
            "lib32-nvidia-utils",
            "linux-a",
            "linux-a-headers",
            "linux-a-nvidia",
            "linux-b",
            "linux-b-headers",
            "linux-b-nvidia",
            "nvidia-utils",
            "opencl-nvidia",
        ]
    );
    assert!(!worth_keeping(&["linux-b"]).contains(&"linux-b".to_owned()));
}

#[test]
fn a_kernel_that_waits_gives_way_to_the_newest_archived_build_that_qualifies() {
    let plan = new_kernel().plan_with(&Rules::default(), &mut three_archived(Recorded::new()));

    assert!(matches!(
        holds(&plan, "linux-a"),
        HoldReason::NewBootBuild { .. }
    ));
    assert_eq!(
        archived_versions(&plan),
        [("linux-a", "7.4.0-1"), ("linux-a-headers", "7.4.0-1")]
    );
    let entry = &plan.archived()[0];
    assert_eq!(entry.offered_waits.as_ref(), Some(holds(&plan, "linux-a")));
    assert_eq!(
        entry.build,
        ArchivedBuild {
            name: "linux-a".to_owned(),
            version: "7.4.0-1".to_owned(),
            repository: KERNEL_REPO.to_owned(),
            url: "https://archive.example/cachyos-v3/linux-a-7.4.0-1-any.pkg.tar.zst".to_owned(),
            published: days_ago(16),
            size: None,
        }
    );
}

/// Built on a Tuesday, tested, and released on the Friday.
#[test]
fn a_boot_build_waits_from_when_it_was_released_not_built() {
    let driver = |released| {
        Machine::new()
            .installed([pkg("nvidia-utils", "620.70.06-1")])
            .repo(
                KERNEL_REPO,
                [pkg("nvidia-utils", "620.85.02-1").built(days_ago(released + 3))],
            )
            .published("nvidia-utils", days_ago(released))
            .plan()
    };

    assert_eq!(
        holds(&driver(12), "nvidia-utils"),
        &HoldReason::NewBootBuild {
            qualifies: days_ago(12) + 14 * DAY,
        }
    );
    installs(&driver(14), "nvidia-utils");
}

/// Its repository dated it again since, as when it moves between them.
#[test]
fn a_report_opened_before_the_repository_dated_the_build_still_counts() {
    let mut recorded =
        Recorded::new().issue_opened(1301, "7.4: black screen at boot", days_ago(20));

    let plan = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.0-1", None), days_ago(25)),
        )
        .published("linux-a", days_ago(15))
        .plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        holds(&plan, "linux-a"),
        &HoldReason::ReportedBootBuild {
            reports: vec![1301]
        }
    );
}

/// The archive lists 7.4.0-1 from its upload 16 days ago, and it was offered
/// here from 13 days ago.
#[test]
fn an_archived_build_offered_here_before_counts_from_its_release() {
    let mut local = Local::default();
    let rules = Rules::default();
    Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.0-1", None), days_ago(16)),
        )
        .published("linux-a", days_ago(13))
        .plan_at(&rules, &mut Recorded::new(), &mut local, days_ago(12));

    let plan = new_kernel().plan_settled(&rules, &mut three_archived(Recorded::new()), &mut local);

    assert_eq!(
        archived_versions(&plan),
        [("linux-a", "7.3.9-1"), ("linux-a-headers", "7.3.9-1")]
    );
}

#[test]
fn a_reported_archived_build_is_passed_over() {
    let recorded = three_archived(Recorded::new().issue(1258, "7.4.0-1: black screen at boot"));

    let plan = new_kernel().plan_with(&Rules::default(), &mut { recorded });

    assert_eq!(
        archived_versions(&plan),
        [("linux-a", "7.3.9-1"), ("linux-a-headers", "7.3.9-1")]
    );
}

/// As learned when its files were read, once it was downloaded.
#[test]
fn an_older_archived_build_takes_the_place_of_one_that_would_lack_a_library() {
    for (dependency, version) in [("thing>1-1", "7.3.9-1"), ("thing>0-1", "7.4.0-1")] {
        let mut local = Local::default();
        local.learned.add([LearnedNeed {
            package: "linux-a".to_owned(),
            version: "7.4.0-1".to_owned(),
            dependency: dependency.to_owned(),
            any_of: Vec::new(),
        }]);
        let machine = new_kernel()
            .installed([pkg("thing", "1-1"), pkg("editor", "1-1")])
            .repo("extra", [pkg("thing", "2-1"), pkg("editor", "2-1")])
            .ignoring("thing");

        let plan = machine.plan_settled(
            &Rules::default(),
            &mut three_archived(Recorded::new()),
            &mut local,
        );

        assert_eq!(
            archived_versions(&plan),
            [("linux-a", version), ("linux-a-headers", version)],
            "{dependency}"
        );
        assert_eq!(installs(&plan, "editor").version, "2-1");
    }
}

#[test]
fn an_archived_build_needs_every_package_of_its_source() {
    let recorded = Recorded::new()
        .archived(KERNEL_REPO, "linux-a", "7.4.0-1", days_ago(16), &[])
        .archived(KERNEL_REPO, "linux-a", "7.3.9-1", days_ago(20), &[])
        .archived(KERNEL_REPO, "linux-a-headers", "7.3.9-1", days_ago(20), &[]);

    let plan = new_kernel().plan_with(&Rules::default(), &mut { recorded });

    assert_eq!(
        archived_versions(&plan),
        [("linux-a", "7.3.9-1"), ("linux-a-headers", "7.3.9-1")]
    );
}

#[test]
fn with_no_archived_build_that_qualifies_the_kernel_stays() {
    let recorded = Recorded::new()
        .archived(KERNEL_REPO, "linux-a", "7.3.7-2", days_ago(30), &[])
        .archived(KERNEL_REPO, "linux-a-headers", "7.3.7-2", days_ago(30), &[])
        .archived(KERNEL_REPO, "linux-a", "7.3.9-1", days_ago(9), &[])
        .archived(KERNEL_REPO, "linux-a-headers", "7.3.9-1", days_ago(9), &[]);

    let plan = new_kernel().plan_with(&Rules::default(), &mut { recorded });

    assert_eq!(archived_versions(&plan), []);
    assert!(matches!(
        holds(&plan, "linux-a"),
        HoldReason::NewBootBuild { .. }
    ));
}

#[test]
fn without_the_tracker_nothing_is_taken_from_the_archive() {
    let plan = new_kernel().plan_with(
        &Rules::default(),
        &mut three_archived(Recorded::new().tracker_down()),
    );

    assert_eq!(archived_versions(&plan), []);
}

#[test]
fn a_repository_the_archive_does_not_keep_takes_nothing_from_it() {
    let plan = new_kernel().plan_with(
        &rules_with("[boot.archive]\nrepositories = [\"cachyos\"]\n"),
        &mut three_archived(Recorded::new()),
    );

    assert_eq!(archived_versions(&plan), []);
}

/// The driver is installed and not offered at all, so it stays: an archived
/// module for another driver version does not fit.
#[test]
fn a_kernel_gives_way_only_to_a_module_for_the_installed_driver_that_is_not_upgraded() {
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", Some("620.85.02")))
        .installed(driver("620.85.02-1"))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.2-1", Some("620.85.02")), days_ago(1))
                .into_iter()
                .chain(driver("620.85.02-1")),
        );
    let archived = |module_driver: &str| {
        let module_needs = format!("nvidia-utils={module_driver}");
        Recorded::new()
            .archived(KERNEL_REPO, "linux-a", "7.3.9-1", days_ago(20), &[])
            .archived(
                KERNEL_REPO,
                "linux-a-headers",
                "7.3.9-1",
                days_ago(20),
                &["linux-a"],
            )
            .archived(
                KERNEL_REPO,
                "linux-a-nvidia",
                "7.3.9-1",
                days_ago(20),
                &["linux-a=7.3.9-1", &module_needs],
            )
    };

    let wrong = machine.plan_with(&Rules::default(), &mut archived("620.80.00"));
    let right = machine.plan_with(&Rules::default(), &mut archived("620.85.02"));

    assert_eq!(archived_versions(&wrong), []);
    assert_eq!(archived_versions(&right).len(), 3);
}

/// A kernel with an NVIDIA module waits, and so does a new driver version.
/// The archive has the kernel's builds for the installed driver, the new one
/// and one between, and, with `driver_archived`, the one between as well.
fn nvidia_walkback(driver_archived: bool) -> Plan {
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", Some("620.85.02")))
        .installed(driver("620.85.02-1"))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.2-1", Some("625.10.02")), days_ago(1))
                .into_iter()
                .chain(offered(driver("625.10.02-1"), days_ago(3))),
        );
    let mut recorded = Recorded::new();
    for (version, driver, age) in [
        ("7.3.9-1", "620.85.02", 30),
        ("7.4.0-1", "625.10.01", 20),
        ("7.4.1-1", "625.10.02", 16),
    ] {
        recorded = recorded
            .archived(KERNEL_REPO, "linux-a", version, days_ago(age), &[])
            .archived(
                KERNEL_REPO,
                "linux-a-headers",
                version,
                days_ago(age),
                &["linux-a"],
            )
            .archived(
                KERNEL_REPO,
                "linux-a-nvidia",
                version,
                days_ago(age),
                &[
                    &format!("linux-a={version}"),
                    &format!("nvidia-utils={driver}"),
                ],
            );
    }
    if driver_archived {
        for name in ["nvidia-utils", "opencl-nvidia"] {
            recorded = recorded.archived(KERNEL_REPO, name, "625.10.01-1", days_ago(20), &[]);
        }
    }
    machine.plan_with(&Rules::default(), &mut recorded)
}

#[test]
fn a_kernel_gives_way_only_to_a_build_whose_module_fits_the_driver_that_stays() {
    let plan = nvidia_walkback(false);

    assert_eq!(
        archived_versions(&plan),
        [
            ("linux-a", "7.3.9-1"),
            ("linux-a-headers", "7.3.9-1"),
            ("linux-a-nvidia", "7.3.9-1")
        ]
    );
}

#[test]
fn the_driver_gives_way_first_and_the_kernel_follows_it() {
    let plan = nvidia_walkback(true);

    assert_eq!(
        archived_versions(&plan),
        [
            ("nvidia-utils", "625.10.01-1"),
            ("opencl-nvidia", "625.10.01-1"),
            ("linux-a", "7.4.0-1"),
            ("linux-a-headers", "7.4.0-1"),
            ("linux-a-nvidia", "7.4.0-1"),
        ]
    );
}

/// A kernel with an NVIDIA module waits on its own account, and the driver
/// `new_driver`, out 20 days, waits only because the module installed needs
/// the old one. The archive has the kernel's builds for both drivers. A
/// second kernel, offered for the new driver and out 20 days, waits only for
/// the driver.
fn driver_that_qualifies(new_driver: Vec<Pkg>) -> (Machine, Recorded) {
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", Some("620.85.02")))
        .installed(kernel("linux-b", "6.18.67-1", Some("620.85.02")))
        .installed(driver("620.85.02-1"))
        .repo(
            KERNEL_REPO,
            offered(kernel("linux-a", "7.4.2-1", Some("625.10.02")), days_ago(1))
                .into_iter()
                .chain(offered(
                    kernel("linux-b", "6.18.68-1", Some("625.10.02")),
                    days_ago(20),
                ))
                .chain(offered(new_driver, days_ago(20))),
        );
    let mut recorded = Recorded::new();
    for (version, driver, age) in [("7.3.9-1", "620.85.02", 30), ("7.4.0-1", "625.10.02", 16)] {
        recorded = recorded
            .archived(KERNEL_REPO, "linux-a", version, days_ago(age), &[])
            .archived(
                KERNEL_REPO,
                "linux-a-headers",
                version,
                days_ago(age),
                &["linux-a"],
            )
            .archived(
                KERNEL_REPO,
                "linux-a-nvidia",
                version,
                days_ago(age),
                &[
                    &format!("linux-a={version}"),
                    &format!("nvidia-utils={driver}"),
                ],
            );
    }
    (machine, recorded)
}

#[test]
fn a_driver_that_qualifies_installs_with_the_newest_archived_kernel_that_fits_it() {
    let (machine, mut recorded) = driver_that_qualifies(driver("625.10.02-1"));

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    for name in [
        "nvidia-utils",
        "opencl-nvidia",
        "linux-b",
        "linux-b-headers",
        "linux-b-nvidia",
    ] {
        installs(&plan, name);
    }
    assert!(matches!(
        holds(&plan, "linux-a"),
        HoldReason::NewBootBuild { .. }
    ));
    assert_eq!(
        archived_versions(&plan),
        [
            ("linux-a", "7.4.0-1"),
            ("linux-a-headers", "7.4.0-1"),
            ("linux-a-nvidia", "7.4.0-1")
        ]
    );
    for entry in plan.archived() {
        assert_eq!(entry.fits, ["nvidia-utils=625.10.02"]);
    }
}

#[test]
fn what_waited_only_for_a_driver_that_installs_installs_with_it() {
    let (machine, mut recorded) = driver_that_qualifies(driver("625.10.02-1"));
    let machine = machine
        .installed([pkg("lib32-nvidia-utils", "620.85.02-1").depends("nvidia-utils=620.85.02")])
        .repo(
            "multilib",
            offered(
                vec![pkg("lib32-nvidia-utils", "625.10.02-1").depends("nvidia-utils=625.10.02")],
                days_ago(20),
            ),
        );

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "nvidia-utils");
    installs(&plan, "lib32-nvidia-utils");
}

/// A new package release of the version installed is a build, not a series.
#[test]
fn a_rebuilt_bootloader_waits_only_as_a_build() {
    let plan = Machine::new()
        .installed([pkg("grub", "2:2.06.r322.gd9b4638c5-1")])
        .repo(
            "core",
            [pkg("grub", "2:2.06.r322.gd9b4638c5-4").built(days_ago(0))],
        )
        .published("grub", days_ago(2))
        .plan_with(&Rules::default(), &mut Recorded::new());

    assert_eq!(
        holds(&plan, "grub"),
        &HoldReason::NewBuild {
            qualifies: days_ago(0) + DAY,
        }
    );
}

/// NVIDIA's driver with its 32-bit libraries, which are built apart from it
/// and need its exact version. The driver `new_driver`, out 3 days, is offered
/// with `new_libraries`, and the archive has `archived_driver`, out 16.
fn driver_with_32_bit_libraries(
    new_driver: &str,
    new_libraries: Vec<Pkg>,
    archived_driver: &str,
) -> (Machine, Recorded) {
    let machine = Machine::new()
        .installed(driver("620.85.02-1"))
        .installed(lib32_driver("620.85.02"))
        .repo(
            KERNEL_REPO,
            offered(driver(new_driver), days_ago(3))
                .into_iter()
                .chain(offered(new_libraries, days_ago(16))),
        );
    let recorded = ["nvidia-utils", "opencl-nvidia"]
        .iter()
        .fold(Recorded::new(), |recorded, name| {
            recorded.archived(KERNEL_REPO, name, archived_driver, days_ago(16), &[])
        });
    (machine, recorded)
}

/// The 32-bit libraries of a driver, at release 1.
fn lib32_driver(driver: &str) -> Vec<Pkg> {
    let version = format!("{driver}-1");
    vec![
        pkg("lib32-nvidia-utils", &version).depends(&format!("nvidia-utils={driver}")),
        pkg("lib32-opencl-nvidia", &version).base("lib32-nvidia-utils"),
    ]
}

#[test]
fn an_archived_driver_brings_its_32_bit_libraries_from_the_archive() {
    let (machine, recorded) =
        driver_with_32_bit_libraries("625.10.02-1", lib32_driver("625.10.02"), "625.10.01-2");
    let mut recorded = recorded
        .archived(
            KERNEL_REPO,
            "lib32-nvidia-utils",
            "625.10.01-1",
            days_ago(16),
            &["nvidia-utils=625.10.01"],
        )
        .archived(
            KERNEL_REPO,
            "lib32-opencl-nvidia",
            "625.10.01-1",
            days_ago(16),
            &[],
        );

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        archived_versions(&plan),
        [
            ("nvidia-utils", "625.10.01-2"),
            ("opencl-nvidia", "625.10.01-2"),
            ("lib32-nvidia-utils", "625.10.01-1"),
            ("lib32-opencl-nvidia", "625.10.01-1"),
        ]
    );
}

#[test]
fn a_driver_stays_when_the_archive_has_no_32_bit_libraries_for_it() {
    let (machine, mut recorded) =
        driver_with_32_bit_libraries("625.10.02-1", lib32_driver("625.10.02"), "625.10.01-2");

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(archived_versions(&plan), []);
}

/// A new driver waits, offered before its 32-bit libraries, and the driver
/// before it installs with the libraries offered, which fit it.
#[test]
fn an_offered_build_that_fits_the_archived_driver_installs_with_it() {
    let (machine, mut recorded) =
        driver_with_32_bit_libraries("625.10.02-1", lib32_driver("625.10.01"), "625.10.01-1");

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "lib32-nvidia-utils");
    assert_eq!(
        archived_versions(&plan),
        [
            ("nvidia-utils", "625.10.01-1"),
            ("opencl-nvidia", "625.10.01-1"),
        ]
    );
}

/// The 32-bit libraries offered would fit the archived driver, but pacman
/// holds them back for something no repository offers, and the ones installed
/// need the driver installed. The driver stays, and everything else installs.
#[test]
fn an_archived_driver_waits_with_what_pacman_holds_back() {
    let new_libraries = lib32_driver("625.10.01")
        .into_iter()
        .map(|package| package.depends("lib32-missing"))
        .collect();
    let (machine, mut recorded) =
        driver_with_32_bit_libraries("625.10.02-1", new_libraries, "625.10.01-1");
    let machine = machine
        .installed([pkg("browser", "150.0-1")])
        .repo("extra", [pkg("browser", "151.0-1")]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "browser");
    assert!(matches!(
        holds(&plan, "lib32-nvidia-utils"),
        HoldReason::MissingDependency(_)
    ));
    assert_eq!(archived_versions(&plan), []);
}

/// The archived build answers fewer names than the one installed, and a
/// package that stays needs one of them.
#[test]
fn an_archived_build_that_breaks_another_package_is_passed_over() {
    let provides_vulkan = |version| {
        driver(version)
            .into_iter()
            .map(|package| match package.name() {
                "nvidia-utils" => package.provides("vulkan-driver"),
                _ => package,
            })
            .collect::<Vec<_>>()
    };
    let machine = Machine::new()
        .installed(provides_vulkan("620.85.02-1"))
        .installed([pkg("game", "1.0-1").depends("vulkan-driver")])
        .repo(
            KERNEL_REPO,
            offered(provides_vulkan("625.10.02-1"), days_ago(3)),
        );
    let mut recorded = ["nvidia-utils", "opencl-nvidia"]
        .iter()
        .fold(Recorded::new(), |recorded, name| {
            recorded.archived(KERNEL_REPO, name, "625.10.01-1", days_ago(16), &[])
        });

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert!(matches!(
        holds(&plan, "nvidia-utils"),
        HoldReason::NewBootBuild { .. }
    ));
    assert_eq!(archived_versions(&plan), []);
}

/// The rules see nothing wrong with the driver that qualifies, but pacman
/// holds it back for something no repository offers. The kernel then takes
/// the archived build for the driver installed, not the one for the driver
/// that waits.
#[test]
fn a_driver_pacman_holds_back_takes_the_archived_kernel_with_it() {
    let new_driver = driver("625.10.02-1")
        .into_iter()
        .map(|package| package.depends("libnvidia-missing"))
        .collect();
    let (machine, mut recorded) = driver_that_qualifies(new_driver);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert!(matches!(
        holds(&plan, "nvidia-utils"),
        HoldReason::MissingDependency(_)
    ));
    assert_eq!(
        archived_versions(&plan),
        [
            ("linux-a", "7.3.9-1"),
            ("linux-a-headers", "7.3.9-1"),
            ("linux-a-nvidia", "7.3.9-1")
        ]
    );
}

/// The driver that qualifies is built on a release that waits, through a
/// soname the build installed satisfies as well, so it waits too, and the
/// kernel takes the archived build for the driver installed.
#[test]
fn a_driver_another_rule_holds_stays_and_the_kernel_fits_the_installed_one() {
    let soname = "libnvidia-egl-wayland.so=1-64";
    let new_driver = vec![
        pkg("nvidia-utils", "625.10.02-1").depends(soname),
        pkg("opencl-nvidia", "625.10.02-1").base("nvidia-utils"),
    ];
    let (machine, mut recorded) = driver_that_qualifies(new_driver);
    let machine = machine
        .installed([pkg("egl-wayland", "1.1.20-1").provides(soname)])
        .repo(
            "extra",
            offered(
                vec![pkg("egl-wayland", "1.2.0-1").provides(soname)],
                days_ago(3),
            ),
        );

    let plan = machine.published("egl-wayland", days_ago(3)).plan_with(
        &rules_with("[releases.packages]\negl-wayland = { series = 2 }\n"),
        &mut recorded,
    );

    assert_eq!(
        holds(&plan, "nvidia-utils"),
        &HoldReason::DependsOnHeld {
            waits_for: "egl-wayland".to_owned(),
            dependency: soname.to_owned(),
        }
    );
    assert_eq!(waits_for(&plan, "linux-b-nvidia"), "nvidia-utils");
    assert_eq!(
        archived_versions(&plan),
        [
            ("linux-a", "7.3.9-1"),
            ("linux-a-headers", "7.3.9-1"),
            ("linux-a-nvidia", "7.3.9-1")
        ]
    );
}

// --- NVIDIA: a series that drops the machine's card.

/// chwd's list of the cards the 580 series is the last to support.
const NVIDIA_580: &str = "/var/lib/chwd/ids/nvidia-580.ids";
const NVIDIA_470: &str = "/var/lib/chwd/ids/nvidia-470.ids";
const NVIDIA_390: &str = "/var/lib/chwd/ids/nvidia-390.ids";

/// A display controller, by its PCI class.
const DISPLAY: u32 = 0x03_0000;

/// A machine with the 580 driver and a kernel module for it, offered the
/// 590 driver and its module, all out long enough to install.
fn offered_590() -> Machine {
    Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", Some("580.95.05-1")))
        .installed(driver("580.95.05-1"))
        .repo(
            KERNEL_REPO,
            offered(
                kernel("linux-a", "7.3.9-1", Some("590.48.01-1")),
                days_ago(20),
            )
            .into_iter()
            .chain(offered(driver("590.48.01-1"), days_ago(20))),
        )
}

/// The machine's hardware as recorded: `cards` from NVIDIA beside an
/// Intel one, and chwd's lists.
fn hardware(cards: &[u16]) -> Recorded {
    cards
        .iter()
        .fold(
            Recorded::new().device(0x8086, 0x7dd5, DISPLAY),
            |recorded, &card| recorded.device(0x10de, card, DISPLAY + 0x200),
        )
        .device_list(NVIDIA_580, &[0x1b80, 0x1b81, 0x1c03])
        .device_list(NVIDIA_470, &[0x0fc6, 0x1180])
        .device_list(NVIDIA_390, &[0x0de1])
}

#[test]
fn a_driver_series_that_drops_the_card_waits_and_names_the_driver_to_install() {
    let plan = offered_590().plan_with(&Rules::default(), &mut hardware(&[0x1b80]));

    assert_eq!(
        holds(&plan, "nvidia-utils"),
        &HoldReason::UnsupportedGpu {
            series: "590".to_owned(),
            device: "10de:1b80".to_owned(),
            instead: "nvidia-dkms-580xx".to_owned(),
        }
    );
    // Its module, and so its kernel, wait with it: the walkback takes no
    // build of a driver that drops the card, however long out.
    assert_eq!(waits_for(&plan, "linux-a-nvidia"), "nvidia-utils");
    assert_eq!(waits_for(&plan, "linux-a"), "linux-a-nvidia");
    assert_eq!(plan.archived(), []);
}

#[test]
fn a_card_an_older_series_lists_takes_that_series_driver() {
    let plan = offered_590().plan_with(&Rules::default(), &mut hardware(&[0x1180]));

    assert!(matches!(
        holds(&plan, "nvidia-utils"),
        HoldReason::UnsupportedGpu { instead, .. } if instead == "nvidia-dkms-470xx"
    ));
}

#[test]
fn a_card_the_new_series_supports_takes_it() {
    let plan = offered_590().plan_with(&Rules::default(), &mut hardware(&[0x28b9]));

    installs(&plan, "nvidia-utils");
    installs(&plan, "linux-a-nvidia");
}

#[test]
fn a_machine_without_an_nvidia_card_takes_the_driver() {
    let plan = offered_590().plan_with(&Rules::default(), &mut hardware(&[]));

    installs(&plan, "nvidia-utils");
}

#[test]
fn without_chwd_s_lists_the_driver_installs_with_a_warning_for_each() {
    // Two cards, as in SLI, are still one warning for each list.
    let mut recorded = Recorded::new()
        .device(0x10de, 0x1b80, DISPLAY)
        .device(0x10de, 0x1b81, DISPLAY);

    let plan = offered_590().plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "nvidia-utils");
    for list in [NVIDIA_580, NVIDIA_470, NVIDIA_390] {
        let said = plan
            .warnings()
            .iter()
            .filter(|warning| warning.contains(list))
            .count();
        assert_eq!(said, 1, "{list}: {:?}", plan.warnings());
    }
}

// --- News that asks for manual steps.

const ARCH_NEWS: &str = "https://archlinux.org/feeds/news/";

fn news_item(id: &str, title: &str, published: i64) -> NewsItem {
    NewsItem {
        id: id.to_owned(),
        title: title.to_owned(),
        link: format!("https://archlinux.org/news/{id}/"),
        published,
        body: String::new(),
    }
}

fn with_mkinitcpio() -> Machine {
    Machine::new()
        .installed([
            pkg("mkinitcpio", "41-1"),
            pkg("hooks", "1-1").depends("mkinitcpio"),
            pkg("editor", "1.0-1"),
            pkg("aur-tool", "1-1"),
        ])
        .repo("core", [pkg("mkinitcpio", "42-1")])
        .repo(
            "extra",
            [
                pkg("editor", "1.1-1"),
                pkg("hooks", "2-1").depends("mkinitcpio"),
            ],
        )
}

fn mkinitcpio_news(published: i64) -> Recorded {
    Recorded::new()
        .feed(
            ARCH_NEWS,
            vec![
                news_item(
                    "mkinitcpio-42",
                    "Mkinitcpio >=42 requires manual intervention for TPM2-based unlocking",
                    published,
                ),
                news_item(
                    "elections",
                    "Arch Linux 2026 Leader Election Results",
                    published,
                ),
            ],
        )
        .in_aur("aur-tool", "2-1", &[], &[])
}

#[test]
fn news_asking_for_manual_steps_holds_what_it_names_until_acknowledged() {
    let plan = with_mkinitcpio().plan_with(&Rules::default(), &mut mkinitcpio_news(days_ago(2)));

    let unread = HoldReason::UnreadNews {
        title: "Mkinitcpio >=42 requires manual intervention for TPM2-based unlocking".to_owned(),
        link: "https://archlinux.org/news/mkinitcpio-42/".to_owned(),
    };
    assert_eq!(holds(&plan, "mkinitcpio"), &unread);
    assert_eq!(
        holds(&plan, "hooks"),
        &HoldReason::DependsOnHeld {
            waits_for: "mkinitcpio".to_owned(),
            dependency: "mkinitcpio".to_owned(),
        }
    );
    installs(&plan, "editor");
    assert_eq!(foreign(&plan, "aur-tool").status, Status::Install);
    let [notice] = plan.news() else {
        panic!("{:?}", plan.news());
    };
    assert_eq!(notice.packages, ["mkinitcpio".to_owned()].into());

    let mut acknowledged = Acknowledged::default();
    acknowledged.add([notice]);
    let before_digests: Acknowledged =
        serde_json::from_str(r#"{"ids": {"mkinitcpio-42": 0}}"#).unwrap();
    for acknowledged in [acknowledged, before_digests] {
        let mut local = Local {
            acknowledged,
            ..Local::default()
        };
        let mut recorded = mkinitcpio_news(days_ago(2));
        let plan = with_mkinitcpio().plan_settled(&Rules::default(), &mut recorded, &mut local);

        installs(&plan, "mkinitcpio");
        assert_eq!(plan.news(), []);

        let mut revised = news_item(
            "mkinitcpio-42",
            "Mkinitcpio >=42 requires manual intervention for TPM2-based unlocking",
            days_ago(2),
        );
        revised.body = "Editor needs it too.".to_owned();
        let mut recorded =
            Recorded::new()
                .feed(ARCH_NEWS, vec![revised])
                .in_aur("aur-tool", "2-1", &[], &[]);
        let plan = with_mkinitcpio().plan_settled(&Rules::default(), &mut recorded, &mut local);

        assert_eq!(holds(&plan, "mkinitcpio"), &unread, "its text changed");
    }
}

#[test]
fn news_older_than_its_days_holds_nothing() {
    let plan = with_mkinitcpio().plan_with(&Rules::default(), &mut mkinitcpio_news(days_ago(31)));

    installs(&plan, "editor");
    assert_eq!(plan.news(), []);
}

#[test]
fn news_about_a_package_the_machine_lacks_holds_nothing() {
    let mut recorded = Recorded::new().feed(
        ARCH_NEWS,
        vec![news_item(
            "kea",
            "kea >= 1:3.0.3-6 update requires manual intervention",
            days_ago(1),
        )],
    );

    let plan = with_mkinitcpio().plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "editor");
    assert_eq!(plan.news(), []);
}

/// The machine has the old name, and the title says that one.
#[test]
fn news_about_a_package_holds_what_replaces_it() {
    let machine = Machine::new().installed([pkg("texlive-core", "1-1")]).repo(
        "extra",
        [pkg("texlive-basic", "2-1").replaces("texlive-core")],
    );
    let title = "Changes to texlive-core require manual intervention";
    let mut news = Recorded::new().feed(ARCH_NEWS, vec![news_item("tex", title, days_ago(1))]);

    let plan = machine.plan_with(&Rules::default(), &mut news);

    assert!(matches!(
        holds(&plan, "texlive-basic"),
        HoldReason::UnreadNews { .. }
    ));
}

const CACHYOS_BLOG: &str = "https://cachyos.org/rss.xml";
const NOVEMBER: &str = "https://cachyos.org/blog/2611-november-release/";

/// CachyOS's November 2026 post, whose subtitle says nothing of its steps.
fn cachyos_news() -> Recorded {
    Recorded::new().feed(
        CACHYOS_BLOG,
        vec![NewsItem {
            id: NOVEMBER.to_owned(),
            title: "CachyOS November 2026 Release".to_owned(),
            link: NOVEMBER.to_owned(),
            published: days_ago(1),
            body: "Easy Anti-Cheat Support, Recovery Environment, Package Installer Revamp"
                .to_owned(),
        }],
    )
}

#[test]
fn a_cachyos_post_asking_for_steps_on_its_page_holds_everything() {
    let page = "Changelog ... Manual changes for existing users: Since cachyos-drm-awaiter \
                replaces early KMS, please update your system and then reinstall your driver \
                profiles with chwd: sudo pacman -Syu sudo chwd -a -f Download: ...";

    let plan =
        with_mkinitcpio().plan_with(&Rules::default(), &mut cachyos_news().page(NOVEMBER, page));

    assert_eq!(
        holds(&plan, "editor"),
        &HoldReason::UnreadNews {
            title: "CachyOS November 2026 Release".to_owned(),
            link: NOVEMBER.to_owned(),
        }
    );
}

#[test]
fn a_cachyos_post_needing_nothing_holds_nothing() {
    let nothing = "Manual changes for existing users: No manual changes needed. Just the usual \
                   updating: sudo pacman -Syu Download: remove the old ISO before you need to";
    let no_section = "Thank you for choosing CachyOS! You need to download the ISO.";

    for page in [nothing, no_section] {
        let plan = with_mkinitcpio()
            .plan_with(&Rules::default(), &mut cachyos_news().page(NOVEMBER, page));

        installs(&plan, "editor");
    }
}

#[test]
fn a_cachyos_post_whose_page_cannot_be_read_is_a_warning_not_a_hold() {
    let plan = with_mkinitcpio().plan_with(&Rules::default(), &mut cachyos_news());

    installs(&plan, "editor");
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning
                .starts_with("\"CachyOS November 2026 Release\" could not be read")),
        "{:?}",
        plan.warnings()
    );
}

#[test]
fn a_cachyos_post_on_another_site_is_not_fetched() {
    let elsewhere = "https://example.org/2611-november-release/";
    let mut news = Recorded::new()
        .feed(
            CACHYOS_BLOG,
            vec![NewsItem {
                id: NOVEMBER.to_owned(),
                title: "CachyOS November 2026 Release".to_owned(),
                link: elsewhere.to_owned(),
                published: days_ago(1),
                body: String::new(),
            }],
        )
        .page(
            elsewhere,
            "Manual changes for existing users: reinstall chwd Download:",
        );

    let plan = with_mkinitcpio().plan_with(&Rules::default(), &mut news);

    installs(&plan, "editor");
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("is not on https://cachyos.org/")),
        "{:?}",
        plan.warnings()
    );
}

#[test]
fn news_that_cannot_be_read_is_a_warning_not_a_hold() {
    let plan = with_mkinitcpio().plan_with(&Rules::default(), &mut Recorded::new().news_down());

    installs(&plan, "editor");
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("news"))
    );
}

#[test]
fn with_nothing_to_install_the_news_is_not_read() {
    let mut recorded = mkinitcpio_news(days_ago(2));
    let machine = Machine::new()
        .installed([pkg("editor", "1.1-1")])
        .repo("extra", [pkg("editor", "1.1-1")]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(plan.news(), []);
    assert_eq!(recorded.news.reads, 0);
}

/// The older builds have waited their days, or will, and fit.
#[test]
fn what_pacman_ignores_or_news_is_about_takes_no_older_build() {
    let machine = nvidia_machine("625.10.01-1", "625.10.01");
    let plan = |ignored: &[&str], news: Vec<NewsItem>| {
        let machine = ignored
            .iter()
            .fold(machine.clone(), |machine, name| machine.ignoring(name));
        let mut recorded = Recorded::new()
            .feed(ARCH_NEWS, news)
            .archived(KERNEL_REPO, "linux-a", "7.3.8-2", days_ago(16), &[])
            .archived(KERNEL_REPO, "linux-a-headers", "7.3.8-2", days_ago(16), &[])
            .archived(
                KERNEL_REPO,
                "linux-a-nvidia",
                "7.3.8-2",
                days_ago(16),
                &["linux-a=7.3.8-2", "nvidia-utils=620.85.02"],
            );
        machine.plan_with(&Rules::default(), &mut recorded)
    };
    let older = |plan: &Plan| {
        let builds = plan.archived().iter().map(|entry| &entry.build);
        let waiting = plan.upcoming().iter().flat_map(|group| &group.builds);
        builds
            .chain(waiting.map(|entry| &entry.build))
            .filter(|build| build.name.starts_with("linux-a"))
            .count()
    };

    assert_ne!(older(&plan(&[], vec![])), 0);
    for ignored in ["linux-a", "linux-a-nvidia"] {
        let plan = plan(&[ignored], vec![]);
        assert_eq!(older(&plan), 0, "{ignored}");
        assert_eq!(holds(&plan, ignored), &HoldReason::Ignored);
    }
    for named in ["linux-a", "linux-a-nvidia"] {
        let title = format!("{named} 7.4 requires manual intervention");
        let plan = plan(&[], vec![news_item(named, &title, days_ago(1))]);
        assert_eq!(older(&plan), 0, "{named}");
        assert!(matches!(holds(&plan, named), HoldReason::UnreadNews { .. }));
    }
}

/// The older driver has waited its days, and its 32-bit libraries fit it
/// alone.
#[test]
fn an_older_driver_brings_nothing_that_is_ignored() {
    let machine = Machine::new()
        .installed([
            pkg("nvidia-utils", "615-1"),
            pkg("lib32-nvidia-utils", "615-1").depends("nvidia-utils=615"),
        ])
        .repo(
            KERNEL_REPO,
            [
                pkg("nvidia-utils", "625-1").built(days_ago(3)),
                pkg("lib32-nvidia-utils", "625-1")
                    .depends("nvidia-utils=625")
                    .built(days_ago(3)),
            ],
        );
    let older = |machine: Machine| {
        let mut recorded = Recorded::new()
            .archived(KERNEL_REPO, "nvidia-utils", "620-1", days_ago(30), &[])
            .archived(
                KERNEL_REPO,
                "lib32-nvidia-utils",
                "620-1",
                days_ago(30),
                &["nvidia-utils=620"],
            );
        let plan = machine.plan_with(&Rules::default(), &mut recorded);
        plan.archived().len()
    };

    assert_eq!(older(machine.clone()), 2);
    assert_eq!(older(machine.ignoring("lib32-nvidia-utils")), 0);
}

/// The headers need the kernel at no version, and with them alone DKMS
/// removes the modules of the kernel that stays.
#[test]
fn a_kernel_that_is_ignored_keeps_its_headers() {
    let plan = nvidia_machine("620.85.02-1", "620.85.02")
        .ignoring("linux-a")
        .plan();

    assert_eq!(waits_for(&plan, "linux-a-headers"), "linux-a");
    installs(&plan, "linux-b-headers");
}

#[test]
fn the_rest_waits_for_a_new_glibc_that_is_ignored_and_not_for_an_old_one() {
    let machine = |age| {
        Machine::new()
            .installed([pkg("glibc", "2.44-1"), pkg("editor", "1-1")])
            .repo(
                "core",
                [
                    pkg("glibc", "2.45-1").built(days_ago(age)),
                    pkg("editor", "2-1"),
                ],
            )
            .ignoring("glibc")
    };

    holds(&machine(1).plan(), "editor");
    installs(&machine(40).plan(), "editor");
}

/// A build kept: its package, version and age in days, what it needs, and the
/// kernel release its files are for.
type KeptArch<'t> = (&'t str, &'t str, i64, &'t str, &'t str);

fn kept_arch(builds: &[KeptArch<'_>]) -> Kept {
    let mut kept = Kept::default();
    for &(name, version, age, depends, release) in builds {
        let release = (!release.is_empty()).then(|| release.to_owned());
        let kernels = if name.starts_with("linux") {
            KernelFiles {
                kernel: release,
                ..KernelFiles::default()
            }
        } else {
            KernelFiles {
                modules: release.into_iter().collect(),
                ..KernelFiles::default()
            }
        };
        kept.add(KeptBuild {
            build: ArchivedBuild {
                name: name.to_owned(),
                version: version.to_owned(),
                repository: "extra".to_owned(),
                url: format!("https://mirror.example/{name}-{version}-any.pkg.tar.zst"),
                published: days_ago(age),
                size: Some(1),
            },
            base: name.to_owned(),
            depends: names_in(depends),
            provides: Vec::new(),
            kernels,
        });
    }
    kept
}

/// Arch's two kernels and the driver, with a module for each that needs it at
/// no version. The newest `linux` is `age` days old, and the rest a day.
fn arch_machine(age: i64) -> Machine {
    let module = |name: &str, kernel: &str, driver: &str| {
        pkg(name, &format!("{driver}-8"))
            .depends(kernel)
            .depends(&format!("nvidia-utils={driver}"))
    };
    let offered = |package: Pkg, age| package.without_files().built(days_ago(age));
    Machine::new()
        .installed([
            pkg("linux", "7.3.8-1").kernel(),
            pkg("linux-lts", "6.18.3-1").kernel(),
            module("nvidia-open", "linux", "620").module("7.3.8-1-linux"),
            module("nvidia-open-lts", "linux-lts", "620").module("6.18.3-1-linux-lts"),
            pkg("nvidia-utils", "620-1"),
            pkg("lib32-nvidia-utils", "620-1").depends("nvidia-utils=620"),
        ])
        .repo(
            "extra",
            [
                offered(pkg("linux", "7.4.2-1"), age),
                offered(pkg("linux-lts", "6.18.9-1"), 1),
                offered(module("nvidia-open", "linux", "625"), 1),
                offered(module("nvidia-open-lts", "linux-lts", "625"), 1),
                offered(pkg("nvidia-utils", "625-1"), 1),
                offered(
                    pkg("lib32-nvidia-utils", "625-1").depends("nvidia-utils=625"),
                    1,
                ),
            ],
        )
}

/// What installs on `machine` with `kept`, from either place.
fn installed_with(machine: &Machine, kept: &[KeptArch<'_>]) -> Vec<String> {
    let mut local = Local {
        kept: kept_arch(kept),
        ..Local::default()
    };
    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);
    let older = archived_versions(&plan).into_iter().map(|(name, _)| name);
    let mut names: Vec<String> = older
        .chain(installed_by(&plan))
        .map(str::to_owned)
        .collect();
    names.sort();
    names
}

/// A fault here starts a computer with no graphics or no network.
#[test]
fn a_kernel_its_modules_and_their_driver_install_only_as_a_set_that_fits() {
    const NEW: &str = "7.4.1-1-linux";
    const LINUX: KeptArch<'_> = ("linux", "7.4.1-1", 16, "", NEW);
    const DRIVER: KeptArch<'_> = ("nvidia-utils", "621-1", 16, "", "");
    const LIB32: KeptArch<'_> = ("lib32-nvidia-utils", "621-1", 16, "nvidia-utils=621", "");
    const LTS: KeptArch<'_> = (
        "nvidia-open-lts",
        "621-1",
        16,
        "linux-lts nvidia-utils=621",
        "6.18.3-1-linux-lts",
    );
    let same_driver = |age, release| {
        let needs = "linux nvidia-utils=620";
        ("nvidia-open", "620-9", age, needs, release)
    };
    let next_driver = |release| {
        let needs = "linux nvidia-utils=621";
        ("nvidia-open", "621-1", 16, needs, release)
    };

    for (why, kept, installs) in [
        (
            "the module is for that kernel",
            vec![LINUX, same_driver(16, NEW)],
            vec!["linux", "nvidia-open"],
        ),
        (
            "a module built again for a later kernel leaves the one before",
            vec![
                LINUX,
                same_driver(16, NEW),
                (
                    "nvidia-open",
                    "620-10",
                    9,
                    "linux nvidia-utils=620",
                    "7.4.2-1-linux",
                ),
            ],
            vec!["linux", "nvidia-open"],
        ),
        ("no module is kept", vec![LINUX], vec![]),
        (
            "the module is for another build of the kernel",
            vec![LINUX, same_driver(16, "7.4.0-1-linux")],
            vec![],
        ),
        (
            "the module's file was not read",
            vec![LINUX, same_driver(16, "")],
            vec![],
        ),
        (
            "the kernel's file was not read",
            vec![("linux", "7.4.1-1", 16, "", ""), same_driver(16, NEW)],
            vec![],
        ),
        (
            "the module's own wait is not over",
            vec![LINUX, same_driver(5, NEW)],
            vec![],
        ),
        (
            "the module needs a driver that is not kept",
            vec![LINUX, next_driver(NEW)],
            vec![],
        ),
        (
            "the driver leaves the other kernel's module behind",
            vec![LINUX, next_driver(NEW), DRIVER, LIB32],
            vec![],
        ),
        (
            "the driver leaves its 32-bit libraries behind",
            vec![LINUX, next_driver(NEW), DRIVER, LTS],
            vec![],
        ),
        (
            "both modules fit the driver, one on the kernel that stays",
            vec![LINUX, next_driver(NEW), DRIVER, LIB32, LTS],
            vec![
                "lib32-nvidia-utils",
                "linux",
                "nvidia-open",
                "nvidia-open-lts",
                "nvidia-utils",
            ],
        ),
        (
            "the driver alone moves, with a module for each kernel installed",
            vec![next_driver("7.3.8-1-linux"), DRIVER, LIB32, LTS],
            vec![
                "lib32-nvidia-utils",
                "nvidia-open",
                "nvidia-open-lts",
                "nvidia-utils",
            ],
        ),
    ] {
        assert_eq!(installed_with(&arch_machine(1), &kept), installs, "{why}");
    }
}

#[test]
fn a_report_on_any_part_or_its_wait_holds_the_whole_set() {
    let set = [
        ("linux", "7.4.1-1", "", "7.4.1-1-linux"),
        ("nvidia-utils", "621-1", "", ""),
        (
            "nvidia-open",
            "621-1",
            "linux nvidia-utils=621",
            "7.4.1-1-linux",
        ),
        ("lib32-nvidia-utils", "621-1", "nvidia-utils=621", ""),
        (
            "nvidia-open-lts",
            "621-1",
            "linux-lts nvidia-utils=621",
            "6.18.3-1-linux-lts",
        ),
    ];
    let older = |mut found: Recorded, waiting: &str| {
        let kept = set.map(|(name, version, needs, release)| {
            let age = if name == waiting { 5 } else { 16 };
            (name, version, age, needs, release)
        });
        let mut local = Local {
            kept: kept_arch(&kept),
            ..Local::default()
        };
        let plan = arch_machine(1).plan_settled(&Rules::default(), &mut found, &mut local);
        archived_versions(&plan).len()
    };

    assert_eq!(older(Recorded::new(), ""), set.len());
    for (name, version, ..) in set {
        let reported = || {
            Recorded::new()
                .reported(name, "black screen", "", days_ago(3))
                .about_versions(&[version])
        };
        assert_eq!(older(reported(), ""), 0, "{name}");
        // Arch closes it once the next version has the fix.
        let fixed_since = reported().closed(days_ago(2));
        assert_eq!(older(fixed_since, ""), 0, "{name}");
        assert_eq!(older(Recorded::new(), name), 0, "{name}");
    }
}

/// What a repository offers need not match: a module follows its kernel by a
/// day, or is for the kernel before.
#[test]
fn a_kernel_offered_installs_only_with_a_module_known_to_be_for_it() {
    const NEEDS: &str = "linux nvidia-utils=620";
    const BEFORE: &str = "7.4.1-1-linux";
    const OFFERED: &str = "7.4.2-1-linux";
    let linux = |age| ("linux", "7.4.2-1", age, "", OFFERED);
    let module = |age, release| ("nvidia-open", "620-9", age, NEEDS, release);
    let urgent = || Recorded::new().flaw("CVE-2026-1", true, "linux", "7.3.8-1", "7.4.2-1");
    let reported = || {
        let reported = urgent().reported("nvidia-open", "black screen", "", days_ago(0));
        reported.about_versions(&["620-9"])
    };

    for (why, [kernel, age], found, kept, installs) in [
        (
            "both are for one another",
            [20, 20],
            Recorded::new(),
            vec![linux(20), module(20, OFFERED)],
            vec!["linux 7.4.2-1", "nvidia-open 620-9"],
        ),
        (
            "neither file was read",
            [20, 20],
            Recorded::new(),
            vec![],
            vec![],
        ),
        (
            "the module is for the kernel before",
            [20, 20],
            Recorded::new(),
            vec![linux(20), module(20, BEFORE)],
            vec![],
        ),
        (
            "the module is for the kernel before, which has waited too",
            [20, 20],
            Recorded::new(),
            vec![
                linux(20),
                module(20, BEFORE),
                ("linux", "7.4.1-1", 24, "", BEFORE),
            ],
            vec!["linux 7.4.1-1", "nvidia-open 620-9"],
        ),
        (
            "the module offered is for a later kernel, and the one before fits",
            [20, 1],
            Recorded::new(),
            vec![
                linux(20),
                module(1, "7.4.3-1-linux"),
                ("nvidia-open", "620-8.1", 20, NEEDS, OFFERED),
            ],
            vec!["linux 7.4.2-1", "nvidia-open 620-8.1"],
        ),
        (
            "the module was built again for the same kernel a day ago",
            [20, 1],
            Recorded::new(),
            vec![
                linux(20),
                module(1, OFFERED),
                ("nvidia-open", "620-8.1", 20, NEEDS, OFFERED),
            ],
            vec![],
        ),
        (
            "an urgent fix, before its module is built",
            [0, 9],
            urgent(),
            vec![linux(0), module(9, BEFORE)],
            vec![],
        ),
        (
            "an urgent fix brings the module made for it",
            [0, 0],
            urgent(),
            vec![linux(0), module(0, OFFERED)],
            vec!["linux 7.4.2-1", "nvidia-open 620-9"],
        ),
        (
            "an urgent fix, with a report on the module made for it",
            [0, 0],
            reported(),
            vec![linux(0), module(0, OFFERED)],
            vec![],
        ),
    ] {
        let mut found = found;
        let mut local = Local {
            kept: kept_arch(&kept),
            ..Local::default()
        };
        let machine = arch_graphics(kernel, ("620", age));
        let plan = machine.plan_settled(&Rules::default(), &mut found, &mut local);
        assert_eq!(versions_installed(&plan), installs, "{why}");
    }
}

/// Nothing tells the package manager that the kernel goes with it.
#[test]
fn a_kernel_waits_with_a_module_whose_driver_is_no_longer_offered() {
    let offered = |package: Pkg, age| package.without_files().built(days_ago(age));
    let machine = Machine::new()
        .installed([
            pkg("linux", "7.3.8-1").kernel(),
            pkg("nvidia-open", "620-7")
                .depends("linux")
                .depends("nvidia-utils=620")
                .module("7.3.8-1-linux"),
            pkg("nvidia-utils", "620-1"),
        ])
        .repo(
            "extra",
            [
                offered(pkg("linux", "7.4.2-1"), 16),
                offered(
                    pkg("nvidia-open", "624-1")
                        .depends("linux")
                        .depends("nvidia-utils=624"),
                    15,
                ),
                offered(pkg("nvidia-utils", "625-1"), 1),
            ],
        );
    let needs = "linux nvidia-utils=624";
    let kept = [
        ("linux", "7.4.2-1", 16, "", "7.4.2-1-linux"),
        ("nvidia-open", "624-1", 15, needs, "7.4.2-1-linux"),
    ];

    assert_eq!(installed_with(&machine, &kept), [""; 0]);
}

/// The name, source, installed, kept and offered versions of a package, and the
/// kernel it has a module for, with the releases its installed and its kept build
/// are for.
type Part<'t> = (&'t str, &'t str, [&'t str; 3], Option<[&'t str; 3]>);

/// What installs of `parts`, whose kept builds have waited and whose offered
/// ones have not.
fn installed_of(parts: &[Part<'_>]) -> Vec<String> {
    let mut machine = Machine::new();
    let mut offered = Vec::new();
    let mut kept = Kept::default();
    for &(name, base, [installed, waited, newest], made_for) in parts {
        let is_kernel = made_for.is_none() && name.starts_with("linux");
        let build = |version: &str| {
            let package = pkg(name, version).base(base);
            made_for.map_or(package.clone(), |[kernel, ..]| package.depends(kernel))
        };
        let now = build(installed);
        machine = machine.installed([match made_for {
            Some([_, release, _]) => now.module(release),
            None if is_kernel => now.kernel(),
            None => now,
        }]);
        offered.push(build(newest).without_files().built(days_ago(1)));
        let own = |version: &str| is_kernel.then(|| format!("{version}-{name}"));
        let needs = made_for.map_or("", |[kernel, ..]| kernel);
        let modules = made_for.map(|[.., release]| release.to_owned());
        let newest_modules = made_for.map(|_| "9-9-other".to_owned());
        for (version, age, release) in [
            (waited, 16, own(waited).or(modules)),
            (newest, 1, own(newest).or(newest_modules)),
        ] {
            let release = release.unwrap_or_default();
            let build = [(name, version, age, needs, &*release)];
            for build in kept_arch(&build).of("extra", name) {
                kept.add(KeptBuild {
                    base: base.to_owned(),
                    ..build.clone()
                });
            }
        }
    }
    let machine = machine.repo("extra", offered);
    let mut local = Local {
        kept,
        ..Local::default()
    };
    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);
    versions_installed(&plan)
}

/// As Arch builds `r8168` and `r8168-lts`, or a module with its driver or with
/// its kernel.
#[test]
fn modules_from_a_shared_source_all_fit_and_install_once() {
    const LINUX: Part<'_> = ("linux", "linux", ["7.3.8-1", "7.4.1-1", "7.4.2-1"], None);
    const LTS: Part<'_> = (
        "linux-lts",
        "linux-lts",
        ["6.18.3-1", "6.18.5-1", "6.18.9-1"],
        None,
    );
    const NOW: &str = "7.3.8-1-linux";
    const NEXT: &str = "7.4.1-1-linux";
    const LTS_NEXT: &str = "6.18.5-1-linux-lts";
    let network = |name, kernel, now, next| {
        let versions = ["1-1", "1-5", "1-9"];
        (name, "r8168", versions, Some([kernel, now, next]))
    };
    let r8168 = network("r8168", "linux", NOW, NEXT);
    let for_lts = |next| network("r8168-lts", "linux-lts", "6.18.3-1-linux-lts", next);
    let driver_versions = ["620-1", "621-1", "625-1"];
    let driver = ("nvidia-utils", "nvidia-utils", driver_versions, None);
    let with_driver = |next| {
        let made_for = Some(["linux", NOW, next]);
        ("nvidia-open", "nvidia-utils", driver_versions, made_for)
    };
    let with_kernel = ("linux-zfs", "linux", LINUX.2, Some(["linux", NOW, NEXT]));

    let fits: [(&[Part<'_>], &[&str]); 3] = [
        (
            &[LINUX, LTS, r8168, for_lts(LTS_NEXT)],
            &[
                "linux 7.4.1-1",
                "linux-lts 6.18.5-1",
                "r8168 1-5",
                "r8168-lts 1-5",
            ],
        ),
        (
            &[LINUX, driver, with_driver(NEXT)],
            &["linux 7.4.1-1", "nvidia-open 621-1", "nvidia-utils 621-1"],
        ),
        (
            &[LINUX, with_kernel],
            &["linux 7.4.1-1", "linux-zfs 7.4.1-1"],
        ),
    ];
    for (parts, installs) in fits {
        assert_eq!(installed_of(parts), installs);
    }
    let one_is_for_another = [
        installed_of(&[LINUX, LTS, r8168, for_lts("6.18.4-1-linux-lts")]),
        installed_of(&[LINUX, driver, with_driver("7.4.0-1-linux")]),
    ];
    for installs in one_is_for_another {
        assert_eq!(installs, [""; 0]);
    }
}

/// The kernel offered has waited, and a newer module, for a newer driver, is a
/// day old.
#[test]
fn a_kernel_offered_installs_with_the_module_kept_for_it() {
    let needs = "linux nvidia-utils=620";
    let kept = |release| {
        kept_arch(&[
            ("linux", "7.4.2-1", 16, "", "7.4.2-1-linux"),
            ("nvidia-open", "620-9", 16, needs, release),
        ])
    };
    let plan = |release, picks: Option<Vec<Pick>>| {
        let mut local = Local {
            kept: kept(release),
            picks,
            ..Local::default()
        };
        let rules = Rules::default();
        arch_machine(16).plan_settled(&rules, &mut Recorded::new(), &mut local)
    };
    let installs = |plan: &Plan| (installed_by(plan).len(), archived_versions(plan).len());

    let recommended = plan("7.4.2-1-linux", None);
    assert_eq!(installed_by(&recommended), ["linux"]);
    assert_eq!(archived_versions(&recommended), [("nvidia-open", "620-9")]);
    assert_eq!(installs(&plan("7.4.1-1-linux", None)), (0, 0));

    let pick = |name: &str, version: &str| Pick {
        name: name.to_owned(),
        version: version.to_owned(),
        reasons: Vec::new(),
        provider: None,
    };
    let both = vec![pick("linux", "7.4.2-1"), pick("nvidia-open", "620-9")];
    for (picks, installed) in [(both.clone(), (1, 1)), (both[..1].to_vec(), (0, 0))] {
        assert_eq!(installs(&plan("7.4.2-1-linux", Some(picks))), installed);
    }
}

/// A kernel of CachyOS's, whose module says which build of it and of the driver
/// it needs, beside Arch's.
#[test]
fn a_driver_moves_only_with_the_modules_of_every_kernel() {
    let cachyos = |version: &str, driver: &str| kernel("linux-a", version, Some(driver));
    let machine = arch_machine(1)
        .installed(cachyos("7.3.8-1", "620"))
        .repo("cachyos", offered(cachyos("7.4.2-1", "625"), days_ago(1)));
    let installs = |builds: &[KeptArch<'_>]| {
        let mut kept = kept_arch(builds);
        for build in cachyos("7.4.1-1", "621") {
            kept.add(KeptBuild {
                build: ArchivedBuild {
                    name: build.name().to_owned(),
                    version: "7.4.1-1".to_owned(),
                    repository: "cachyos".to_owned(),
                    url: format!("https://mirror.example/{}", build.file_name()),
                    published: days_ago(16),
                    size: Some(1),
                },
                base: "linux-a".to_owned(),
                depends: match build.name() {
                    "linux-a-nvidia" => names_in("linux-a=7.4.1-1 nvidia-utils=621"),
                    "linux-a-headers" => names_in("linux-a"),
                    _ => Vec::new(),
                },
                provides: Vec::new(),
                kernels: KernelFiles::default(),
            });
        }
        let mut local = Local {
            kept,
            ..Local::default()
        };
        let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);
        archived_versions(&plan).len()
    };
    let (needs, lts_needs) = ("linux nvidia-utils=621", "linux-lts nvidia-utils=621");
    let builds = [
        ("nvidia-utils", "621-1", 16, "", ""),
        ("lib32-nvidia-utils", "621-1", 16, "nvidia-utils=621", ""),
        ("nvidia-open", "621-1", 16, needs, "7.3.8-1-linux"),
        (
            "nvidia-open-lts",
            "621-1",
            16,
            lts_needs,
            "6.18.3-1-linux-lts",
        ),
    ];

    assert_eq!(installs(&builds), 7);
    assert_eq!(installs(&builds[..3]), 0);
}

#[test]
fn a_kernel_with_a_module_from_the_aur_takes_no_older_build() {
    let linux = ("linux", "7.4.1-1", 16, "", "7.4.1-1-linux");
    let machine = |others: Vec<Pkg>| {
        let offered = pkg("linux", "7.4.2-1").without_files().built(days_ago(1));
        Machine::new()
            .installed([pkg("linux", "7.3.8-1").kernel()])
            .installed(others)
            .repo("extra", [offered])
    };
    let from_the_aur = machine(vec![pkg("r8168", "1-1").module("7.3.8-1-linux")]);
    // Neither has a module for the kernel that waits.
    let for_others = machine(vec![
        pkg("linux-lts", "6.18.3-1").kernel(),
        pkg("r8168-lts", "1-1").module("6.18.3-1-linux-lts"),
        pkg("linux-mainline", "7.5.0-1").kernel(),
    ]);

    assert_eq!(installed_with(&from_the_aur, &[linux]), [""; 0]);
    assert_eq!(installed_with(&for_others, &[linux]), ["linux"]);
}

#[test]
fn a_kernel_s_whole_set_is_worth_keeping() {
    let mut local = Local::default();
    arch_machine(1).plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

    let names = local.worth_keeping.iter().map(|kept| &*kept.build.name);
    assert_eq!(
        names.collect::<Vec<_>>(),
        [
            "lib32-nvidia-utils",
            "linux",
            "linux-lts",
            "nvidia-open",
            "nvidia-open-lts",
            "nvidia-utils",
        ]
    );
}

/// Arch's kernel, its graphics module and the driver, each with a new build
/// this many days old. The module's fits `driver`.
fn arch_graphics(kernel: i64, driver: (&str, i64)) -> Machine {
    let (version, age) = driver;
    let needs_driver = format!("nvidia-utils={version}");
    Machine::new()
        .installed([
            pkg("linux", "7.3.8-1").kernel(),
            pkg("nvidia-open", "620-8")
                .depends("linux")
                .depends("nvidia-utils=620")
                .module("7.3.8-1-linux"),
            pkg("nvidia-utils", "620-1"),
        ])
        .repo(
            "extra",
            [
                pkg("linux", "7.4.2-1")
                    .without_files()
                    .built(days_ago(kernel)),
                pkg("nvidia-open", &format!("{version}-9"))
                    .depends("linux")
                    .depends(&needs_driver)
                    .built(days_ago(age)),
                pkg("nvidia-utils", &format!("{version}-1")).built(days_ago(age)),
            ],
        )
}

/// What installs, from either place.
fn versions_installed(plan: &Plan) -> Vec<String> {
    let packages = plan.packages().iter();
    let offered = packages
        .filter(|entry| entry.status == Status::Install)
        .map(|entry| (&*entry.package.name, &*entry.package.version));
    let mut installed: Vec<String> = offered
        .chain(archived_versions(plan))
        .map(|(name, version)| format!("{name} {version}"))
        .collect();
    installed.sort();
    installed
}

fn installed_by(plan: &Plan) -> Vec<&str> {
    let packages = plan.packages().iter();
    packages
        .filter(|entry| entry.status == Status::Install)
        .map(|entry| entry.package.name.as_str())
        .collect()
}

#[test]
fn a_kernel_and_the_module_built_for_it_install_together() {
    let rules = Rules::default();
    let plan_with = |machine: Machine, mut found: Recorded| {
        let needs = "linux nvidia-utils=620";
        let mut local = Local {
            kept: kept_arch(&[
                ("linux", "7.4.2-1", 20, "", "7.4.2-1-linux"),
                ("nvidia-open", "620-9", 20, needs, "7.4.2-1-linux"),
            ]),
            ..Local::default()
        };
        machine.plan_settled(&rules, &mut found, &mut local)
    };
    let plan = |machine| plan_with(machine, Recorded::new());
    let reported = Recorded::new()
        .reported("nvidia-open", "black screen", "", days_ago(3))
        .about_versions(&["620-9"]);

    let ready = plan(arch_graphics(20, ("620", 20)));
    assert_eq!(installed_by(&ready), ["linux", "nvidia-open"]);
    let waiting = [
        plan(arch_graphics(20, ("620", 20)).ignoring("linux")),
        plan(arch_graphics(20, ("620", 20)).ignoring("nvidia-open")),
        plan_with(arch_graphics(20, ("620", 20)), reported),
    ];
    for plan in &waiting {
        assert_eq!(installed_by(plan), Vec::<&str>::new());
    }
}

#[test]
fn a_kernel_and_the_module_built_for_it_are_checked_together() {
    let plan = arch_graphics(5, ("620", 5)).plan_with(&Rules::default(), &mut Recorded::new());

    let sets: Vec<_> = plan.sets().iter().map(|set| &set.packages).collect();
    assert_eq!(sets, [&["linux", "nvidia-open"]]);
}

#[test]
fn a_kernel_waits_for_its_module_s_new_build_even_with_an_urgent_fix() {
    let machine = |module: Pkg| {
        Machine::new()
            .installed([pkg("linux", "7.3.8-1").kernel(), module.clone()])
            .repo(
                "extra",
                [
                    pkg("linux", "7.4.2-1").without_files().built(days_ago(20)),
                    module.without_files(),
                ],
            )
    };
    let module = || pkg("nvidia-open", "620-8").depends("linux");
    let urgent = || Recorded::new().flaw("CVE-2026-1", true, "linux", "7.3.8-1", "7.4.0-1");
    let plan =
        |module: Pkg, mut found: Recorded| machine(module).plan_with(&Rules::default(), &mut found);

    for found in [Recorded::new(), urgent()] {
        let plan = plan(module().module("7.3.8-1-linux"), found);
        assert_eq!(installed_by(&plan), Vec::<&str>::new());
        assert_eq!(
            holds(&plan, "linux"),
            &HoldReason::NeededByHeld {
                waits_for: "nvidia-open".to_owned(),
                dependency: "linux".to_owned(),
            }
        );
    }
    assert_eq!(installed_by(&plan(module(), urgent())), ["linux"]);
}

#[test]
fn a_package_with_no_module_leaves_the_kernel_its_older_builds() {
    let machine = Machine::new()
        .installed([
            pkg("linux", "7.3.8-1").kernel(),
            pkg("kernel-tools", "1-1").depends("linux"),
        ])
        .repo(
            "extra",
            [pkg("linux", "7.4.2-1").without_files().built(days_ago(1))],
        );
    let kept = [("linux", "7.4.1-1", 16, "", "7.4.1-1-linux")];

    assert_eq!(installed_with(&machine, &kept), ["linux"]);
}

#[test]
fn a_kernel_behind_its_module_catches_up() {
    let module = |version: &str| pkg("nvidia-open", version).depends("linux");
    let linux = |age| {
        let build = pkg("linux", "7.4.2-1").without_files();
        build.built(days_ago(age))
    };
    let installed = [
        pkg("linux", "7.3.8-1").kernel(),
        module("620-9").module("7.4.2-1-linux"),
    ];
    let machine = Machine::new().installed(installed);
    let newer_module = module("620-10").without_files().built(days_ago(1));
    let same_module = module("620-9").without_files();

    for offered in [same_module, newer_module] {
        let machine = machine.clone().repo("extra", [linux(20), offered]);
        let read = ("linux", "7.4.2-1", 20, "", "7.4.2-1-linux");
        assert_eq!(installed_with(&machine, &[read]), ["linux"]);
    }
}
