// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a person can pick, and what installs when they do, on small made-up
//! machines, through the real libalpm.

mod support;

use saferupdate_core::learned::LearnedNeed;
use saferupdate_core::plan::{HoldReason, Missing, Picking, Plan, Status};
use saferupdate_core::planner::{Local, Pick};
use saferupdate_core::record::Held;
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{Maintainers, Seen};
use std::collections::BTreeSet;
use support::shown::pick_from;
use support::{
    CREATED, MAINTAINER, Machine, Pkg, Recorded, days_ago, foreign, holds, installs, names, pkg,
};

const DAY: i64 = 86_400;

/// The plan for `machine` when a person picked `picks`, by name and version,
/// each shown as it waits if `told_waits` and as ready otherwise, and why each
/// that does not install was left out.
fn picked_as(
    told_waits: bool,
    machine: &Machine,
    sources: &mut Recorded,
    picks: &[(&str, &str)],
) -> (Plan, Vec<String>) {
    let shown = machine.plan_with(&Rules::default(), sources);
    let picks = picks.iter().map(|(name, version)| {
        let mut pick = pick_from(&shown, name, version);
        if !told_waits {
            pick.reasons.clear();
        }
        pick
    });
    let mut local = Local {
        picks: Some(picks.collect()),
        ..Local::default()
    };
    let plan = machine.plan_settled(&Rules::default(), sources, &mut local);
    (plan, local.left_out)
}

fn picked_from(machine: &Machine, sources: &mut Recorded, picks: &[(&str, &str)]) -> Plan {
    picked_as(true, machine, sources, picks).0
}

fn picked(machine: &Machine, picks: &[(&str, &str)]) -> Plan {
    picked_from(machine, &mut Recorded::new(), picks)
}

fn picking<'p>(plan: &'p Plan, name: &str) -> &'p Picking {
    &plan.package(name).expect("it is in the plan").picking
}

fn needs(plan: &Plan, name: &str) -> Vec<String> {
    picking(plan, name).needs.iter().cloned().collect()
}

/// Each set's name, and the updates in it.
fn sets(plan: &Plan) -> Vec<(Option<&str>, Vec<&str>)> {
    plan.sets()
        .iter()
        .map(|set| {
            let packages = set.packages.iter().map(String::as_str).collect();
            (set.name.as_deref(), packages)
        })
        .collect()
}

fn upgraded(from: &[Pkg], to: impl IntoIterator<Item = Pkg>) -> Machine {
    Machine::new()
        .installed(from.iter().cloned())
        .repo("extra", to)
}

#[test]
fn only_what_was_picked_installs() {
    let machine = upgraded(
        &[pkg("editor", "1-1"), pkg("shell", "1-1")],
        [pkg("editor", "2-1"), pkg("shell", "2-1")],
    );

    let plan = picked(&machine, &[("editor", "2-1")]);

    installs(&plan, "editor");
    assert_eq!(holds(&plan, "shell"), &HoldReason::NotPicked);
}

/// systemd begins a new series, and an app names it.
fn new_systemd() -> Machine {
    upgraded(
        &[
            pkg("systemd", "262-1"),
            pkg("systemd-libs", "262-1").base("systemd"),
            pkg("app", "1-1"),
        ],
        [
            pkg("systemd", "263-1")
                .depends("systemd-libs=263")
                .built(days_ago(2)),
            pkg("systemd-libs", "263-1")
                .base("systemd")
                .provides("systemd-libs=263")
                .built(days_ago(2)),
            pkg("app", "2-1").depends("systemd"),
        ],
    )
}

#[test]
fn a_wait_ends_for_the_build_picked() {
    let recommended = new_systemd().plan();
    assert!(matches!(
        holds(&recommended, "systemd"),
        HoldReason::NewSeries { .. }
    ));
    assert!(picking(&recommended, "systemd").may_be_picked);

    let picks = [("systemd", "263-1"), ("systemd-libs", "263-1")];
    let plan = picked(&new_systemd(), &picks);

    installs(&plan, "systemd");
    installs(&plan, "systemd-libs");
    assert_eq!(holds(&plan, "app"), &HoldReason::NotPicked);
}

#[test]
fn one_left_out_with_what_it_waits_for_says_so() {
    let machine = upgraded(
        &[
            pkg("systemd", "262-1"),
            pkg("app", "1-1"),
            pkg("editor", "1-1"),
        ],
        [
            pkg("systemd", "263-1").built(days_ago(2)),
            pkg("app", "2-1").depends("systemd"),
            pkg("editor", "2-1"),
        ],
    );

    let plan = picked(&machine, &[("editor", "2-1")]);

    installs(&plan, "editor");
    assert!(matches!(
        holds(&plan, "app"),
        HoldReason::DependsOnHeld { waits_for, .. } if waits_for == "systemd"
    ));
}

#[test]
fn a_build_newer_than_the_one_picked_waits_as_it_would_have() {
    let picks = [("systemd", "262.9-1"), ("systemd-libs", "262.9-1")];

    let plan = picked(&new_systemd(), &picks);

    assert!(matches!(
        holds(&plan, "systemd"),
        HoldReason::NewSeries { .. }
    ));
}

/// It could bring what was not shown.
#[test]
fn a_newer_build_of_one_that_was_ready_stays_with_what_is_built_on_it() {
    let machine = upgraded(
        &[pkg("editor", "1-1"), pkg("lib", "1-1"), pkg("tool", "1-1")],
        [
            pkg("editor", "2-1").depends("lib"),
            pkg("lib", "3-1").depends("new"),
            pkg("new", "1-1"),
            pkg("tool", "2-1"),
        ],
    );
    let picks = [("editor", "2-1"), ("lib", "2-1"), ("tool", "2-1")];

    let (plan, left_out) = picked_as(false, &machine, &mut Recorded::new(), &picks);

    installs(&plan, "tool");
    assert_eq!(holds(&plan, "lib"), &HoldReason::NotPicked);
    assert!(matches!(
        holds(&plan, "editor"),
        HoldReason::DependsOnHeld { waits_for, .. } if waits_for == "lib"
    ));
    let [editor, lib] = &left_out[..] else {
        panic!("two are left out: {left_out:?}");
    };
    assert!(editor.starts_with("editor 2-1 was left out: "), "{editor}");
    assert_eq!(
        lib,
        "lib 2-1 changed since it was selected, and was left out"
    );
}

/// The AUR's builds are not in the repositories, and wait as theirs do.
#[test]
fn a_build_from_elsewhere_stays_with_what_changed_too() {
    let machine = Machine::new()
        .installed([pkg("lib", "1-1"), pkg("player-bin", "1-1")])
        .repo("extra", [pkg("lib", "3-1")]);
    let left_out = |lib| {
        let mut aur = Recorded::new().in_aur("player-bin", "2-1", &["lib"], &[]);
        let picks = [("lib", lib), ("player-bin", "2-1")];
        picked_as(false, &machine, &mut aur, &picks).1.len()
    };

    assert_eq!(left_out("3-1"), 0);
    assert_eq!(left_out("2-1"), 2);
}

/// The new series it is built on came once it was shown ready.
#[test]
fn what_was_ready_and_waits_by_now_does_not_install() {
    let picks = [("app", "2-1")];

    let (plan, left_out) = picked_as(false, &new_systemd(), &mut Recorded::new(), &picks);

    assert!(matches!(
        holds(&plan, "app"),
        HoldReason::DependsOnHeld { .. }
    ));
    assert_eq!(left_out.len(), 1, "{left_out:?}");
}

#[test]
fn an_earlier_build_picked_brings_no_newer_one_that_is_ready_by_now() {
    let machine = upgraded(&kernel("7.3.8-1"), kernel("7.4.2-1"));
    installs(&machine.plan(), "linux-a");
    let older = [("linux-a", "7.4.0-1"), ("linux-a-headers", "7.4.0-1")];

    let (plan, left_out) = picked_as(false, &machine, &mut Recorded::new(), &older);

    assert_eq!(holds(&plan, "linux-a"), &HoldReason::NotPicked);
    assert_eq!(
        left_out[0],
        "linux-a 7.4.0-1 changed since it was selected, and was left out"
    );
}

/// Nothing says that either works with the library installed.
#[test]
fn what_is_built_on_a_ready_library_needs_it() {
    let machine = upgraded(
        &[
            pkg("lib", "1-1"),
            pkg("app", "1-1"),
            pkg("player-bin", "1-1"),
            pkg("tool", "1-1"),
        ],
        [
            pkg("lib", "2-1"),
            pkg("app", "2-1").depends("lib"),
            pkg("tool", "2-1"),
        ],
    );
    let aur = || Recorded::new().in_aur("player-bin", "2-1", &["lib"], &[]);
    let plan = machine.plan_with(&Rules::default(), &mut aur());

    assert_eq!(needs(&plan, "app"), ["lib"]);
    assert_eq!(
        foreign(&plan, "player-bin").picking.needs,
        ["lib".into()].into()
    );
    assert_eq!(needs(&plan, "lib"), names(&[]), "it installs without them");
    assert_eq!(sets(&plan), [], "each is a choice of its own");

    let picks = [("app", "2-1"), ("player-bin", "2-1"), ("tool", "2-1")];
    let (plan, left_out) = picked_as(false, &machine, &mut aur(), &picks);
    installs(&plan, "tool");
    assert_eq!(holds(&plan, "lib"), &HoldReason::NotPicked);
    assert!(matches!(
        holds(&plan, "app"),
        HoldReason::DependsOnHeld { waits_for, .. } if waits_for == "lib"
    ));
    assert_eq!(left_out.len(), 2, "{left_out:?}");

    let (plan, left_out) = picked_as(false, &machine, &mut aur(), &[("lib", "2-1")]);
    installs(&plan, "lib");
    assert_eq!(holds(&plan, "app"), &HoldReason::NotPicked);
    assert_eq!(left_out, [""; 0]);
}

/// The window shows the ready half with the other, which cannot install.
#[test]
fn what_is_built_on_half_a_blocked_set_installs_without_it() {
    let machine = upgraded(
        &[
            pkg("suite", "1-1"),
            pkg("suite-plugin", "1-1").base("suite"),
            pkg("app", "1-1"),
        ],
        [
            pkg("suite", "2-1"),
            pkg("suite-plugin", "2-1").base("suite").depends("gone"),
            pkg("app", "2-1").depends("suite"),
        ],
    );
    let plan = machine.plan();
    installs(&plan, "suite");
    assert!(matches!(
        plan.package("suite-plugin").unwrap().status,
        Status::Hold { .. }
    ));
    assert_eq!(needs(&plan, "app"), names(&[]));

    let (plan, left_out) = picked_as(false, &machine, &mut Recorded::new(), &[("app", "2-1")]);

    installs(&plan, "app");
    assert_eq!(left_out, [""; 0]);

    assert_every_selection_installs(&machine);
}

/// To bring it would end its wait.
#[test]
fn what_is_built_on_a_library_that_waits_does_not_bring_it() {
    let plan = new_systemd().plan();

    assert!(picking(&plan, "app").may_be_picked);
    assert_eq!(needs(&plan, "app"), names(&[]));
}

/// By itself it waits with what it is built on, as any build of it might
/// use what only that has.
#[test]
fn an_app_installs_without_what_it_is_built_on_when_the_installed_build_does() {
    assert!(matches!(
        holds(&new_systemd().plan(), "app"),
        HoldReason::DependsOnHeld { .. }
    ));

    let plan = picked(&new_systemd(), &[("app", "2-1")]);

    installs(&plan, "app");
    assert!(matches!(
        holds(&plan, "systemd"),
        HoldReason::NewSeries { .. }
    ));
}

#[test]
fn what_holds_everything_back_holds_no_one_who_picks() {
    let machine = upgraded(
        &[pkg("glibc", "2.43-1"), pkg("editor", "1-1")],
        [
            pkg("glibc", "2.44-1").built(days_ago(1)),
            pkg("editor", "2-1").depends("glibc"),
        ],
    );
    let recommended = machine.plan();
    assert!(matches!(
        holds(&recommended, "editor"),
        HoldReason::EverythingWaits { .. }
    ));
    assert!(picking(&recommended, "editor").may_be_picked);

    installs(&picked(&machine, &[("editor", "2-1")]), "editor");
}

/// The scanner waits for a choice of its own once glibc does not hold it.
#[test]
fn the_rest_of_a_release_installs_without_one_that_needs_a_choice() {
    let release = |name: &str, version: &str| pkg(name, version).group("kf6");
    let machine = upgraded(
        &[
            pkg("glibc", "2.43-1"),
            release("scanner", "1-1"),
            release("viewer", "1-1"),
        ],
        [
            pkg("glibc", "2.44-1").built(days_ago(1)),
            release("scanner", "2-1").depends("words"),
            release("viewer", "2-1"),
            pkg("words-en", "1-1").provides("words"),
            pkg("words-fr", "1-1").provides("words"),
        ],
    );
    assert!(picking(&machine.plan(), "viewer").may_be_picked);
    assert_every_selection_installs(&machine);
}

/// The rules alone would hold both for glibc.
#[test]
fn what_is_built_with_one_that_needs_a_choice_cannot_be_picked() {
    let machine = upgraded(
        &[
            pkg("glibc", "2.43-1"),
            pkg("init", "1-1"),
            pkg("init-libs", "1-1").base("init"),
        ],
        [
            pkg("glibc", "2.44-1").built(days_ago(1)),
            pkg("init", "2-1").depends("units"),
            pkg("init-libs", "2-1").base("init"),
            pkg("broker", "1-1").provides("units"),
            pkg("daemon", "1-1").provides("units"),
        ],
    );
    assert!(!picking(&machine.plan(), "init-libs").may_be_picked);
    assert_every_selection_installs(&machine);
}

/// The viewer waits only as it is built on the toolkit, which is built on
/// what cannot install.
#[test]
fn what_installs_without_the_rest_of_its_release_does_when_picked() {
    let release = |name: &str, version: &str| pkg(name, version).group("kf6");
    let machine = upgraded(
        &[
            pkg("init", "1-1"),
            pkg("toolkit", "1-1"),
            release("viewer", "1-1"),
            release("scripts", "1-1"),
            pkg("app", "1-1"),
        ],
        [
            pkg("init", "2-1").depends("gone"),
            pkg("toolkit", "2-1").depends("init"),
            release("viewer", "2-1").depends("toolkit"),
            release("scripts", "2-1"),
            pkg("app", "2-1"),
        ],
    );
    // The rules decide again, as the app is found to wait.
    let mut local = Local::default();
    local.learned.add([learned("app", "2-1", &["lost"])]);
    let settle =
        |local: &mut Local| machine.plan_settled(&Rules::default(), &mut Recorded::new(), local);
    let plan = settle(&mut local);
    installs(&plan, "scripts");
    assert!(matches!(
        holds(&plan, "viewer"),
        HoldReason::DependsOnHeld { .. }
    ));

    let picks = ["toolkit", "scripts"].map(|name| pick_from(&plan, name, "2-1"));
    local.picks = Some(picks.to_vec());
    let plan = settle(&mut local);
    installs(&plan, "toolkit");
    installs(&plan, "scripts");
}

/// Each is shown with the other, so neither says it waits for it.
#[test]
fn the_rest_of_its_set_is_no_reason_an_update_waits() {
    let machine = upgraded(
        &[
            pkg("driver", "1-1"),
            pkg("driver-utils", "1-1").base("driver"),
        ],
        [
            pkg("driver", "2-1").depends("driver-utils=2"),
            pkg("driver-utils", "2-1")
                .base("driver")
                .depends("driver>=2"),
        ],
    )
    .ignoring("driver")
    .ignoring("driver-utils");

    let plan = machine.plan();

    assert_eq!(
        sets(&plan),
        [(Some("driver"), vec!["driver", "driver-utils"])]
    );
    assert_eq!(picking(&plan, "driver").also, []);
    assert_eq!(picking(&plan, "driver-utils").also, []);
}

fn kernel(version: &str) -> [Pkg; 2] {
    [
        pkg("linux-a", version).kernel(),
        pkg("linux-a-headers", version)
            .base("linux-a")
            .depends("linux-a"),
    ]
}

fn new_kernel() -> Machine {
    Machine::new()
        .installed(kernel("7.3.8-1"))
        .installed([pkg("editor", "1-1")])
        .repo(
            "cachyos-v3",
            kernel("7.4.2-1")
                .map(|package| package.built(days_ago(1)))
                .into_iter()
                .chain([pkg("editor", "2-1")]),
        )
}

/// The archive's builds of the kernel, by version, each out for so many days.
fn older_kernels(ages: &[(&str, i64)]) -> Recorded {
    let repository = "cachyos-v3";
    ages.iter()
        .fold(Recorded::new(), |recorded, &(version, age)| {
            let date = days_ago(age);
            recorded
                .archived(repository, "linux-a", version, date, &[])
                .archived(repository, "linux-a-headers", version, date, &["linux-a"])
        })
}

/// Each group of older builds that wait, with the day its wait ends.
fn upcoming(plan: &Plan) -> Vec<(i64, Vec<(&str, &str)>)> {
    plan.upcoming()
        .iter()
        .map(|group| {
            let builds = group.builds.iter().map(|entry| {
                let build = &entry.build;
                (build.name.as_str(), build.version.as_str())
            });
            (group.qualifies, builds.collect())
        })
        .collect()
}

#[test]
fn the_older_builds_that_wait_are_listed_as_their_waits_end() {
    let mut recorded = older_kernels(&[("7.4.0-1", 5), ("7.4.1-1", 3), ("7.3.9-1", 20)]);

    let plan = new_kernel().plan_with(&Rules::default(), &mut recorded);

    assert_eq!(plan.archived()[0].build.version, "7.3.9-1");
    let both = |version| vec![("linux-a", version), ("linux-a-headers", version)];
    assert_eq!(
        upcoming(&plan),
        [
            (days_ago(5) + 14 * DAY, both("7.4.0-1")),
            (days_ago(3) + 14 * DAY, both("7.4.1-1")),
        ]
    );
    let builds = &plan.upcoming()[0].builds;
    assert_eq!(
        builds[0].reason,
        HoldReason::NewBootBuild {
            qualifies: days_ago(5) + 14 * DAY
        }
    );
    assert_eq!(
        builds[1].reason,
        HoldReason::SameSource {
            waits_for: "linux-a".to_owned()
        }
    );
}

#[test]
fn an_older_build_reported_is_not_listed() {
    let mut recorded = older_kernels(&[("7.4.0-1", 5), ("7.4.1-1", 3)])
        .issue(900, "linux-a 7.4.0-1 does not boot");

    let plan = new_kernel().plan_with(&Rules::default(), &mut recorded);

    let versions = |plan: &Plan| -> Vec<String> {
        let groups = plan.upcoming().iter();
        groups
            .map(|group| group.builds[0].build.version.clone())
            .collect()
    };
    assert_eq!(versions(&plan), ["7.4.1-1"]);
}

/// And neither the newest nor the one that has waited.
#[test]
fn an_older_build_that_waits_installs_when_picked() {
    let builds = [("7.3.9-1", 20), ("7.4.0-1", 5), ("7.4.1-1", 3)];
    let picks = [("linux-a", "7.4.0-1"), ("linux-a-headers", "7.4.0-1")];

    let (plan, left_out) = picked_as(true, &new_kernel(), &mut older_kernels(&builds), &picks);

    let installed: Vec<_> = plan
        .archived()
        .iter()
        .map(|entry| (entry.build.name.as_str(), entry.build.version.as_str()))
        .collect();
    assert_eq!(installed, picks);
    assert!(left_out.is_empty(), "{left_out:?}");
    holds(&plan, "linux-a");
}

/// The three kernels' builds at 7.4.0 fit only the new driver, whose wait
/// ends before theirs; the third has an older build too, which fits the
/// driver installed.
#[test]
fn older_kernels_for_one_new_driver_are_listed_together() {
    let driver = |version: &str, age| pkg("nvidia-utils", version).built(days_ago(age));
    let kernel = |name: &str, version: &str, driver: &str| {
        pkg(name, version)
            .kernel()
            .depends(&format!("nvidia-utils={driver}"))
            .built(days_ago(1))
    };
    let names = ["linux-a", "linux-b", "linux-c"];
    let machine = Machine::new()
        .installed(names.map(|name| kernel(name, "7.3.8-1", "620")))
        .installed([driver("620-1", 90)])
        .repo(
            "cachyos-v3",
            names
                .map(|name| kernel(name, "7.4.2-1", "625").without_files())
                .into_iter()
                .chain([driver("625-1", 10)]),
        );
    let mut recorded = Recorded::new();
    for (name, driver) in [("linux-a", "625"), ("linux-b", "625"), ("linux-c", "625")] {
        let needs = format!("nvidia-utils={driver}");
        recorded = recorded.archived("cachyos-v3", name, "7.4.0-1", days_ago(6), &[&needs]);
    }
    recorded = recorded.archived(
        "cachyos-v3",
        "linux-c",
        "7.3.9-1",
        days_ago(8),
        &["nvidia-utils=620"],
    );

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        upcoming(&plan),
        [
            (days_ago(8) + 14 * DAY, vec![("linux-c", "7.3.9-1")]),
            (
                days_ago(6) + 14 * DAY,
                names.map(|name| (name, "7.4.0-1")).to_vec()
            ),
        ]
    );
}

const KERNEL: [(&str, &str); 2] = [("linux-a", "7.4.2-1"), ("linux-a-headers", "7.4.2-1")];

/// The plan when a person installs `picks` of what `machine` offers, warned of
/// what locks each.
fn unlocked(machine: &Machine, sources: &mut Recorded, picks: &[(&str, &str)]) -> Plan {
    let shown = machine.plan_with(&Rules::default(), sources);
    let approved = shown.approvable().into_iter();
    let approved = approved.filter(|held| picks.iter().any(|(name, _)| *name == held.name));
    let picks = picks.iter();
    let mut local = Local {
        approved: approved.collect(),
        picks: Some(
            picks
                .map(|(name, version)| pick_from(&shown, name, version))
                .collect(),
        ),
        ..Local::default()
    };
    machine.plan_settled(&Rules::default(), sources, &mut local)
}

#[test]
fn a_kernel_reported_not_to_boot_installs_only_when_unlocked() {
    let mut reported = Recorded::new().issue(900, "linux-a 7.4.2-1 does not boot");
    let recommended = new_kernel().plan_with(&Rules::default(), &mut reported);
    let reason = holds(&recommended, "linux-a").clone();
    assert!(matches!(reason, HoldReason::ReportedBootBuild { .. }));
    for name in ["linux-a", "linux-a-headers"] {
        assert!(!picking(&recommended, name).may_be_picked, "{name}");
        assert!(picking(&recommended, name).may_be_unlocked, "{name}");
    }

    let plan = picked_from(&new_kernel(), &mut reported, &KERNEL);
    assert_eq!(holds(&plan, "linux-a"), &reason);

    let plan = unlocked(&new_kernel(), &mut reported, &KERNEL);
    installs(&plan, "linux-a");
    installs(&plan, "linux-a-headers");
    assert_eq!(holds(&plan, "editor"), &HoldReason::NotPicked);
}

#[test]
fn a_report_a_person_was_not_shown_still_locks() {
    let rules = Rules::default();
    let mut one = Recorded::new().issue(900, "linux-a 7.4.2-1 does not boot");
    let shown = new_kernel().plan_with(&rules, &mut one);
    let mut local = Local {
        approved: shown.approvable(),
        picks: Some(vec![pick_from(&shown, "linux-a", "7.4.2-1")]),
        ..Local::default()
    };

    let mut two = one.issue(901, "linux-a 7.4.2-1 panics at boot");
    let plan = new_kernel().plan_settled(&rules, &mut two, &mut local);

    let reports = vec![900, 901];
    assert_eq!(
        holds(&plan, "linux-a"),
        &HoldReason::ReportedBootBuild { reports }
    );
}

/// By name, by a pattern or a group that names others too, or as what an
/// ignored package is replaced by.
#[test]
fn what_pacman_ignores_installs_only_when_unlocked() {
    let pinned = |name: &str, version: &str| pkg(name, version).group("pinned");
    let named = upgraded(
        &[pinned("tool", "1-1"), pinned("tool-extra", "1-1")],
        [pinned("tool", "2-1"), pinned("tool-extra", "2-1")],
    );
    let replaced = upgraded(
        &[pkg("old-tool", "1-1"), pkg("tool-extra", "1-1")],
        [
            pkg("tool", "2-1")
                .replaces("old-tool")
                .conflicts("old-tool"),
            pkg("tool-extra", "2-1"),
        ],
    );
    for machine in [
        named.clone().ignoring("tool").ignoring("tool-extra"),
        named.clone().ignoring("tool*"),
        named.ignoring_group("pinned"),
        replaced.ignoring("old-tool").ignoring("tool-extra"),
    ] {
        let shown = machine.plan();
        assert_eq!(holds(&shown, "tool"), &HoldReason::Ignored);
        assert!(!picking(&shown, "tool").may_be_picked);
        assert!(picking(&shown, "tool").may_be_unlocked);

        let plan = picked(&machine, &[("tool", "2-1")]);
        assert_eq!(holds(&plan, "tool"), &HoldReason::Ignored);

        let plan = unlocked(&machine, &mut Recorded::new(), &[("tool", "2-1")]);
        installs(&plan, "tool");
        assert_eq!(holds(&plan, "tool-extra"), &HoldReason::Ignored);
    }
}

/// What needs it comes with it, and what it needs itself.
#[test]
fn an_unlocked_update_says_what_it_needs() {
    let machine = upgraded(
        &[
            pkg("driver", "1-1"),
            pkg("driver-utils", "1-1"),
            pkg("app", "1-1"),
        ],
        [
            pkg("driver", "2-1").depends("driver-utils=2"),
            pkg("driver-utils", "2-1"),
            pkg("app", "2-1").depends("driver>=2"),
        ],
    )
    .ignoring("driver")
    .ignoring("driver-utils");

    let shown = machine.plan();

    assert!(picking(&shown, "app").may_be_unlocked);
    assert_eq!(needs(&shown, "app"), ["driver"]);
    assert_eq!(needs(&shown, "driver"), ["driver-utils"]);
    let picks = ["app", "driver", "driver-utils"].map(|name| (name, "2-1"));
    let plan = unlocked(&machine, &mut Recorded::new(), &picks);
    installs(&plan, "app");
}

/// A lock would hide these, and installing it without them told would install
/// nothing.
#[test]
fn a_locked_update_says_what_else_holds_it() {
    let machine = upgraded(
        &[
            pkg("glibc", "2.40-1"),
            pkg("tool", "1-1"),
            pkg("other", "1-1"),
        ],
        [
            pkg("glibc", "2.41-1").built(days_ago(1)),
            pkg("tool", "2-1").conflicts("other"),
            pkg("other", "1-1"),
        ],
    )
    .ignoring("tool");

    let shown = machine.plan();

    let also = &picking(&shown, "tool").also;
    let in_the_way = |reason: &HoldReason| matches!(reason, HoldReason::InTheWay { .. });
    let all_wait = |reason: &HoldReason| matches!(reason, HoldReason::EverythingWaits { .. });
    assert!(also.iter().any(in_the_way), "{also:#?}");
    assert!(also.iter().any(all_wait), "{also:#?}");
    let plan = unlocked(&machine, &mut Recorded::new(), &[("tool", "2-1")]);
    installs(&plan, "tool");
}

#[test]
fn a_new_kernel_reported_not_to_boot_still_waits_its_days() {
    let machine = upgraded(
        &[pkg("linux-a", "7.3.8-1").kernel().built(days_ago(90))],
        [pkg("linux-a", "7.4.2-1").kernel().built(days_ago(0))],
    );
    let mut reported = Recorded::new().issue(900, "linux-a 7.4.2-1 does not boot");
    let shown = machine.plan_with(&Rules::default(), &mut reported);
    let report = holds(&shown, "linux-a").clone();
    assert!(matches!(report, HoldReason::ReportedBootBuild { .. }));
    let wait = picking(&shown, "linux-a").also.clone();
    assert!(
        matches!(&wait[..], [HoldReason::NewBootBuild { .. }]),
        "{wait:#?}"
    );

    let mut local = Local {
        approved: vec![Held {
            name: "linux-a".to_owned(),
            version: "7.4.2-1".to_owned(),
            reason: report,
        }],
        ..Local::default()
    };
    let plan = machine.plan_settled(&Rules::default(), &mut reported, &mut local);
    assert_eq!(holds(&plan, "linux-a"), &wait[0]);

    let plan = unlocked(&machine, &mut reported, &[("linux-a", "7.4.2-1")]);
    installs(&plan, "linux-a");
}

#[test]
fn a_locked_update_says_what_it_adds_and_removes() {
    let machine = upgraded(
        &[
            pkg("app", "1-1"),
            pkg("tool", "1-1"),
            pkg("old-codec", "1-1").pulled_in(),
        ],
        [
            pkg("app", "2-1").depends("tool>=2"),
            pkg("tool", "2-1").depends("codec").conflicts("old-codec"),
            pkg("codec", "1-1").depends("codec-data"),
            pkg("codec-data", "1-1"),
        ],
    )
    .ignoring("tool");

    let shown = machine.plan();

    for name in ["app", "tool"] {
        let unlocking = &picking(&shown, name).unlocking;
        assert!(unlocking.adds.iter().eq(["codec", "codec-data"]), "{name}");
        assert!(unlocking.removes.iter().eq(["old-codec"]), "{name}");
    }
}

/// Pacman would have `tool` in its place, so it is ignored no more when that is
/// unlocked; here that waits, and the newer build of what is ignored is not it.
#[test]
fn what_an_unlocked_update_would_replace_stays_ignored_while_that_waits() {
    let replacement = pkg("tool", "2-1")
        .replaces("old-tool")
        .conflicts("old-tool")
        .conflicts("other");
    let machine = upgraded(
        &[pkg("old-tool", "1-1"), pkg("other", "1-1")],
        [pkg("old-tool", "2-1"), replacement, pkg("other", "1-1")],
    )
    .ignoring("old-tool");
    let shown = machine.plan();
    let mut local = Local {
        approved: vec![Held {
            name: "tool".to_owned(),
            version: "2-1".to_owned(),
            reason: HoldReason::Ignored,
        }],
        picks: Some(vec![Pick {
            reasons: vec![HoldReason::Ignored],
            ..pick_from(&shown, "tool", "2-1")
        }]),
        ..Local::default()
    };

    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

    assert!(!is_installed(&plan, "tool") && !is_installed(&plan, "old-tool"));

    let plan = unlocked(&machine, &mut Recorded::new(), &[("tool", "2-1")]);
    installs(&plan, "tool");
    let removes = &picking(&shown, "tool").unlocking.removes;
    assert!(removes.contains("old-tool"), "{removes:?}");
}

/// Either may be left out for what came up since the check.
#[test]
fn of_two_that_replace_an_ignored_package_one_installs_without_the_other() {
    for blocked in ["tool-a", "tool-b"] {
        let replacement = |name: &str| {
            let tool = pkg(name, "2-1").replaces("old-tool").conflicts("old-tool");
            if name == blocked {
                tool.conflicts("other")
            } else {
                tool
            }
        };
        let machine = upgraded(
            &[pkg("old-tool", "1-1"), pkg("other", "1-1")],
            [
                pkg("old-tool", "2-1"),
                replacement("tool-a"),
                replacement("tool-b"),
                pkg("other", "1-1"),
            ],
        )
        .ignoring("old-tool");
        let shown = machine.plan();
        let tools = ["tool-a", "tool-b"];
        let mut local = Local {
            approved: tools
                .map(|name| Held {
                    name: name.to_owned(),
                    version: "2-1".to_owned(),
                    reason: HoldReason::Ignored,
                })
                .to_vec(),
            picks: Some(
                tools
                    .map(|name| Pick {
                        reasons: vec![HoldReason::Ignored],
                        ..pick_from(&shown, name, "2-1")
                    })
                    .to_vec(),
            ),
            ..Local::default()
        };

        let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

        for tool in tools {
            assert_eq!(is_installed(&plan, tool), tool != blocked, "{blocked}");
        }
    }
}

fn is_installed(plan: &Plan, name: &str) -> bool {
    let entry = plan.package(name);
    entry.is_some_and(|entry| entry.status == Status::Install)
}

/// Ignoring it is not all that holds it: a person is told of both.
#[test]
fn an_ignored_update_from_the_aur_says_why_else_it_waits() {
    let (machine, mut recorded, mut local) = tool_waiting_twice();
    let machine = machine.ignoring("tool");

    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    let tool = foreign(&plan, "tool");
    let reason = HoldReason::Ignored;
    assert_eq!(tool.status, Status::Hold { reason });
    let waits_too = |reason: &HoldReason| matches!(reason, HoldReason::OnProbation { .. });
    assert!(tool.picking.also.iter().any(waits_too), "{tool:#?}");
    assert!(tool.picking.may_be_unlocked);

    local.picks = Some(vec![pick_from(&plan, "tool", "2-1")]);
    local.approved = vec![Held {
        name: "tool".to_owned(),
        version: "2-1".to_owned(),
        reason: HoldReason::Ignored,
    }];
    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);
    let status = &foreign(&plan, "tool").status;
    assert!(
        matches!(
            status,
            Status::Hold {
                reason: HoldReason::OnProbation { .. }
            }
        ),
        "{status:?}"
    );
}

/// By itself the tool needs only the kernel installed.
#[test]
fn what_is_built_on_a_locked_update_can_still_be_picked() {
    let mut reported = Recorded::new().issue(900, "linux-a 7.4.2-1 does not boot");
    let machine = new_kernel()
        .installed([pkg("tool", "1-1")])
        .repo("extra", [pkg("tool", "2-1").depends("linux-a")]);
    let recommended = machine.plan_with(&Rules::default(), &mut reported);
    assert!(matches!(
        holds(&recommended, "tool"),
        HoldReason::DependsOnHeld { .. }
    ));
    assert!(picking(&recommended, "tool").may_be_picked);

    let plan = picked_from(&machine, &mut reported, &[("tool", "2-1")]);

    installs(&plan, "tool");
}

#[test]
fn an_archived_build_installs_only_when_picked() {
    let archive = || {
        Recorded::new()
            .archived("cachyos-v3", "linux-a", "7.4.0-1", days_ago(16), &[])
            .archived(
                "cachyos-v3",
                "linux-a-headers",
                "7.4.0-1",
                days_ago(16),
                &["linux-a"],
            )
    };
    let archived = |picks: &[(&str, &str)]| {
        let plan = picked_from(&new_kernel(), &mut archive(), picks);
        let waits = matches!(plan.package("linux-a").unwrap().status, Status::Hold { .. });
        let left_out = left_out(&new_kernel(), &mut archive(), picks);
        (plan.archived().len(), waits, left_out)
    };
    let older = [("linux-a", "7.4.0-1"), ("linux-a-headers", "7.4.0-1")];

    assert_eq!(archived(&older), (2, true, Vec::new()));
    assert_eq!(archived(&[("editor", "2-1")]), (0, true, Vec::new()));
    assert_eq!(archived(&KERNEL), (0, false, Vec::new()));
    let (count, _, left_out) = archived(&older[..1]);
    assert_eq!(count, 0, "a kernel does not install without its headers");
    assert_eq!(
        left_out,
        ["linux-a 7.4.0-1 does not fit what else was selected, and was left out"]
    );
}

#[test]
fn updates_that_need_one_another_are_a_set() {
    let machine = upgraded(
        &[
            pkg("library", "1-1").provides("liblibrary.so=1-64"),
            pkg("app", "1-1").depends("liblibrary.so=1-64"),
            pkg("tool", "1-1").depends("library"),
        ],
        [
            pkg("library", "2-1").provides("liblibrary.so=2-64"),
            pkg("app", "1-2").depends("liblibrary.so=2-64"),
            pkg("tool", "2-1").depends("library"),
        ],
    );

    let plan = machine.plan();

    assert_eq!(needs(&plan, "library"), ["app"]);
    assert_eq!(needs(&plan, "app"), ["library"]);
    assert_eq!(needs(&plan, "tool"), ["library"]);
    assert_eq!(sets(&plan), [(None, vec!["app", "library"])]);
}

#[test]
fn an_update_that_needs_a_newer_build_than_installed_says_so() {
    let machine = upgraded(
        &[pkg("library", "1-1"), pkg("app", "1-1")],
        [
            pkg("library", "2-1"),
            pkg("app", "2-1").depends("library>=2"),
        ],
    );

    let plan = machine.plan();

    assert_eq!(needs(&plan, "app"), ["library"]);
    assert_eq!(needs(&plan, "library"), names(&[]));
    assert_eq!(sets(&plan), []);
    let alone = picked(&machine, &[("app", "2-1")]);
    assert!(matches!(
        holds(&alone, "app"),
        HoldReason::DependsOnHeld { waits_for, .. } if waits_for == "library"
    ));
}

#[test]
fn a_set_is_named_for_its_source_or_the_group_it_is_released_in() {
    let framework = |name: &str, version: &str| pkg(name, version).group("kf6");
    let machine = upgraded(
        &[
            pkg("jpeg", "1-1"),
            pkg("lib32-jpeg", "1-1"),
            pkg("jpeg-docs", "1-1").base("jpeg"),
            framework("kio", "6.32.0-1"),
            framework("ki18n", "6.32.0-1"),
        ],
        [
            pkg("jpeg", "2-1")
                .depends("jpeg-docs=2")
                .provides("jpeg-any=2"),
            pkg("jpeg-docs", "2-1")
                .base("jpeg")
                .depends("lib32-jpeg>=2"),
            pkg("lib32-jpeg", "2-1").depends("jpeg-any=2"),
            framework("kio", "6.33.0-1"),
            framework("ki18n", "6.33.0-1"),
        ],
    );

    assert_eq!(
        sets(&machine.plan()),
        [
            (Some("jpeg"), vec!["jpeg", "jpeg-docs", "lib32-jpeg"]),
            (Some("kf6"), vec!["ki18n", "kio"]),
        ]
    );
}

/// `tool`, from the AUR and built elsewhere, on probation there, and built
/// on a library that begins a new series.
fn tool_waiting_twice() -> (Machine, Recorded, Local) {
    let machine = Machine::new()
        .installed([
            pkg("tool", "1-1"),
            pkg("systemd", "262-1"),
            pkg("editor", "1-1"),
        ])
        .repo(
            "extra",
            [
                pkg("systemd", "263-1").built(days_ago(2)),
                pkg("editor", "2-1"),
            ],
        );
    let recorded = Recorded::new()
        .in_aur("tool", "2-1", &["systemd"], &[])
        .pushed("tool", CREATED - DAY);
    let seen = Seen {
        maintainer: Some(MAINTAINER.to_owned()),
        comaintainers: BTreeSet::new(),
        version: "1-1".to_owned(),
        rebuilt: None,
        failed: None,
        changed: None,
        probation: Some(CREATED - 30 * DAY),
        changed_hands: Some(false),
        record_lost: None,
    };
    let local = Local {
        maintainers: Maintainers {
            packages: [("tool".to_owned(), seen)].into(),
            ..Maintainers::default()
        },
        ..Local::default()
    };
    (machine, recorded, local)
}

#[test]
fn every_reason_an_update_waits_is_given() {
    let (machine, mut recorded, mut local) = tool_waiting_twice();

    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    let tool = foreign(&plan, "tool");
    assert!(matches!(
        tool.status,
        Status::Hold {
            reason: HoldReason::OnProbation { .. }
        }
    ));
    assert_eq!(
        tool.picking.also,
        [HoldReason::DependsOnHeld {
            waits_for: "systemd".to_owned(),
            dependency: "systemd".to_owned(),
        }]
    );
    assert!(tool.picking.may_be_picked);
}

/// Picking it lifts only one of its two reasons.
#[test]
fn an_update_that_waits_twice_installs_when_picked_and_approved() {
    let (machine, mut recorded, mut local) = tool_waiting_twice();
    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);
    let Status::Hold { reason } = foreign(&plan, "tool").status.clone() else {
        panic!("it waits");
    };
    local.picks = Some(vec![pick_from(&plan, "tool", "2-1")]);

    let unapproved = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);
    local.approved = vec![Held {
        name: "tool".to_owned(),
        version: "2-1".to_owned(),
        reason: reason.clone(),
    }];
    let approved = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert_eq!(foreign(&unapproved, "tool").status, Status::Hold { reason });
    assert_eq!(foreign(&approved, "tool").status, Status::Install);
    assert_eq!(holds(&approved, "editor"), &HoldReason::NotPicked);
}

#[test]
fn what_cannot_be_built_here_cannot_be_picked() {
    let (machine, mut recorded, mut local) = tool_waiting_twice();
    local.unbuildable = Some(HoldReason::NoBuilder {
        missing: Missing::Account,
    });

    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert!(!foreign(&plan, "tool").picking.may_be_picked);
}

#[test]
fn a_library_brings_the_build_again_of_what_needs_it() {
    let machine = Machine::new()
        .installed([
            pkg("systemd", "262-1").provides("libudev.so=1-64"),
            pkg("gcc", "15-1"),
            pkg("app", "1-1").depends("libudev.so=1-64"),
        ])
        .repo(
            "extra",
            [
                pkg("systemd", "263-1")
                    .provides("libudev.so=2-64")
                    .built(days_ago(2)),
                pkg("gcc", "15-1"),
            ],
        );
    let aur = || Recorded::new().in_aur("app", "1-1", &["libudev.so"], &["gcc"]);
    let recommended = machine.plan_with(&Rules::default(), &mut aur());
    assert_eq!(recommended.foreign(), [], "it is not built again yet");
    assert_eq!(needs(&recommended, "systemd"), names(&[]));

    let plan = picked_from(&machine, &mut aur(), &[("systemd", "263-1")]);

    installs(&plan, "systemd");
    assert_eq!(foreign(&plan, "app").status, Status::Install);
}

fn left_out(machine: &Machine, sources: &mut Recorded, picks: &[(&str, &str)]) -> Vec<String> {
    picked_as(true, machine, sources, picks).1
}

#[test]
fn what_was_picked_and_does_not_install_is_told_of() {
    let machine = upgraded(
        &[
            pkg("systemd", "262-1"),
            pkg("app", "1-1"),
            pkg("tool", "1-1"),
        ],
        [
            pkg("systemd", "263-1").built(days_ago(1)),
            pkg("app", "2-1").depends("gone"),
            pkg("tool", "2-1"),
        ],
    );
    let told = |picks: &[(&str, &str)]| left_out(&machine, &mut Recorded::new(), picks);

    assert_eq!(told(&[("systemd", "263-1"), ("tool", "2-1")]), [""; 0]);
    let changed = told(&[("systemd", "262.9-1"), ("tool", "2-1")]);
    assert_eq!(
        changed,
        ["systemd 262.9-1 changed since it was selected, and was left out"]
    );
    let gone = told(&[("none", "1-1"), ("tool", "2-1")]);
    assert_eq!(gone, ["none 1-1 is no longer offered, and was left out"]);
    let [locked] = &told(&[("app", "2-1"), ("tool", "2-1")])[..] else {
        panic!("only the app is left out");
    };
    assert!(locked.starts_with("app 2-1 was left out: "), "{locked}");
}

/// As learned from the files of `package`, once downloaded.
fn learned(package: &str, version: &str, any_of: &[&str]) -> LearnedNeed {
    LearnedNeed {
        package: package.to_owned(),
        version: version.to_owned(),
        dependency: "libnew.so.1".to_owned(),
        any_of: any_of.iter().map(|&name| name.to_owned()).collect(),
    }
}

#[test]
fn an_update_is_picked_with_all_that_may_have_its_library_and_installs_with_one() {
    let from = [pkg("mesa", "1:26.2-1"), pkg("systemd", "262-1")];
    let machine = upgraded(
        &[&from[..], &[pkg("app", "1-1")]].concat(),
        [
            pkg("mesa", "1:26.3-1").built(days_ago(1)),
            pkg("systemd", "263-1").built(days_ago(1)),
            pkg("app", "2-1"),
        ],
    );
    let plan = |picks: Option<Vec<Pick>>| {
        let mut local = Local {
            picks,
            ..Local::default()
        };
        let any_of = ["mesa>1:26.2-1", "systemd>262-1"];
        local.learned.add([learned("app", "2-1", &any_of)]);
        machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local)
    };

    let shown = plan(None);
    assert_eq!(needs(&shown, "app"), ["mesa", "systemd"]);
    let picks = [("app", "2-1"), ("mesa", "1:26.3-1")];
    let picks = picks.map(|(name, version)| pick_from(&shown, name, version));
    let one = plan(Some(picks.to_vec()));
    installs(&one, "app");
    holds(&one, "systemd");
}

#[test]
fn an_older_build_picked_says_what_it_would_lack() {
    let machine = new_kernel()
        .installed([pkg("mesa", "1:26.2-1")])
        .repo("extra", [pkg("mesa", "1:26.3-1").built(days_ago(1))]);
    let mut builds = older_kernels(&[("7.4.0-1", 20)]);
    let shown = machine.plan_with(&Rules::default(), &mut builds);
    let picks = ["linux-a", "linux-a-headers"].map(|name| pick_from(&shown, name, "7.4.0-1"));
    let mut local = Local {
        picks: Some(picks.to_vec()),
        ..Local::default()
    };
    let needs = ["mesa>1:26.2-1", "gone>1-1"];
    local.learned.add([learned("linux-a", "7.4.0-1", &needs)]);

    let plan = machine.plan_settled(&Rules::default(), &mut builds, &mut local);

    assert_eq!(plan.archived(), []);
    assert_eq!(
        local.left_out[0],
        "linux-a 7.4.0-1 was left out: Held as dependent on mesa."
    );
}

/// The build picked waits, and the one that came since does too: it was
/// picked, so nothing says that it was not.
#[test]
fn an_update_picked_as_another_build_waits_for_its_own_reason() {
    let machine = upgraded(
        &[pkg("systemd", "262-1"), pkg("tool", "1-1")],
        [
            pkg("systemd", "263-1").built(days_ago(1)),
            pkg("tool", "2-1").depends("systemd>=263"),
        ],
    );

    let plan = picked(&machine, &[("tool", "1.9-1")]);

    assert_ne!(holds(&plan, "tool"), &HoldReason::NotPicked);
}

/// A synth's new build needs a sound server, which several packages provide,
/// and the new build of its library.
fn synth_needs_a_server() -> Machine {
    upgraded(
        &[
            pkg("synth", "1-1"),
            pkg("libsynth", "1-1"),
            pkg("editor", "1-1"),
            pkg("desktop", "1-1"),
        ],
        [
            pkg("synth", "2-1").depends("jack").depends("libsynth=2"),
            pkg("libsynth", "2-1"),
            pkg("editor", "2-1"),
            pkg("desktop", "1-1"),
            pkg("jack2", "1-1").provides("jack"),
            pkg("pipewire-jack", "1-1").provides("jack"),
            pkg("oldjack", "1-1").provides("jack").conflicts("desktop"),
        ],
    )
}

fn offered(plan: &Plan, name: &str) -> Vec<(String, bool)> {
    let providers = &picking(plan, name).providers;
    providers
        .iter()
        .map(|provider| (provider.name.clone(), provider.usual))
        .collect()
}

#[test]
fn an_update_says_which_packages_it_would_install_with() {
    let plan = synth_needs_a_server().plan();

    let providers = &picking(&plan, "synth").providers;
    assert_eq!(
        offered(&plan, "synth"),
        [
            ("pipewire-jack".to_owned(), true),
            ("jack2".to_owned(), false)
        ]
    );
    assert_eq!(
        providers[0].needs,
        BTreeSet::from(["libsynth".to_owned()]),
        "{providers:?}"
    );
    assert!(plan.offers_provider("synth", "2-1", "jack2"));
    assert!(!plan.offers_provider("synth", "2-1", "oldjack"));

    let only_one = upgraded(
        &[pkg("synth", "1-1"), pkg("desktop", "1-1")],
        [
            pkg("synth", "2-1").depends("jack"),
            pkg("desktop", "1-1"),
            pkg("jack2", "1-1").provides("jack"),
            pkg("pipewire-jack", "1-1")
                .provides("jack")
                .conflicts("desktop"),
        ],
    );
    assert_eq!(
        offered(&only_one.plan(), "synth"),
        [("jack2".to_owned(), true)]
    );
}

#[test]
fn an_update_installs_with_the_provider_chosen_and_nothing_more() {
    let shown = synth_needs_a_server().plan();
    let mut local = Local {
        picks: Some(vec![
            pick_from(&shown, "libsynth", "2-1"),
            Pick {
                provider: Some("jack2".to_owned()),
                ..pick_from(&shown, "synth", "2-1")
            },
        ]),
        ..Local::default()
    };
    let plan =
        synth_needs_a_server().plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

    for name in ["synth", "libsynth", "jack2"] {
        installs(&plan, name);
    }
    assert_eq!(holds(&plan, "editor"), &HoldReason::NotPicked);
    assert!(plan.package("pipewire-jack").is_none());
    assert!(local.left_out.is_empty(), "{:?}", local.left_out);
}

#[test]
fn a_package_an_update_would_add_is_needed_by_it() {
    let machine = Machine::new()
        .installed([pkg("app", "1-1"), pkg("tool", "1-1")])
        .repo(
            "extra",
            [
                pkg("app", "2-1").depends("new"),
                pkg("new", "1-1").depends("newer"),
                pkg("newer", "1-1"),
                pkg("tool", "2-1").depends("newer"),
            ],
        );
    let plan = machine.plan();
    assert_eq!(needs(&plan, "app"), names(&["new"]));
    assert_eq!(needs(&plan, "new"), names(&["newer"]));
    assert_eq!(needs(&plan, "tool"), names(&["newer"]));
    assert!(picking(&plan, "new").may_be_picked);

    let all = [("app", "2-1"), ("new", "1-1"), ("newer", "1-1")];
    assert_eq!(left_out(&machine, &mut Recorded::new(), &all), [""; 0]);
    // As when it is cleared, and the plan is not made again first.
    let alone = [("new", "1-1"), ("tool", "2-1")];
    assert_eq!(left_out(&machine, &mut Recorded::new(), &alone), [""; 0]);
}

/// The updates of `machine` that may be picked together are left out by none
/// of the choices the window allows: it ticks what an update needs with it,
/// and clears it with what it needs.
fn assert_every_selection_installs(machine: &Machine) {
    let recommended = machine.plan();
    let offered: Vec<(&str, &str)> = recommended
        .packages()
        .iter()
        .map(|entry| (&*entry.package.name, &*entry.package.version))
        .collect();
    for chosen in 1..1_u32 << offered.len() {
        let picks: Vec<(&str, &str)> = (0..offered.len())
            .filter(|place| chosen & 1 << place != 0)
            .map(|place| offered[place])
            .collect();
        let has = |wanted: &String| picks.iter().any(|(name, _)| name == wanted);
        let mut picked = picks.iter().map(|(name, _)| picking(&recommended, name));
        if picked.all(|picking| picking.may_be_picked && picking.needs.iter().all(has)) {
            let left_out = left_out(machine, &mut Recorded::new(), &picks);
            assert_eq!(left_out, [""; 0], "{picks:?}");
        }
    }
}

#[test]
fn every_selection_with_all_it_needs_installs_as_selected() {
    let app = pkg("app", "2-1").depends("new");
    let new = pkg("new", "1-1").depends("lib=2");
    let lib = pkg("lib", "2-1").provides("lib=2");
    let tool = pkg("tool", "2-1").depends("lib");
    let installed = ["app", "lib", "tool"].map(|name| pkg(name, "1-1"));
    let held = |lib: Pkg| lib.base("systemd").built(days_ago(2));
    for lib in [lib.clone(), held(lib)] {
        assert_every_selection_installs(&upgraded(
            &installed,
            [app.clone(), new.clone(), lib, tool.clone()],
        ));
    }

    let old_codec = pkg("codec-old", "1-1");
    let replaced = [old_codec, pkg("player", "1-1").depends("codec-old")];
    let codec = pkg("codec", "2-1")
        .replaces("codec-old")
        .conflicts("codec-old");
    let player = pkg("player", "2-1").depends("codec");
    let renamed = pkg("player-ng", "2-1").replaces("player").depends("codec");
    for player in [player, renamed] {
        assert_every_selection_installs(&upgraded(&replaced, [codec.clone(), player]));
    }

    let old_reader = pkg("reader", "1-1").conflicts("codec");
    let conflicting = [
        pkg("codec", "2-1").replaces("codec-old"),
        pkg("reader", "2-1"),
    ];
    let installed = [pkg("codec-old", "1-1"), old_reader];
    assert_every_selection_installs(&upgraded(&installed, conflicting));

    let mail = [pkg("mail", "1-1"), pkg("reader", "1-1"), pkg("app", "1-1")];
    let conflicting = [
        pkg("mail", "2-1"),
        pkg("reader", "2-1").conflicts("mail<2"),
        pkg("app", "2-1").depends("new"),
        pkg("new", "1-1").conflicts("mail<2"),
    ];
    assert_every_selection_installs(&upgraded(&mail, conflicting));
}

/// The player's upgrade removes `codec`, which was installed for itself.
fn player_changes_codec() -> Machine {
    Machine::new()
        .installed([pkg("player", "1-1").depends("codec"), pkg("codec", "1-1")])
        .repo(
            "extra",
            [
                pkg("player", "2-1").depends("codec-ng"),
                pkg("codec-ng", "1-1").conflicts("codec"),
                pkg("codec", "1-1"),
            ],
        )
}

#[test]
fn what_would_remove_a_package_installs_when_picked_and_approved() {
    let plan = player_changes_codec().plan();
    let reason = holds(&plan, "player").clone();
    assert!(matches!(reason, HoldReason::InTheWay { .. }));
    assert!(picking(&plan, "player").may_be_picked);
    let mut local = Local {
        picks: Some(vec![pick_from(&plan, "player", "2-1")]),
        ..Local::default()
    };
    let settle = |local: &mut Local| {
        player_changes_codec().plan_settled(&Rules::default(), &mut Recorded::new(), local)
    };

    assert_eq!(holds(&settle(&mut local), "player"), &reason);
    local.approved = vec![Held {
        name: "player".to_owned(),
        version: "2-1".to_owned(),
        reason,
    }];
    let approved = settle(&mut local);

    installs(&approved, "player");
    assert_eq!(approved.removals().len(), 1);
}

#[test]
fn what_gives_way_to_another_that_was_picked_is_not_left_out() {
    let runtime = |version: &str| pkg("runtime", version).base("kit");
    let machine = upgraded(
        &[pkg("kit", "1-1"), runtime("1-1")],
        [pkg("kit", "2-1").conflicts("runtime"), runtime("2-1")],
    );
    let shown = machine.plan();
    let approved = Held {
        name: "kit".to_owned(),
        version: "2-1".to_owned(),
        reason: holds(&shown, "kit").clone(),
    };
    let picks = ["kit", "runtime"].map(|name| pick_from(&shown, name, "2-1"));
    let mut local = Local {
        picks: Some(picks.to_vec()),
        approved: vec![approved],
        ..Local::default()
    };
    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

    installs(&plan, "kit");
    assert_eq!(plan.removals().len(), 1);
    assert_eq!(local.left_out, [""; 0]);
}

#[test]
fn what_no_choice_would_install_says_why() {
    let machine = upgraded(
        &[pkg("glibc", "2.43-1"), pkg("app", "1-1")],
        [
            pkg("glibc", "2.44-1").built(days_ago(1)),
            pkg("app", "2-1").depends("gone"),
        ],
    );

    let plan = machine.plan();

    let app = picking(&plan, "app");
    assert!(!app.may_be_picked);
    assert!(matches!(
        app.also[..],
        [HoldReason::MissingDependency { .. }]
    ));
}

/// Which of two packages comes in is settled when an upgrade names one, even
/// for another that either would do for and that libalpm comes to first.
#[test]
fn a_need_met_by_a_package_another_update_names_is_no_choice() {
    for named in ["broker", "daemon"] {
        let machine = upgraded(
            &[pkg("systemd", "1-1"), pkg("app", "1-1")],
            [
                pkg("app", "2-1").depends("units"),
                pkg("systemd", "2-1").depends(named),
                pkg("broker", "1-1").provides("units").depends("lib"),
                pkg("daemon", "1-1").provides("units").depends("lib"),
                pkg("lib", "1-1").depends(named),
            ],
        );
        let plan = machine.plan();
        for name in ["app", "systemd", named, "lib"] {
            installs(&plan, name);
        }
        assert_eq!(plan.packages().len(), 4);
        assert_every_selection_installs(&machine);
    }
}

/// libalpm comes to the broker first, which alone needs `bus-b`.
#[test]
fn what_only_a_package_not_chosen_needs_stops_no_update() {
    for broker_needs in [["bus", "bus-b"], ["bus-b", "bus"]] {
        let broker = broker_needs
            .into_iter()
            .fold(pkg("broker", "1-1").provides("units"), Pkg::depends);
        let offered = [
            pkg("app", "2-1").depends("units"),
            pkg("editor", "2-1"),
            broker,
            pkg("daemon", "1-1").provides("units"),
            pkg("bus-a", "1-1").provides("bus"),
            pkg("bus-b", "1-1").provides("bus"),
        ];
        let installed = ["app", "editor", "systemd"].map(|name| pkg(name, "1-1"));
        let systemd = pkg("systemd", "2-1").depends("daemon");
        let plan = upgraded(&installed, offered.clone().into_iter().chain([systemd])).plan();
        for name in ["app", "daemon", "editor", "systemd"] {
            installs(&plan, name);
        }
        assert_eq!(plan.packages().len(), 4);

        let plan = upgraded(&installed[..2], offered).plan();
        installs(&plan, "editor");
        assert!(matches!(
            holds(&plan, "app"),
            HoldReason::AmbiguousDependency { .. }
        ));
    }
}
