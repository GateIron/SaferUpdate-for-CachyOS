// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The report rule on small made-up machines: which builds a problem
//! reported to Arch or to CachyOS holds, and for how long.

mod support;

use saferupdate_core::kept::Kept;
use saferupdate_core::plan::{HoldReason, Plan, PlanEntry, Status};
use saferupdate_core::planner::Local;
use saferupdate_core::rules::Rules;
use support::{Machine, Pkg, Recorded, days_ago, holds, installs, pkg};

const DAY: i64 = 86_400;

/// The Wi-Fi firmware, installed at 20261110-1 and offered at `version`, out
/// since `published`, with an editor that no report is about.
fn firmware(version: &str, published: i64) -> Machine {
    let base = "linux-firmware";
    Machine::new()
        .installed([
            pkg("linux-firmware-atheros", "20261110-1").base(base),
            pkg("editor", "1-1"),
        ])
        .repo(
            "core",
            [
                pkg("linux-firmware-atheros", version)
                    .base(base)
                    .published(published),
                pkg("editor", "2-1"),
            ],
        )
}

const TITLE: &str = "linux-firmware-atheros 20261224 wifi fails to initialize";

/// The report about it, opened two days ago.
fn reported() -> Recorded {
    let text = "ath11k_pci fails to load its firmware\n* config and/or log files:";
    Recorded::new().reported("linux-firmware", TITLE, text, days_ago(2))
}

fn plan(machine: &Machine, recorded: &mut Recorded) -> Plan {
    machine.plan_with(&Rules::default(), recorded)
}

/// The titles of the problems the firmware waits for, and until when.
fn problems(plan: &Plan) -> (Vec<&str>, Option<i64>) {
    match holds(plan, "linux-firmware-atheros") {
        HoldReason::ReportedProblem {
            problems,
            qualifies,
        } => {
            let titles = problems.iter().map(|problem| problem.title.as_str());
            (titles.collect(), *qualifies)
        }
        other => panic!("it waits because {other}"),
    }
}

#[test]
fn a_build_with_a_serious_report_waits_and_the_rest_installs() {
    let plan = plan(&firmware("20261224-1", days_ago(3)), &mut reported());

    assert_eq!(problems(&plan), (vec![TITLE], None));
    installs(&plan, "editor");
}

#[test]
fn a_build_made_since_that_says_it_fixes_the_problem_installs() {
    let machine = firmware("20261224-2", days_ago(1));
    let fixed = "20261224-2: Revert ath11k update";

    installs(
        &plan(&machine, &mut reported().changed(fixed, days_ago(1))),
        "linux-firmware-atheros",
    );
    installs(
        &plan(
            &machine,
            &mut reported().changed("New release, closes #1", days_ago(1)),
        ),
        "linux-firmware-atheros",
    );
}

#[test]
fn a_build_made_since_waits_when_nothing_says_it_fixes_the_problem() {
    let machine = firmware("20261224-2", days_ago(1));
    let waits = |mut recorded: Recorded| {
        assert_eq!(problems(&plan(&machine, &mut recorded)).0, [TITLE]);
    };

    waits(reported());
    // Of another part, and not a fix.
    waits(reported().changed("20261224-2: Fix amdgpu firmware", days_ago(1)));
    waits(reported().changed("20261224-2: Update ath11k", days_ago(1)));
    // Of a word in its text alone, as any form or log has.
    waits(reported().changed("20261224-2: Fix license files", days_ago(1)));
    waits(reported().changed("20261224-2: Fix the order they load in", days_ago(1)));
    // One that may not work, and those only in a later build.
    waits(reported().changed("20261224-2: Try to fix #1", days_ago(1)));
    waits(reported().changed("upgpkg: 20261224-3: Fix wifi (#1)", days_ago(1)));
    waits(reported().changed("upgpkg: 20270105-1: Fix wifi (#1)", days_ago(1)));
    // Before the report, and after the build.
    waits(reported().changed("Revert ath11k update", days_ago(3)));
    waits(reported().changed("Revert ath11k update", days_ago(0)));
}

#[test]
fn a_build_made_since_waits_while_its_changes_cannot_be_read() {
    let machine = firmware("20261224-2", days_ago(1));

    let plan = plan(&machine, &mut reported().changes_down());

    assert_eq!(problems(&plan).0, [TITLE]);
    assert!(plan.warnings()[0].contains("could not be checked"));
}

/// Arch's fix may not be in a build CachyOS made itself.
#[test]
fn a_build_cachyos_made_itself_waits_until_the_report_closes() {
    let part = |name: &str, version: &str| {
        pkg(name, version)
            .base("linux-firmware")
            .published(days_ago(1))
    };
    let [atheros, intel] = ["linux-firmware-atheros", "linux-firmware-intel"];
    let machine = Machine::new()
        .installed([atheros, intel].map(|name| part(name, "20261110-1")))
        .repo("cachyos", [part(atheros, "20261224-2")])
        .repo("core", [part(intel, "20261224-2")]);
    let fixed = "20261224-2: Revert ath11k update";

    let plan = plan(&machine, &mut reported().changed(fixed, days_ago(1)));

    assert_eq!(problems(&plan).0, [TITLE]);
}

/// The firmware in `repository`, in a build made and out as many days ago, and
/// its report opened 12 days ago and closed `closed` days ago.
fn waits_once_closed(repository: &str, (made, out): (i64, i64), closed: i64) -> bool {
    let name = "linux-firmware-atheros";
    let build = |version| pkg(name, version).base("linux-firmware");
    let machine = Machine::new().installed([build("20261110-1")]).repo(
        repository,
        [build("20261224-1")
            .built(days_ago(made))
            .published(days_ago(out))],
    );
    let mut recorded = Recorded::new()
        .reported("linux-firmware", TITLE, "", days_ago(12))
        .closed(days_ago(closed));
    let plan = plan(&machine, &mut recorded);
    let mut entries = plan.packages().iter();
    let waits = entries.any(|entry| entry.package.name == name && entry.status != Status::Install);
    if waits {
        assert_eq!(problems(&plan), (vec![TITLE], None));
    }
    waits
}

/// Arch closes a report once its own package is fixed.
#[test]
fn a_build_cachyos_made_before_the_report_closed_waits_seven_days_more() {
    assert!(waits_once_closed("cachyos", (13, 13), 3));
    assert!(waits_once_closed("cachyos", (4, 4), 3));
    assert!(!waits_once_closed("cachyos", (13, 13), 7));
    // Made before and out after.
    assert!(waits_once_closed("cachyos", (9, 6), 8));
    assert!(!waits_once_closed("cachyos", (9, 7), 8));
}

#[test]
fn a_build_cachyos_made_since_the_report_closed_installs() {
    assert!(!waits_once_closed("cachyos", (2, 2), 3));
}

/// Its fix may not have reached the repository or the mirror yet.
#[test]
fn a_build_with_the_fault_waits_seven_days_after_the_report_closes() {
    assert!(waits_once_closed("core", (13, 13), 0));
    assert!(waits_once_closed("core", (13, 13), 6));
    assert!(!waits_once_closed("core", (13, 13), 7));
}

#[test]
fn the_build_with_arch_s_fix_installs_once_the_report_closes() {
    assert!(!waits_once_closed("core", (4, 4), 3));
}

#[test]
fn one_built_again_waits_after_the_report_closes_unless_it_names_the_release_before() {
    let waits = |version: &str, title: &str| {
        let machine = Machine::new().installed([pkg("viewer", "1.0-1")]).repo(
            "cachyos-extra-v3",
            [pkg("viewer", version)
                .built(days_ago(10))
                .published(days_ago(10))],
        );
        let report = Recorded::new().reported("viewer", title, "", days_ago(12));
        let plan = plan(&machine, &mut report.closed(days_ago(1)));
        plan.package("viewer").unwrap().status != Status::Install
    };

    assert!(waits("2.0-1.1", "viewer 2.0-1 deletes files"));
    assert!(!waits("2.0-2.1", "viewer 2.0-1 deletes files"));
}

#[test]
fn of_what_is_built_from_the_same_source_the_one_named_is_reported() {
    let parts = |version: &str| {
        ["linux-firmware-atheros", "linux-firmware-intel"].map(|name| {
            pkg(name, version)
                .base("linux-firmware")
                .published(days_ago(3))
        })
    };
    let machine = Machine::new()
        .installed(parts("20261110-1"))
        .repo("core", parts("20261224-1"));

    let named = plan(&machine, &mut reported());
    let mut unnamed = Recorded::new().reported("linux-firmware", "20261224 hangs", "", days_ago(2));
    let unnamed = plan(&machine, &mut unnamed);

    assert_eq!(problems(&named).0, [TITLE]);
    assert_eq!(
        holds(&named, "linux-firmware-intel"),
        &HoldReason::SameSource {
            waits_for: "linux-firmware-atheros".to_owned()
        }
    );
    for name in ["linux-firmware-atheros", "linux-firmware-intel"] {
        assert!(matches!(
            holds(&unnamed, name),
            HoldReason::ReportedProblem { .. }
        ));
    }
}

#[test]
fn a_report_about_firmware_holds_it_only_where_a_driver_loads_it() {
    const WIFI: &str = "ath11k/WCN6855/hw2.1/amss.bin";
    const BLUETOOTH: &str = "qca/rampatch_usb_00130200.bin";
    let firmware = |version: &str| {
        let atheros = pkg("linux-firmware-atheros", version)
            .firmware(&[WIFI, BLUETOOTH])
            .base("linux-firmware")
            .published(days_ago(3));
        let intel = pkg("linux-firmware-intel", version)
            .firmware(&["intel/ibt-20-1-3.sfi"])
            .base("linux-firmware")
            .published(days_ago(3));
        [atheros, intel]
    };
    let machine = Machine::new()
        .installed(firmware("20261110-1"))
        .repo("core", firmware("20261224-1").map(Pkg::without_files));
    let failed = format!(
        "mhi mhi0: loading /lib/firmware/{WIFI}.zst failed with error -22\n\
         mhi mhi0: Direct firmware load for {WIFI} failed with error -22"
    );
    let not_found = format!("mhi0: Direct firmware load for {WIFI} failed with error -2");
    let other = "Direct firmware load for iwlwifi-7265-17.ucode failed with error -22";
    let waits = |title: &str, text: &str, loads: &[&str]| {
        let mut recorded = Recorded::new()
            .reported("linux-firmware", title, text, days_ago(2))
            .loads_firmware(loads);
        let plan = plan(&machine, &mut recorded);
        let held = |entry: &&PlanEntry| matches!(entry.status, Status::Hold { .. });
        match plan.packages().iter().filter(held).count() {
            0 => false,
            // They install together or not at all.
            2 => true,
            some => panic!("{some} of the two wait"),
        }
    };

    assert!(waits(TITLE, &failed, &[WIFI]));
    assert!(!waits(TITLE, &failed, &[BLUETOOTH]));
    assert!(!waits(TITLE, "", &["intel/ibt-20-1-3.sfi"]));
    // It may be about any file of the package.
    for text in ["", &not_found, &format!("{failed}\n{other}")] {
        assert!(waits(TITLE, text, &[BLUETOOTH]), "{text}");
    }
    // Or of any package.
    assert!(waits("20261224: no wifi", &failed, &[]));
    assert!(waits(
        "linux-firmware 20261224 broke linux-firmware-atheros",
        "",
        &[]
    ));
}

#[test]
fn a_later_version_waits_seven_days() {
    let version = "20270105-1";

    let early = plan(&firmware(version, days_ago(1)), &mut reported());
    let later = plan(&firmware(version, days_ago(7)), &mut reported());

    assert_eq!(problems(&early), (vec![TITLE], Some(days_ago(1) + 7 * DAY)));
    // Out before the report, it is not named by it.
    installs(&later, "linux-firmware-atheros");
}

#[test]
fn a_report_about_the_version_installed_holds_nothing() {
    let mut about_installed = Recorded::new().reported(
        "linux-firmware",
        "wifi drops with 20261110-1",
        "",
        days_ago(2),
    );

    let plan = plan(&firmware("20261224-1", days_ago(1)), &mut about_installed);

    installs(&plan, "linux-firmware-atheros");
}

#[test]
fn a_report_that_names_no_version_is_about_what_was_out() {
    let mut recorded = Recorded::new().reported("linux-firmware", "wifi is gone", "", days_ago(2));

    let out = plan(&firmware("20261224-1", days_ago(3)), &mut recorded);
    let since = plan(&firmware("20261224-1", days_ago(1)), &mut recorded);

    assert_eq!(problems(&out).0, ["wifi is gone"]);
    installs(&since, "linux-firmware-atheros");
}

#[test]
fn the_versions_a_report_s_form_gives_count() {
    let mut recorded = Recorded::new()
        .reported("linux-firmware", "wifi is gone", "", days_ago(2))
        .about_versions(&["linux-firmware-atheros-20261110-1-any.pkg.tar.zst"]);

    let plan = plan(&firmware("20261224-1", days_ago(3)), &mut recorded);

    installs(&plan, "linux-firmware-atheros");
}

#[test]
fn a_report_counts_sixty_days() {
    let machine = firmware("20261224-1", days_ago(70));
    let opened = |days: i64| Recorded::new().reported("linux-firmware", TITLE, "", days_ago(days));

    assert_eq!(problems(&plan(&machine, &mut opened(59))).0, [TITLE]);
    installs(&plan(&machine, &mut opened(61)), "linux-firmware-atheros");
}

#[test]
fn cachyos_s_report_counts_when_its_title_names_the_build_and_says_it_is_serious() {
    let machine = |published| {
        Machine::new().installed([pkg("firefox", "161.0-1")]).repo(
            "extra",
            [pkg("firefox", "162.0.1-1.1").published(published)],
        )
    };
    let held = |title: &str| {
        let mut recorded = Recorded::new().reported_to_cachyos(title, days_ago(1));
        let plan = plan(&machine(days_ago(2)), &mut recorded);
        plan.packages()
            .iter()
            .any(|entry| matches!(entry.status, Status::Hold { .. }))
    };

    assert!(held("[Bug]: Firefox v162 crashes on start"));
    assert!(!held("[Bug]: Firefox v162 has the wrong icon"));
    assert!(!held("[Bug]: Firefox crashes on start"));
    assert!(!held("[Bug]: firefox-nightly-bin 162 crashes on start"));
    assert!(!held("[Bug]: Firefox v161 crashes on start"));
}

#[test]
fn a_kernel_reported_since_it_was_kept_is_passed_over_for_the_one_before() {
    let kernel = |version: &str, age| {
        pkg("linux-a", version)
            .kernel()
            .without_files()
            .published(days_ago(age))
            .built(days_ago(age))
    };
    let machine = Machine::new()
        .installed([pkg("linux-a", "7.3.8-1").kernel()])
        .repo("cachyos-v3", [kernel("7.4.2-1", 1)]);
    let recorded = Recorded::new()
        .archived("cachyos-v3", "linux-a", "7.4.0-1", days_ago(20), &[])
        .archived("cachyos-v3", "linux-a", "7.4.1-1", days_ago(16), &[]);
    let taken = |plan: &Plan| plan.archived()[0].build.version.clone();

    let mut recorded = recorded;
    assert_eq!(taken(&plan(&machine, &mut recorded)), "7.4.1-1");

    let mut recorded = recorded.reported("linux-a", "7.4.1-1 loses files", "", days_ago(2));
    assert_eq!(taken(&plan(&machine, &mut recorded)), "7.4.0-1");
}

/// A build held for a report and for its days waits for the later of the
/// two, and a report about it itself has no day.
#[test]
fn a_wait_for_time_and_a_report_end_with_the_later() {
    let machine = Machine::new()
        .installed([pkg("linux-a", "7.3.8-1").kernel()])
        .repo(
            "cachyos-v3",
            [pkg("linux-a", "7.4.2-1").without_files().built(days_ago(1))],
        );
    let mut recorded = Recorded::new().reported("linux-a", "7.4.0-1 loses files", "", days_ago(5));

    let plan = plan(&machine, &mut recorded);

    match holds(&plan, "linux-a") {
        HoldReason::ReportedProblem { qualifies, .. } => {
            assert_eq!(*qualifies, Some(days_ago(1) + 14 * DAY));
        }
        other => panic!("it waits because {other}"),
    }
}

#[test]
fn a_person_may_pick_what_a_report_holds() {
    let plan = plan(&firmware("20261224-1", days_ago(3)), &mut reported());

    let entry = plan
        .packages()
        .iter()
        .find(|entry| entry.package.name == "linux-firmware-atheros")
        .unwrap();

    assert!(entry.picking.may_be_picked);
}

#[test]
fn reports_that_cannot_be_updated_are_a_warning_and_the_last_ones_count() {
    let plan = plan(
        &firmware("20261224-1", days_ago(3)),
        &mut reported().reports_down(),
    );

    assert_eq!(problems(&plan).0, [TITLE]);
    assert!(plan.warnings()[0].contains("Only those read before count"));
}

#[test]
fn skipping_the_waits_does_not_let_a_reported_build_through() {
    let machine = firmware("20261224-1", days_ago(3));
    let rules = Rules::default().without_time_waits();
    let plan = machine.plan_at(
        &rules,
        &mut reported(),
        &mut Local {
            kept: Kept::default(),
            ..Local::default()
        },
        days_ago(0),
    );

    assert_eq!(problems(&plan).0, [TITLE]);
}

/// As a report does that says which version works.
#[test]
fn a_report_that_also_names_the_version_installed_counts() {
    let about = |lines: &[&str]| {
        Recorded::new()
            .reported("linux-firmware", "wifi is gone", "", days_ago(2))
            .about_versions(lines)
    };
    let both = || about(&["20261224-1 (fails), 20261110-1 (works)"]);

    let rebuilt = plan(&firmware("20261224-2", days_ago(1)), &mut both());
    let later = plan(&firmware("20270105-1", days_ago(1)), &mut both());

    assert_eq!(problems(&rebuilt), (vec!["wifi is gone"], None));
    assert_eq!(problems(&later).1, Some(days_ago(1) + 7 * DAY));
}

#[test]
fn a_report_about_the_build_installed_does_not_hold_the_next() {
    let mut recorded = Recorded::new().reported(
        "linux-firmware",
        "wifi drops with 20261110-1",
        "",
        days_ago(2),
    );

    let named = plan(&firmware("20261110-2", days_ago(1)), &mut recorded);
    let mut recorded = Recorded::new().reported("linux-firmware", "wifi drops", "", days_ago(2));
    let unnamed = plan(&firmware("20261110-2", days_ago(1)), &mut recorded);

    installs(&named, "linux-firmware-atheros");
    installs(&unnamed, "linux-firmware-atheros");
}

/// CachyOS builds Arch's package again some days after Arch does, and Arch
/// may build its own again with nothing put right.
#[test]
fn a_report_that_names_no_version_is_about_what_is_built_again_soon_after() {
    let machine = |published| {
        Machine::new().installed([pkg("rabbitmq", "4.2-1")]).repo(
            "cachyos-extra-v3",
            [pkg("rabbitmq", "4.3.1-1.1").published(published)],
        )
    };
    let mut recorded = Recorded::new().reported("rabbitmq", "it crashes", "", days_ago(9));

    let soon = plan(&machine(days_ago(8)), &mut recorded);
    let unwaited = Rules::default().without_time_waits();
    let skipped = machine(days_ago(8)).plan_with(&unwaited, &mut recorded);
    let later = plan(&machine(days_ago(1)), &mut recorded);
    let mut recorded = recorded.changed("4.3.1-1: Fix #1", days_ago(8));
    let fixed = plan(&machine(days_ago(8)), &mut recorded);

    for held in [&soon, &skipped] {
        assert!(matches!(
            holds(held, "rabbitmq"),
            HoldReason::ReportedProblem { .. }
        ));
    }
    installs(&later, "rabbitmq");
    installs(&fixed, "rabbitmq");

    let mut unnamed = Recorded::new().reported("linux-firmware", "wifi is gone", "", days_ago(2));
    let rebuilt = plan(&firmware("20261224-2", days_ago(1)), &mut unnamed);
    assert_eq!(problems(&rebuilt).0, ["wifi is gone"]);
}

#[test]
fn a_nul_in_a_report_does_not_stop_the_check() {
    let mut recorded =
        Recorded::new().reported("linux-firmware", "20261224\0 fails", "", days_ago(2));

    let plan = plan(&firmware("20261224-1", days_ago(3)), &mut recorded);

    assert_eq!(problems(&plan).0, ["20261224\0 fails"]);
}
