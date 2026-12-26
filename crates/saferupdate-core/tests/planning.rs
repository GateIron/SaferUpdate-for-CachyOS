// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Planning on small made-up machines, through the real libalpm: each test
//! is one way an upgrade goes, or fails to.

mod support;

use saferupdate_core::plan::{
    Change, HoldReason, KeptFor, Need, PendingUpgrade, Plan, PlanEntry, Status, WouldRemove,
};
use support::{BUILD_DATE, CREATED, DOWNLOAD_SIZE, Machine, holds, installs, names, pkg};

fn need(dependency: &str, needed_by: &str) -> Need {
    Need {
        dependency: dependency.to_owned(),
        needed_by: needed_by.to_owned(),
    }
}

/// The plan's total download size, as views read it.
fn download_size(plan: &Plan) -> serde_json::Value {
    serde_json::to_value(plan).unwrap()["download_size"].clone()
}

#[test]
fn a_plain_upgrade_installs() {
    let plan = Machine::new()
        .installed([pkg("editor", "1.0-1"), pkg("shell", "5.2-1")])
        .repo("extra", [pkg("editor", "1.1-1"), pkg("shell", "5.2-1")])
        .plan();

    assert_eq!(
        plan.packages(),
        [PlanEntry {
            package: PendingUpgrade {
                name: "editor".to_owned(),
                version: "1.1-1".to_owned(),
                repository: "extra".to_owned(),
                build_date: BUILD_DATE,
                download_size: DOWNLOAD_SIZE,
                change: Change::Upgrade {
                    from: "1.0-1".to_owned(),
                },
                replaces: Vec::new(),
            },
            status: Status::Install,
        }]
    );
    let json = serde_json::to_value(&plan).unwrap();
    assert_eq!(json["created"], CREATED);
    assert_eq!(json["download_size"], DOWNLOAD_SIZE);
}

#[test]
fn a_new_dependency_comes_in_with_the_upgrade_that_needs_it() {
    let plan = Machine::new()
        .installed([pkg("editor", "1.0-1")])
        .repo(
            "extra",
            [
                pkg("editor", "1.1-1").depends("spellcheck"),
                pkg("spellcheck", "2-1"),
            ],
        )
        .plan();

    installs(&plan, "editor");
    assert_eq!(
        installs(&plan, "spellcheck").change,
        Change::Dependency(need("spellcheck", "editor"))
    );
}

#[test]
fn a_replacement_installs_in_place_of_what_it_replaces() {
    let plan = Machine::new()
        .installed([pkg("oldname", "1-1")])
        .repo("extra", [pkg("newname", "2-1").replaces("oldname")])
        .plan();

    let newname = installs(&plan, "newname");
    assert_eq!(newname.change, Change::Replacement);
    assert_eq!(newname.replaces, names(&["oldname"]));
}

#[test]
fn an_upgrade_names_what_it_replaces() {
    let plan = Machine::new()
        .installed([pkg("tools", "1-1"), pkg("tools-extra", "1-1")])
        .repo("extra", [pkg("tools", "2-1").replaces("tools-extra")])
        .plan();

    let tools = installs(&plan, "tools");
    assert_eq!(
        tools.change,
        Change::Upgrade {
            from: "1-1".to_owned(),
        }
    );
    assert_eq!(tools.replaces, names(&["tools-extra"]));
}

#[test]
fn a_replacement_for_an_ignored_package_waits() {
    let plan = Machine::new()
        .installed([pkg("oldname", "1-1"), pkg("editor", "1.0-1")])
        .repo(
            "extra",
            [
                pkg("newname", "2-1").replaces("oldname"),
                pkg("editor", "1.1-1"),
            ],
        )
        .ignoring("oldname")
        .plan();

    assert_eq!(holds(&plan, "newname"), &HoldReason::Ignored);
    installs(&plan, "editor");
}

/// A runtime's plain name moves to its next major version, and the repository
/// keeps the old one as a package of its own, which an installed program
/// still needs. Nothing would install that package, and pacman would refuse
/// the whole upgrade.
#[test]
fn a_versioned_split_adds_the_package_that_keeps_the_old_version() {
    let plan = Machine::new()
        .installed([
            pkg("dotnet-runtime", "10.0.1-1").provides("dotnet-runtime-10.0"),
            pkg("pinta", "3.0-1").depends("dotnet-runtime-10.0"),
        ])
        .repo(
            "extra",
            [
                pkg("dotnet-runtime", "11.0.0-1").provides("dotnet-runtime-11.0"),
                pkg("dotnet-runtime-10.0", "10.0.2-1"),
                pkg("pinta", "3.0-1").depends("dotnet-runtime-10.0"),
            ],
        )
        .plan();

    installs(&plan, "dotnet-runtime");
    assert_eq!(
        installs(&plan, "dotnet-runtime-10.0").change,
        Change::Dependency(need("dotnet-runtime-10.0", "pinta"))
    );
    assert!(plan.package("pinta").is_none());
}

#[test]
fn an_ambiguous_provider_holds_the_upgrade_that_needs_it() {
    let plan = Machine::new()
        .installed([
            pkg("dotnet-runtime", "10.0.1-1").provides("dotnet-runtime-10.0"),
            pkg("pinta", "3.0-1").depends("dotnet-runtime-10.0"),
            pkg("editor", "1.0-1"),
        ])
        .repo(
            "extra",
            [
                pkg("dotnet-runtime", "11.0.0-1"),
                pkg("dotnet-runtime-10-bin", "10.0.2-1").provides("dotnet-runtime-10.0"),
                pkg("dotnet-sdk-10.0", "10.0.2-1").provides("dotnet-runtime-10.0"),
                pkg("editor", "1.1-1"),
            ],
        )
        .plan();

    assert_eq!(
        holds(&plan, "dotnet-runtime"),
        &HoldReason::AmbiguousDependency {
            need: need("dotnet-runtime-10.0", "pinta"),
            providers: names(&["dotnet-runtime-10-bin", "dotnet-sdk-10.0"]),
        }
    );
    installs(&plan, "editor");
    assert_eq!(plan.packages().len(), 2);
}

/// A rebuilt repository lags another: the new build needs an exact version
/// of a library that is not published yet, where pacman would ask to skip
/// the above packages.
#[test]
fn a_missing_exact_version_holds_the_upgrade_that_needs_it() {
    let plan = Machine::new()
        .installed([
            pkg("libffi", "3.8.1-1"),
            pkg("lib32-libffi", "3.8.1-1").depends("libffi=3.8.1"),
            pkg("editor", "1.0-1"),
        ])
        .repo("core", [pkg("libffi", "3.8.1-1"), pkg("editor", "1.1-1")])
        .repo(
            "multilib",
            [pkg("lib32-libffi", "3.8.2-1").depends("libffi=3.8.2")],
        )
        .plan();

    assert_eq!(
        holds(&plan, "lib32-libffi"),
        &HoldReason::MissingDependency(need("libffi=3.8.2", "lib32-libffi"))
    );
    installs(&plan, "editor");
    assert_eq!(download_size(&plan), DOWNLOAD_SIZE);
}

/// An upgrade breaks an exact version an installed package pins, and a
/// repository later in pacman's order still has the old version, which is
/// not what the upgrade would install.
#[test]
fn an_upgrade_that_breaks_an_installed_pin_waits() {
    let plan = Machine::new()
        .installed([
            pkg("audit", "4.1.4-1"),
            pkg("lib32-audit", "4.1.4-1").depends("audit=4.1.4"),
            pkg("editor", "1.0-1"),
        ])
        .repo("core-v3", [pkg("audit", "4.2.1-1.1")])
        .repo("core", [pkg("audit", "4.1.4-1"), pkg("editor", "1.1-1")])
        .repo(
            "multilib",
            [pkg("lib32-audit", "4.1.4-1").depends("audit=4.1.4")],
        )
        .plan();

    assert_eq!(
        holds(&plan, "audit"),
        &HoldReason::MissingDependency(need("audit=4.1.4", "lib32-audit"))
    );
    installs(&plan, "editor");
}

/// The versioned split, with nothing in the repositories that keeps the old
/// version, as for a program pinned to it from the AUR.
#[test]
fn a_split_runtime_that_no_repository_keeps_holds_the_runtime() {
    let plan = Machine::new()
        .installed([
            pkg("dotnet-runtime", "10.0.1-1").provides("dotnet-runtime-10.0"),
            pkg("pinta", "3.0-1").depends("dotnet-runtime-10.0"),
            pkg("editor", "1.0-1"),
        ])
        .repo(
            "extra",
            [
                pkg("dotnet-runtime", "11.0.0-1").provides("dotnet-runtime-11.0"),
                pkg("editor", "1.1-1"),
            ],
        )
        .plan();

    assert_eq!(
        holds(&plan, "dotnet-runtime"),
        &HoldReason::InTheWay {
            removes: vec![WouldRemove {
                name: "pinta".to_owned(),
                kept_for: Some(KeptFor::Itself)
            }]
        }
    );
    installs(&plan, "editor");
}

#[test]
fn a_conflict_holds_the_upgrade_that_brings_it() {
    let plan = Machine::new()
        .installed([pkg("player", "1-1"), pkg("codec", "1-1")])
        .repo(
            "extra",
            [pkg("player", "2-1").conflicts("codec"), pkg("codec", "1-1")],
        )
        .plan();

    assert_eq!(
        holds(&plan, "player"),
        &HoldReason::InTheWay {
            removes: vec![WouldRemove {
                name: "codec".to_owned(),
                kept_for: Some(KeptFor::Itself)
            }]
        }
    );
}

#[test]
fn a_package_added_for_an_upgrade_that_cannot_come_holds_that_upgrade() {
    let plan = Machine::new()
        .installed([
            pkg("dotnet-runtime", "10.0.1-1").provides("dotnet-runtime-10.0"),
            pkg("pinta", "3.0-1").depends("dotnet-runtime-10.0"),
            pkg("monitor", "1-1"),
        ])
        .repo(
            "extra",
            [
                pkg("dotnet-runtime", "11.0.0-1"),
                pkg("dotnet-runtime-10.0", "10.0.2-1").conflicts("monitor"),
                pkg("monitor", "1-1"),
            ],
        )
        .plan();

    assert_eq!(
        holds(&plan, "dotnet-runtime"),
        &HoldReason::InTheWay {
            removes: vec![WouldRemove {
                name: "monitor".to_owned(),
                kept_for: Some(KeptFor::Itself)
            }]
        }
    );
    assert!(plan.package("dotnet-runtime-10.0").is_none());
}

#[test]
fn an_upgrade_that_needs_a_held_one_waits_with_it() {
    let plan = Machine::new()
        .installed([
            pkg("toolkit", "1-1"),
            pkg("legacy", "1-1"),
            pkg("app", "1-1").depends("toolkit"),
        ])
        .repo(
            "extra",
            [
                pkg("toolkit", "2-1").conflicts("legacy"),
                pkg("legacy", "1-1"),
                pkg("app", "2-1").depends("toolkit>=2"),
            ],
        )
        .plan();

    assert!(matches!(
        holds(&plan, "toolkit"),
        HoldReason::InTheWay { .. }
    ));
    assert_eq!(
        holds(&plan, "app"),
        &HoldReason::HeldDependency {
            need: need("toolkit>=2", "app"),
            held: names(&["toolkit"]),
        }
    );
}

#[test]
fn what_pacman_ignores_waits() {
    let plan = Machine::new()
        .installed([pkg("kernel", "1-1"), pkg("editor", "1.0-1")])
        .repo("core", [pkg("kernel", "2-1"), pkg("editor", "1.1-1")])
        .ignoring("kernel")
        .plan();

    assert_eq!(holds(&plan, "kernel"), &HoldReason::Ignored);
    installs(&plan, "editor");
}

#[test]
fn what_pacman_ignores_by_group_waits() {
    let plan = Machine::new()
        .installed([pkg("kernel", "1-1").group("boot"), pkg("editor", "1.0-1")])
        .repo(
            "core",
            [pkg("kernel", "2-1").group("boot"), pkg("editor", "1.1-1")],
        )
        .ignoring_group("boot")
        .plan();

    assert_eq!(holds(&plan, "kernel"), &HoldReason::Ignored);
    installs(&plan, "editor");
}

#[test]
fn a_fresh_copy_comes_from_the_mirrors_and_leaves_the_machine_alone() {
    let fresh = Machine::new()
        .installed([pkg("editor", "1.0-1")])
        .repo("extra", [pkg("editor", "1.0-1")])
        .mirror("extra", [pkg("editor", "1.1-1")])
        .plan_on_fresh_copy();

    assert_eq!(installs(&fresh.plan, "editor").version, "1.1-1");
    assert!(fresh.system_sync_unchanged);
    assert_eq!(fresh.locks_left, Vec::<std::path::PathBuf>::new());
}
