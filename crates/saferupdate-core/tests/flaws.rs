// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The flaw rule on small made-up machines: what a security flaw a build
//! fixes takes off its wait.

mod support;

use saferupdate_core::plan::{HoldReason, Plan};
use saferupdate_core::rules::Rules;
use support::{Machine, Pkg, Recorded, days_ago, holds, installs, pkg, rules_with};

const DAY: i64 = 86_400;
const REPO: &str = "cachyos-v3";
const FLAW: &str = "CVE-2026-0001";

/// The kernels that fix it: 7.3.9 and later in 7.3, and all from 7.4.1.
const FIXED: [(&str, Option<&str>); 2] = [("7.3.9", Some("7.4")), ("7.4.1", None)];

/// The kernel `name` and, with `driver`, its NVIDIA module for that version.
fn kernel(name: &str, version: &str, driver: Option<&str>, age: i64) -> Vec<Pkg> {
    let module = driver.map(|driver| {
        pkg(&format!("{name}-nvidia"), version)
            .base(name)
            .depends(&format!("{name}={version}"))
            .depends(&format!("nvidia-utils={driver}"))
            .built(days_ago(age))
    });
    [pkg(name, version).kernel().built(days_ago(age))]
        .into_iter()
        .chain(module)
        .collect()
}

fn offered(packages: Vec<Pkg>) -> impl Iterator<Item = Pkg> {
    packages.into_iter().map(Pkg::without_files)
}

/// The kernel, installed at 7.3.8-1 and offered at 7.4.2-1, out `age` days.
fn machine(age: i64) -> Machine {
    Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None, 90))
        .repo(REPO, offered(kernel("linux-a", "7.4.2-1", None, age)))
}

fn plan(machine: &Machine, recorded: &mut Recorded) -> Plan {
    machine.plan_with(&Rules::default(), recorded)
}

fn waits_until(plan: &Plan, name: &str) -> i64 {
    match holds(plan, name) {
        HoldReason::NewBootBuild { qualifies } => *qualifies,
        other => panic!("{name} waits because {other}"),
    }
}

fn taken(plan: &Plan) -> Vec<(&str, &str)> {
    plan.archived()
        .iter()
        .map(|entry| (entry.build.name.as_str(), entry.build.version.as_str()))
        .collect()
}

#[test]
fn a_kernel_that_fixes_a_flaw_under_attack_installs_at_once_and_says_so() {
    let plan = plan(&machine(0), &mut Recorded::new().kernel_flaw(FLAW, &FIXED));

    installs(&plan, "linux-a");
    assert_eq!(
        plan.warnings(),
        [
            "linux-a 7.4.2-1 installs without waiting, as it fixes a security flaw known to be used in attacks: CVE-2026-0001."
        ]
    );
}

#[test]
fn a_kernel_waits_when_the_one_installed_has_the_fix_or_the_one_offered_lacks_it() {
    let waits = |fixed: &[(&str, Option<&str>)]| {
        let plan = plan(&machine(0), &mut Recorded::new().kernel_flaw(FLAW, fixed));
        assert_eq!(waits_until(&plan, "linux-a"), days_ago(0) + 14 * DAY);
        assert_eq!(plan.warnings(), [""; 0]);
    };

    waits(&[("7.3.5", Some("7.4")), ("7.4", None)]);
    waits(&[("7.4.3", None)]);
}

#[test]
fn a_kernel_that_fixes_a_flaw_under_attack_and_is_reported_waits() {
    let mut recorded = Recorded::new()
        .kernel_flaw(FLAW, &FIXED)
        .issue(1, "linux-a 7.4.2-1 does not boot");

    let plan = plan(&machine(0), &mut recorded);

    assert!(matches!(
        holds(&plan, "linux-a"),
        HoldReason::ReportedBootBuild { .. }
    ));
}

/// The build out longest that has the fix installs, before a newer one and
/// after one that lacks it.
#[test]
fn the_build_out_longest_that_fixes_it_installs() {
    let mut recorded = Recorded::new()
        .kernel_flaw(FLAW, &FIXED)
        .archived(REPO, "linux-a", "7.4.0-1", days_ago(16), &[])
        .archived(REPO, "linux-a", "7.4.1-1", days_ago(5), &[]);

    let plan = plan(&machine(0), &mut recorded);

    assert_eq!(taken(&plan), [("linux-a", "7.4.1-1")]);
    assert_eq!(
        plan.warnings(),
        [
            "linux-a 7.4.1-1 installs without waiting, as it fixes a security flaw known to be used in attacks: CVE-2026-0001."
        ]
    );
}

#[test]
fn a_build_that_fixes_it_and_has_waited_goes_before_one_that_has_not() {
    let mut recorded = Recorded::new().kernel_flaw(FLAW, &FIXED).archived(
        REPO,
        "linux-a",
        "7.4.1-1",
        days_ago(15),
        &[],
    );

    let plan = plan(&machine(0), &mut recorded);

    assert_eq!(taken(&plan), [("linux-a", "7.4.1-1")]);
    assert_eq!(plan.warnings(), [""; 0]);
}

#[test]
fn what_the_fix_needs_installs_with_it() {
    let driver = |version: &str, age| pkg("nvidia-utils", version).built(days_ago(age));
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", Some("620.85.02"), 90))
        .installed([driver("620.85.02-1", 90)])
        .repo(
            REPO,
            offered(kernel("linux-a", "7.4.2-1", Some("625.10.02"), 0))
                .chain([driver("625.10.02-1", 3)]),
        );

    let waits = plan(&machine, &mut Recorded::new());
    let fixes = plan(&machine, &mut Recorded::new().kernel_flaw(FLAW, &FIXED));

    for name in ["linux-a", "linux-a-nvidia", "nvidia-utils"] {
        holds(&waits, name);
        installs(&fixes, name);
    }
}

/// One kernel cannot have its fix, and the other does all the same.
#[test]
fn a_fix_that_does_not_fit_does_not_stop_another() {
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None, 90))
        .installed(kernel("linux-b", "7.3.8-1", None, 90))
        .repo(
            REPO,
            offered(kernel("linux-a", "7.4.2-1", None, 0)).chain([pkg("linux-b", "7.4.2-1")
                .kernel()
                .without_files()
                .built(days_ago(0))
                .depends("nowhere")]),
        );

    let plan = plan(&machine, &mut Recorded::new().kernel_flaw(FLAW, &FIXED));

    installs(&plan, "linux-a");
    holds(&plan, "linux-b");
}

#[test]
fn a_kernel_that_fixes_a_serious_flaw_waits_seven_days() {
    let flaw =
        |package: &str| Recorded::new().flaw(FLAW, false, package, "4.14.1-1", "7.4.1.arch1-1");

    let early = plan(&machine(3), &mut flaw("linux"));
    assert_eq!(waits_until(&early, "linux-a"), days_ago(3) + 7 * DAY);
    installs(&plan(&machine(7), &mut flaw("linux")), "linux-a");

    let other = plan(&machine(7), &mut flaw("linux-lts"));
    assert_eq!(waits_until(&other, "linux-a"), days_ago(7) + 14 * DAY);
}

#[test]
fn a_new_series_that_fixes_a_flaw_waits_only_when_it_is_not_under_attack() {
    let machine = Machine::new()
        .installed([pkg("mesa", "1:26.2.1-1")])
        .repo("extra", [pkg("mesa", "1:26.3.0-1").built(days_ago(0))]);
    let flaw =
        |exploited| Recorded::new().flaw(FLAW, exploited, "mesa", "1:26.0.0-1", "1:26.2.2-1");

    installs(&plan(&machine, &mut flaw(true)), "mesa");
    holds(&plan(&machine, &mut flaw(false)), "mesa");
}

#[test]
fn the_flaws_are_read_only_when_something_waits_for_time() {
    let machine = Machine::new()
        .installed([pkg("editor", "1-1")])
        .repo("extra", [pkg("editor", "2-1")]);
    let mut recorded = Recorded::new();

    plan(&machine, &mut recorded);

    assert_eq!(recorded.flaws.reads, 0);
}

#[test]
fn flaws_that_cannot_be_updated_are_a_warning_and_the_last_ones_count() {
    let mut recorded = Recorded::new().kernel_flaw(FLAW, &FIXED).flaws_down();

    let plan = plan(&machine(0), &mut recorded);

    installs(&plan, "linux-a");
    assert!(plan.warnings()[0].contains("Only those read before count"));
}

/// Whether the build offered has a report is not known.
#[test]
fn a_kernel_that_fixes_a_flaw_waits_while_the_tracker_cannot_be_read() {
    let serious = || Recorded::new().flaw(FLAW, false, "linux", "4.14.1-1", "7.4.1.arch1-1");
    let waits = |age, recorded: Recorded| {
        let plan = plan(&machine(age), &mut recorded.tracker_down());
        holds(&plan, "linux-a").clone()
    };

    assert!(matches!(
        waits(8, serious()),
        HoldReason::UncheckedBootBuild { .. }
    ));
    assert!(matches!(
        waits(3, serious()),
        HoldReason::NewBootBuild { qualifies } if qualifies == days_ago(3) + 7 * DAY
    ));
    waits(0, Recorded::new().kernel_flaw(FLAW, &FIXED));
}

/// The driver's wait is over, and the one build of the other kernel that fits
/// it is a day old and has no fix.
#[test]
fn a_fix_brings_no_new_build_that_it_does_not_need() {
    let driver = |version: &str, age| pkg("nvidia-utils", version).built(days_ago(age));
    let machine = Machine::new()
        .installed(kernel("linux-a", "7.3.8-1", None, 90))
        .installed(kernel("linux-b", "6.18.1-1", Some("620.85.02"), 90))
        .installed([driver("620.85.02-1", 90)])
        .repo(
            REPO,
            offered(kernel("linux-a", "7.4.2-1", None, 0))
                .chain(offered(kernel("linux-b", "6.18.2-1", Some("625.10.02"), 1)))
                .chain([driver("625.10.02-1", 20)]),
        );

    let plan = plan(
        &machine,
        &mut Recorded::new().kernel_flaw(FLAW, &[("7.4.1", None)]),
    );

    installs(&plan, "linux-a");
    for name in ["linux-b", "linux-b-nvidia", "nvidia-utils"] {
        holds(&plan, name);
    }
}

#[test]
fn a_fix_that_is_ignored_waits() {
    let mut recorded = Recorded::new().kernel_flaw(FLAW, &FIXED).archived(
        REPO,
        "linux-a",
        "7.4.1-1",
        days_ago(16),
        &[],
    );

    let plan = plan(&machine(0).ignoring("linux-a"), &mut recorded);

    assert_eq!(holds(&plan, "linux-a"), &HoldReason::Ignored);
    assert_eq!(taken(&plan), []);
    assert_eq!(plan.warnings(), [""; 0]);
}

/// The settings of a person who has systemd, offered in a new series out
/// `age` days, wait 30 days as a series and also as what starts the machine.
fn systemd_waiting_thirty_days(age: i64, recorded: &mut Recorded) -> Plan {
    let rules = rules_with(
        "[releases]\nseries_wait_days = 30\n[boot]\npackages = [\"nvidia-utils\", \"systemd\"]\n",
    );
    Machine::new()
        .installed([pkg("systemd", "262-1")])
        .repo("core", [pkg("systemd", "263-1").built(days_ago(age))])
        .plan_with(&rules, recorded)
}

#[test]
fn the_longer_of_two_waits_stands_when_a_serious_flaw_is_fixed() {
    let flaw = || Recorded::new().flaw(FLAW, false, "systemd", "250-1", "263-1");
    for recorded in [Recorded::new, flaw] {
        for age in [3, 8, 16, 29] {
            let plan = systemd_waiting_thirty_days(age, &mut recorded());

            assert_eq!(
                holds(&plan, "systemd").waited_out(),
                Some(days_ago(age) + 30 * DAY),
                "{age} days out"
            );
        }
        installs(&systemd_waiting_thirty_days(30, &mut recorded()), "systemd");
    }
}

#[test]
fn a_flaw_under_attack_ends_both_of_two_waits() {
    for age in [0, 8, 16] {
        let mut recorded = Recorded::new().flaw(FLAW, true, "systemd", "250-1", "263-1");

        installs(&systemd_waiting_thirty_days(age, &mut recorded), "systemd");
    }
}

#[test]
fn an_older_build_waits_as_its_new_series_does_too() {
    let rules = rules_with(
        "[releases]\nseries_wait_days = 30\n[boot]\npackages = [\"systemd\"]\n\
         [boot.archive]\nrepositories = [\"core\"]\n",
    );
    let machine = Machine::new()
        .installed([pkg("systemd", "262-1")])
        .repo("core", [pkg("systemd", "264-1").built(days_ago(2))]);
    let plan_with_older = |age| {
        let mut recorded = Recorded::new().archived("core", "systemd", "263-1", days_ago(age), &[]);
        machine.plan_with(&rules, &mut recorded)
    };

    assert_eq!(taken(&plan_with_older(16)), []);
    assert_eq!(taken(&plan_with_older(31)), [("systemd", "263-1")]);
}
