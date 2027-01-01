// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Planning on small made-up machines, through the real libalpm: each test
//! is one way an upgrade goes, or fails to.

mod support;

use saferupdate_core::learned::{Learned, LearnedNeed};
use saferupdate_core::plan::{
    Change, HoldReason, KeptFor, Need, PendingUpgrade, Picking, Plan, PlanEntry, Status,
    WouldRemove,
};
use saferupdate_core::planner::Local;
use saferupdate_core::rules::Rules;
use support::{
    BUILD_DATE, CREATED, DOWNLOAD_SIZE, Machine, Pkg, Recorded, holds, installs, names, pkg,
};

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
                size: DOWNLOAD_SIZE,
                change: Change::Upgrade {
                    from: "1.0-1".to_owned(),
                },
                replaces: Vec::new(),
            },
            status: Status::Install,
            picking: Picking {
                may_be_picked: true,
                ..Picking::default()
            },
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

/// A runtime's plain name moves to its next major version, and the old one
/// becomes a package of its own, which an installed program still needs and
/// nothing would install.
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

/// libalpm would install the first of them without asking.
#[test]
fn an_upgrade_that_newly_needs_one_of_several_packages_waits() {
    let plan = Machine::new()
        .installed([pkg("synth", "1.0-1")])
        .repo(
            "extra",
            [
                pkg("synth", "1.1-1").depends("synth-data"),
                pkg("synth-data", "1.1-1").depends("jack"),
                pkg("jack2", "1.9-1").provides("jack"),
                pkg("pipewire-jack", "1.7-1").provides("jack"),
            ],
        )
        .plan();

    assert_eq!(
        holds(&plan, "synth"),
        &HoldReason::AmbiguousDependency {
            need: need("jack", "synth-data"),
            providers: names(&["jack2", "pipewire-jack"]),
        }
    );
}

#[test]
fn what_an_installed_package_provides_is_no_choice() {
    let plan = Machine::new()
        .installed([
            pkg("dejavu", "1-1").provides("font"),
            pkg("browser", "1-1").depends("font"),
            pkg("viewer", "1-1"),
        ])
        .repo(
            "extra",
            [
                pkg("browser", "2-1").depends("font"),
                pkg("viewer", "2-1").depends("noto"),
                pkg("dejavu", "1-1").provides("font"),
                pkg("noto", "1-1").provides("font"),
            ],
        )
        .plan();

    for name in ["browser", "viewer", "noto"] {
        installs(&plan, name);
    }
}

/// A rebuilt repository lags another: the new build needs an exact version of
/// a library that is not published yet.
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
fn a_package_that_replaces_one_that_waits_waits_as_long() {
    for (old, days) in [
        ("linux", 14),
        ("nvidia-utils", 14),
        ("glibc", 7),
        ("kwin", 7),
    ] {
        let as_it_is = |build: Pkg| {
            if old == "linux" {
                build.kernel()
            } else {
                build
            }
        };
        let waits = |out: i64| {
            let new = pkg("renamed", "2.0-1").replaces(old).conflicts(old);
            let new = as_it_is(new.provides(&format!("{old}=2.0")))
                .built(CREATED - out * 86_400)
                .published(CREATED - out * 86_400);
            let machine = Machine::new()
                .installed([as_it_is(pkg(old, "1.0-1"))])
                .repo("extra", [new]);
            machine.plan().package("renamed").unwrap().status != Status::Install
        };

        assert!(waits(days - 1), "{old}");
        assert!(!waits(days + 1), "{old}");
    }
}

#[test]
fn what_the_computer_runs_on_makes_way_only_for_one_that_is_the_same() {
    for (installed, new, may_be_asked) in [
        (pkg("sudo", "1-1"), pkg("codec", "1-1"), false),
        (
            pkg("sudo", "1-1"),
            pkg("sudo-git", "2-1").provides("sudo"),
            true,
        ),
        (
            pkg("sudo-git", "1-1").provides("sudo"),
            pkg("sudo", "1-1"),
            true,
        ),
        (
            pkg("sudo-git", "1-1").provides("sudo"),
            pkg("codec", "1-1"),
            false,
        ),
        (
            pkg("linux-firmware-intel", "1-1"),
            pkg("codec", "1-1"),
            false,
        ),
        (pkg("linux", "1-1").kernel(), pkg("codec", "1-1"), false),
        (pkg("old-codec", "1-1"), pkg("codec", "1-1"), true),
    ] {
        let (with, package) = (installed.name().to_owned(), new.name().to_owned());
        for as_dependency in [false, true] {
            let there = if as_dependency {
                installed.clone().pulled_in()
            } else {
                installed.clone()
            };
            let plan = Machine::new()
                .installed([pkg("player", "1-1"), pkg("tool", "1-1"), there.clone()])
                .repo(
                    "extra",
                    [
                        pkg("player", "2-1").depends(&format!("{package}>=1")),
                        pkg("tool", "2-1"),
                        new.clone().conflicts(&with),
                        there,
                    ],
                )
                .plan();

            installs(&plan, "tool");
            if may_be_asked {
                let asks =
                    as_dependency || matches!(holds(&plan, "player"), HoldReason::InTheWay { .. });
                assert!(asks, "{with} for {package}: {:?}", holds(&plan, "player"));
                continue;
            }
            assert_eq!(plan.removals(), [], "{with} for {package}");
            assert_eq!(
                holds(&plan, "player"),
                &HoldReason::ComputerNeeds {
                    package: package.clone(),
                    with: with.clone()
                },
            );
            assert!(!plan.package("player").unwrap().picking.may_be_picked);
        }
    }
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

/// It may never install, and the installed build is all this needs.
#[test]
fn what_needs_only_the_build_installed_does_not_wait_with_what_is_ignored() {
    let plan = Machine::new()
        .installed([pkg("qt6-base", "1-1"), pkg("viewer", "1-1")])
        .repo(
            "extra",
            [
                pkg("qt6-base", "2-1"),
                pkg("viewer", "2-1").depends("qt6-base"),
            ],
        )
        .ignoring("qt6-base")
        .plan();

    assert_eq!(holds(&plan, "qt6-base"), &HoldReason::Ignored);
    installs(&plan, "viewer");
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

/// The plan for `machine` once each of `needs`, a package with its version
/// and what it needs and does not say, is learned, and what is left of them.
fn plan_having_learned(machine: &Machine, needs: &[[&str; 3]]) -> (Plan, Learned) {
    let mut local = Local::default();
    local.learned.add(
        needs
            .iter()
            .map(|[package, version, dependency]| LearnedNeed {
                package: (*package).to_owned(),
                version: (*version).to_owned(),
                dependency: (*dependency).to_owned(),
                any_of: Vec::new(),
            }),
    );
    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);
    (plan, local.learned)
}

fn viewer_and_library() -> Machine {
    Machine::new()
        .installed([pkg("library", "1-1"), pkg("viewer", "1-1")])
        .repo("extra", [pkg("library", "2-1"), pkg("viewer", "2-1")])
}

/// Nobody may ever answer, or the package manager ever find a way.
#[test]
fn what_cannot_install_keeps_what_was_made_for_it_and_not_its_whole_release() {
    let machine = |library: Pkg| {
        let of_release = |name: &str, version: &str| pkg(name, version).group("plasma");
        Machine::new()
            .installed([
                pkg("legacy", "1-1"),
                of_release("library", "1-1"),
                of_release("applet", "1-1"),
                of_release("panel", "1-1"),
            ])
            .repo(
                "extra",
                [
                    pkg("legacy", "1-1"),
                    library.group("plasma"),
                    of_release("applet", "2-1").depends("library"),
                    of_release("panel", "2-1"),
                ],
            )
    };
    let refused = pkg("library", "2-1").depends("nowhere");
    let asking = pkg("library", "2-1").conflicts("legacy");
    for library in [refused, asking] {
        let (plan, _) = plan_having_learned(&machine(library), &[["applet", "2-1", "library>1-1"]]);

        assert_eq!(
            holds(&plan, "applet"),
            &HoldReason::DependsOnHeld {
                waits_for: "library".to_owned(),
                dependency: "library>1-1".to_owned(),
            }
        );
        installs(&plan, "panel");
    }
}

#[test]
fn an_upgrade_learned_to_need_a_newer_build_than_stays_waits_with_it() {
    let machine = viewer_and_library().ignoring("library");

    let (plan, _) = plan_having_learned(&machine, &[["viewer", "2-1", "library>1-1"]]);

    assert_eq!(
        holds(&plan, "viewer"),
        &HoldReason::DependsOnHeld {
            waits_for: "library".to_owned(),
            dependency: "library>1-1".to_owned(),
        }
    );
}

/// `viewer` needs one library that `a`, `b` or `c` may bring, and one that
/// `b` or `d` may.
#[test]
fn an_upgrade_waits_until_one_of_each_group_it_may_need_installs() {
    let all = ["a", "b", "c", "d", "viewer"];
    let any_of = |library: &str, packages: &[&str]| LearnedNeed {
        package: "viewer".to_owned(),
        version: "2-1".to_owned(),
        dependency: library.to_owned(),
        any_of: packages.iter().map(|name| format!("{name}>1-1")).collect(),
    };
    let waiting_with = |ignored: &[&str]| {
        let machine = Machine::new()
            .installed(all.map(|name| pkg(name, "1-1")))
            .repo("extra", all.map(|name| pkg(name, "2-1")));
        let machine = ignored
            .iter()
            .fold(machine, |machine, name| machine.ignoring(name));
        let mut local = Local::default();
        local.learned.add([
            any_of("libone.so.1", &["a", "b", "c"]),
            any_of("libtwo.so.1", &["b", "d"]),
        ]);
        let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);
        match &plan.package("viewer").unwrap().status {
            Status::Install => None,
            Status::Hold { reason } => Some(reason.clone()),
        }
    };
    let waits = |library: &str, held: &[&str]| {
        Some(HoldReason::HeldDependency {
            need: need(library, "viewer"),
            held: held.iter().map(|&name| name.to_owned()).collect(),
        })
    };

    let one = waits("libone.so.1", &["a", "b", "c"]);
    assert_eq!(
        waiting_with(&["a", "b", "c"]),
        one,
        "`d` alone has not both"
    );
    let two = waits("libtwo.so.1", &["b", "d"]);
    assert_eq!(waiting_with(&["a", "b", "d"]), two, "nor does `c`");
    assert_eq!(waiting_with(&["a", "b"]), None, "`c` and `d` do");
    assert_eq!(waiting_with(&["a", "c", "d"]), None, "`b` does");
}

#[test]
fn an_upgrade_learned_to_need_a_build_no_one_offers_waits() {
    let (plan, _) = plan_having_learned(&viewer_and_library(), &[["viewer", "2-1", "library>2-1"]]);

    installs(&plan, "library");
    assert_eq!(
        holds(&plan, "viewer"),
        &HoldReason::MissingDependency(need("library>2-1", "viewer"))
    );
}

#[test]
fn what_stays_keeps_the_library_it_was_learned_to_need() {
    let machine = viewer_and_library().ignoring("viewer");

    let (plan, _) = plan_having_learned(&machine, &[["viewer", "1-1", "library<2-1"]]);

    assert_eq!(
        holds(&plan, "library"),
        &HoldReason::NeededByHeld {
            waits_for: "viewer".to_owned(),
            dependency: "library<2-1".to_owned(),
        }
    );
}

#[test]
fn what_was_learned_of_a_build_no_longer_there_is_forgotten() {
    let gone = ["viewer", "0-1", "library<1-1"];
    let archived = ["viewer", "1.5-1", "library>1-1"];
    let there = ["viewer", "2-1", "library>1-1"];
    let added = ["helper", "1-1", "library>1-1"];

    let (_, learned) = plan_having_learned(&viewer_and_library(), &[gone, archived, there, added]);

    let left = serde_json::to_value(&learned).unwrap();
    assert_eq!(
        left,
        serde_json::json!([
            {"package": "helper", "version": "1-1", "dependency": "library>1-1"},
            {"package": "viewer", "version": "1.5-1", "dependency": "library>1-1"},
            {"package": "viewer", "version": "2-1", "dependency": "library>1-1"},
        ])
    );
}
