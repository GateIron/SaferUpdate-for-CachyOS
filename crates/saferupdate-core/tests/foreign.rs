// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Updates to packages no repository has, from the AUR, on small made-up
//! machines through the real libalpm, with recorded answers from the AUR:
//! what installs, what waits, and what is built again for a library that
//! drops a soname.

mod support;

use saferupdate_core::conflicts::FileConflict;
use saferupdate_core::failed_build::FailedBuild;
use saferupdate_core::plan::{
    Built, Change, ForeignChange, HoldReason, KeptFor, Missing, Need, Plan, Rebuild, Status,
};
use saferupdate_core::planner::Local;
use saferupdate_core::record::Held;
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{Seen, Upkeep, Waiting};
use std::collections::BTreeSet;
use support::shown::pick_from;
use support::{
    CREATED, MAINTAINER, Machine, Pkg, Recorded, days_ago, foreign, holds, installs, pkg,
};

const AUR_INFO: &str = include_str!("fixtures/aur-info.json");

/// When what starts to wait as a plan is made at `CREATED` may install, by
/// the rules as shipped.
const WAITED: i64 = CREATED + 14 * 86_400;

fn need(dependency: &str, needed_by: &str) -> Need {
    Need {
        dependency: dependency.to_owned(),
        needed_by: needed_by.to_owned(),
    }
}

fn status<'p>(plan: &'p Plan, name: &str) -> &'p Status {
    &foreign(plan, name).status
}

#[test]
fn the_aur_s_answer_gives_each_update_and_how_it_is_built() {
    let plan = Machine::new()
        .installed([
            pkg("paru", "2.1.0-1"),
            pkg("paru-bin", "2.1.0-1"),
            pkg("git", "2.52.0-1"),
            pkg("pacman", "7.1.0-1")
                .provides("libalpm.so=16-64")
                .depends("openssl"),
            pkg("openssl", "3.6.0-1")
                .provides("libssl.so=3-64")
                .provides("libcrypto.so=3-64"),
        ])
        .repo(
            "core",
            [
                pkg("git", "2.52.0-1"),
                pkg("pacman", "7.1.0-1")
                    .provides("libalpm.so=16-64")
                    .depends("openssl"),
                pkg("openssl", "3.6.0-1")
                    .provides("libssl.so=3-64")
                    .provides("libcrypto.so=3-64"),
            ],
        )
        .repo("extra", [pkg("rust", "1:1.92.0-1").provides("cargo")])
        .plan_with(
            &Rules::default(),
            &mut Recorded::new().aur_answers(AUR_INFO),
        );

    let paru = foreign(&plan, "paru");
    assert_eq!(paru.status, Status::Install);
    assert_eq!(paru.update.version, "2.2.1-1");
    assert_eq!(paru.update.installed(), Some("2.1.0-1"));
    assert_eq!(paru.update.built, Built::Here);
    let paru_bin = foreign(&plan, "paru-bin");
    assert_eq!(paru_bin.update.built, Built::Prebuilt);
    // First seen, it is on probation, and the AUR has it flagged.
    assert_eq!(
        paru_bin.status,
        Status::Hold {
            reason: HoldReason::Flagged {
                since: 1_766_000_000
            }
        }
    );
    // What building paru needs installs with the rest of the update.
    assert_eq!(
        installs(&plan, "rust").change,
        Change::Dependency(need("cargo", "paru"))
    );
}

/// qt6-base 6.13 waits, gtk3 installs, and four packages from the AUR
/// are installed.
fn qt_waits() -> Machine {
    Machine::new()
        .installed([
            pkg("qt6-base", "6.12.1-1"),
            pkg("gtk3", "1-1"),
            pkg("cmake", "4.1-1"),
            pkg("qt-app", "1-1"),
            pkg("qt-tool", "1-1"),
            pkg("qt-app-bin", "1-1"),
            pkg("gtk-app-bin", "1-1"),
        ])
        .repo(
            "extra",
            [
                pkg("qt6-base", "6.13.0-1").built(days_ago(2)),
                pkg("gtk3", "1-2"),
                pkg("cmake", "4.1-1"),
            ],
        )
}

#[test]
fn a_package_built_here_waits_only_when_building_it_needs_a_held_version() {
    let mut recorded = Recorded::new()
        .in_aur("qt-app", "2-1", &["qt6-base>=6.13"], &["cmake"])
        .in_aur("qt-tool", "2-1", &["qt6-base", "gtk3"], &["cmake"]);

    let plan = qt_waits().plan_with(&Rules::default(), &mut recorded);

    assert!(matches!(
        holds(&plan, "qt6-base"),
        HoldReason::NewSeries { .. }
    ));
    assert_eq!(
        status(&plan, "qt-app"),
        &Status::Hold {
            reason: HoldReason::BuildNeedsHeld {
                waits_for: "qt6-base".to_owned(),
                dependency: "qt6-base>=6.13".to_owned(),
            },
        }
    );
    assert_eq!(status(&plan, "qt-tool"), &Status::Install);
}

#[test]
fn a_prebuilt_package_waits_when_it_depends_on_a_held_one() {
    let mut recorded = Recorded::new()
        .in_aur("qt-app-bin", "2-1", &["qt6-base"], &[])
        .in_aur("gtk-app-bin", "2-1", &["gtk3"], &[]);

    let plan = qt_waits().plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        status(&plan, "qt-app-bin"),
        &Status::Hold {
            reason: HoldReason::DependsOnHeld {
                waits_for: "qt6-base".to_owned(),
                dependency: "qt6-base".to_owned(),
            },
        }
    );
    assert_eq!(status(&plan, "gtk-app-bin"), &Status::Install);
}

#[test]
fn a_package_waits_with_one_from_the_aur_it_needs() {
    let mut recorded = Recorded::new()
        .in_aur("qt-app", "2-1", &["qt6-base>=6.13"], &["cmake"])
        .in_aur("qt-tool", "2-1", &["qt-app>=2"], &["cmake"])
        .in_aur("qt-app-bin", "2-1", &["qt-tool"], &[]);

    let plan = qt_waits().plan_with(&Rules::default(), &mut recorded);

    assert!(matches!(status(&plan, "qt-app"), Status::Hold { .. }));
    assert_eq!(
        status(&plan, "qt-tool"),
        &Status::Hold {
            reason: HoldReason::BuildNeedsHeld {
                waits_for: "qt-app".to_owned(),
                dependency: "qt-app>=2".to_owned(),
            },
        }
    );
    assert_eq!(
        status(&plan, "qt-app-bin"),
        &Status::Hold {
            reason: HoldReason::DependsOnHeld {
                waits_for: "qt-tool".to_owned(),
                dependency: "qt-tool".to_owned(),
            },
        }
    );
}

#[test]
fn a_package_needing_what_no_repository_has_waits() {
    let mut recorded = Recorded::new().in_aur("gtk-app-bin", "2-1", &["libnowhere"], &[]);

    let plan = qt_waits().plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        status(&plan, "gtk-app-bin"),
        &Status::Hold {
            reason: HoldReason::MissingDependency(need("libnowhere", "gtk-app-bin")),
        }
    );
}

#[test]
fn nothing_builds_without_a_builder_and_nothing_is_added_for_it() {
    let mut local = Local {
        unbuildable: Some(HoldReason::NoBuilder {
            missing: Missing::Account,
        }),
        ..Local::default()
    };
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("extra", [pkg("rust", "1.92.0-1").provides("cargo")]);
    let mut recorded = Recorded::new().in_aur("tool", "2-1", &[], &["cargo"]);

    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert_eq!(
        status(&plan, "tool"),
        &Status::Hold {
            reason: HoldReason::NoBuilder {
                missing: Missing::Account
            },
        }
    );
    assert!(plan.package("rust").is_none());
}

#[test]
fn an_aur_that_cannot_be_read_is_a_warning() {
    let plan = qt_waits().plan_with(&Rules::default(), &mut Recorded::new().aur_down());

    assert_eq!(plan.foreign(), []);
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("AUR"))
    );
}

#[test]
fn a_version_older_than_the_one_installed_is_no_update() {
    // A package built from its source's latest commit is newer than the
    // AUR's version.
    let machine = Machine::new().installed([pkg("tool-git", "2.1.r40.gabcdef-1")]);
    let mut recorded = Recorded::new().in_aur("tool-git", "2.1-1", &[], &["git"]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(plan.foreign(), []);
}

// --- Builds again for a library that drops a soname.

fn program_linking_libfoo() -> Vec<u8> {
    support::program_linking(&["foo"], 1).0
}

/// libfoo 2 drops `libfoo.so=1-64`; `app`, from the AUR, is installed as
/// `installed` has it.
fn libfoo_drops_its_soname(app: support::Pkg) -> Machine {
    Machine::new()
        .installed([
            pkg("libfoo", "1-1").provides("libfoo.so=1-64"),
            pkg("gcc", "15.2.1-1"),
            app,
        ])
        .repo(
            "extra",
            [
                pkg("libfoo", "2-1").provides("libfoo.so=2-64"),
                pkg("gcc", "15.2.1-1"),
            ],
        )
}

#[test]
fn a_package_linking_a_dropped_soname_is_built_again() {
    let app = pkg("app", "1.0-1").file("usr/bin/app", program_linking_libfoo());
    let mut recorded = Recorded::new().in_aur("app", "1.0-1", &["libfoo"], &["gcc"]);

    let plan = libfoo_drops_its_soname(app).plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "libfoo");
    let app = foreign(&plan, "app");
    assert_eq!(app.status, Status::Install);
    assert_eq!(app.update.version, "1.0-1");
    assert_eq!(
        app.update.rebuild,
        Some(Rebuild::Dropped {
            library: "libfoo".to_owned(),
            soname: "libfoo.so=1-64".to_owned(),
            declared: false,
        })
    );
}

#[test]
fn a_package_declaring_a_dropped_soname_is_built_again_and_lets_the_library_install() {
    let app = pkg("app", "1.0-1").depends("libfoo.so=1-64");
    let mut recorded = Recorded::new().in_aur("app", "1.0-1", &["libfoo.so"], &["gcc"]);

    let plan = libfoo_drops_its_soname(app).plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "libfoo");
    assert_eq!(
        foreign(&plan, "app").update.rebuild,
        Some(Rebuild::Dropped {
            library: "libfoo".to_owned(),
            soname: "libfoo.so=1-64".to_owned(),
            declared: true,
        })
    );
    assert_eq!(plan.assumed(), ["libfoo.so=1-64"]);
}

#[test]
fn what_a_build_for_a_library_that_waits_needs_is_not_added() {
    let app = pkg("app", "1.0-1").depends("libfoo.so=1-64");
    let machine = libfoo_drops_its_soname(app)
        .repo("core", [pkg("cmake", "4-1"), pkg("swig", "4-1")])
        .ignoring("libfoo");
    let mut recorded = Recorded::new()
        .in_aur("app", "1.0-1", &["libfoo.so", "helper"], &["cmake"])
        .in_aur("helper", "1-1", &[], &["swig"]);
    let mut local = Local::default();
    let waiting = Waiting::of(&recorded.aur.packages[1], None, 0);
    local.maintainers.new.insert("helper".to_owned(), waiting);

    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert_eq!(plan.foreign(), []);
    assert_eq!(plan.package("cmake"), None);
    assert_eq!(plan.package("swig"), None);
}

/// A library nothing needs any more, in the way of an upgrade, on a machine
/// with `app`, which no repository has, holding `program`.
fn libfoo_makes_way(program: Vec<u8>) -> Plan {
    Machine::new()
        .installed([
            pkg("player", "1-1"),
            pkg("libfoo", "1-1")
                .pulled_in()
                .file("usr/lib/libfoo.so.1", Vec::new()),
            pkg("app", "1.0-1").file("usr/bin/app", program),
        ])
        .repo(
            "extra",
            [
                pkg("player", "2-1").conflicts("libfoo"),
                pkg("libfoo", "1-1"),
            ],
        )
        .plan()
}

/// What was built elsewhere may link to a library without saying so, and
/// counts as linking to it when that cannot be told.
#[test]
fn a_library_a_foreign_package_may_link_to_is_not_removed_unasked() {
    let mut other_class = program_linking_libfoo();
    other_class[4] = 0;
    let mut cut_short = program_linking_libfoo();
    cut_short.truncate(64);
    for program in [program_linking_libfoo(), other_class, cut_short] {
        let plan = libfoo_makes_way(program);

        let HoldReason::InTheWay { removes } = holds(&plan, "player") else {
            panic!("{:?}", holds(&plan, "player"));
        };
        assert_eq!(
            removes[0].kept_for,
            Some(KeptFor::Linked {
                package: "app".to_owned(),
            })
        );
    }

    let plan = libfoo_makes_way(b"#!/bin/sh\n".to_vec());
    assert_eq!(plan.removals().len(), 1);
}

#[test]
fn a_library_a_foreign_package_links_to_is_not_offered_for_removal() {
    let libfoo = || pkg("libfoo", "1-1").file("usr/lib/libfoo.so.1", Vec::new());
    let machine = Machine::new()
        .installed([
            pkg("player", "1-1"),
            libfoo(),
            pkg("app", "1.0-1").file("usr/bin/app", program_linking_libfoo()),
        ])
        .repo("extra", [pkg("player", "2-1"), libfoo()]);
    let mut local = Local::default();
    local.conflicts.add([FileConflict {
        package: "player".to_owned(),
        version: "2-1".to_owned(),
        with: "libfoo".to_owned(),
        with_version: "1-1".to_owned(),
    }]);

    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

    let [player, libfoo] = &plan.conflicts()[0].choices;
    assert!(player.may_be_made);
    assert!(!libfoo.may_be_made);
    assert_eq!(libfoo.needed_by, BTreeSet::from(["app".to_owned()]));
}

#[test]
fn a_package_declaring_a_dropped_soname_the_aur_lacks_holds_the_library() {
    let app = pkg("app", "1.0-1").depends("libfoo.so=1-64");

    let plan = libfoo_drops_its_soname(app).plan_with(&Rules::default(), &mut Recorded::new());

    assert!(matches!(
        holds(&plan, "libfoo"),
        HoldReason::InTheWay { removes } if removes[0].name == "app"
    ));
    assert_eq!(plan.foreign(), []);
}

#[test]
fn a_library_waits_while_the_package_needing_it_cannot_be_built_again() {
    let app = pkg("app", "1.0-1").file("usr/bin/app", program_linking_libfoo());
    let mut recorded = Recorded::new().in_aur("app", "1.0-1", &["libnowhere"], &["gcc"]);

    let plan = libfoo_drops_its_soname(app).plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        holds(&plan, "libfoo"),
        &HoldReason::NeededByHeld {
            waits_for: "app".to_owned(),
            dependency: "libfoo.so=1-64".to_owned(),
        }
    );
    // Nothing is built again, and the plan says why.
    let missing = HoldReason::MissingDependency(need("libnowhere", "app"));
    assert_eq!(status(&plan, "app"), &Status::Hold { reason: missing });
}

#[test]
fn a_package_declaring_a_dropped_soname_holds_the_library_while_the_aur_is_down() {
    let app = pkg("app", "1.0-1").depends("libfoo.so=1-64");
    let mut recorded = Recorded::new()
        .in_aur("app", "1.0-1", &["libfoo.so"], &["gcc"])
        .aur_down();

    let plan = libfoo_drops_its_soname(app).plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        holds(&plan, "libfoo"),
        &HoldReason::NeededByHeld {
            waits_for: "app".to_owned(),
            dependency: "libfoo.so=1-64".to_owned(),
        }
    );
}

/// As once the build of `name` from the AUR for `cause` has failed today.
fn with_failed_build(name: &str, cause: &str) -> Local {
    let recorded = Recorded::new().in_aur(name, "1.0-1", &[], &[]);
    let seen = Seen {
        failed: Some(FailedBuild {
            version: "1.0-1".to_owned(),
            cause: cause.to_owned(),
            at: CREATED - 3_600,
            times: 1,
            ..FailedBuild::default()
        }),
        ..Seen::of(&recorded.aur.packages[0], "1.0-1")
    };
    let mut local = Local::default();
    local.maintainers.packages.insert(name.to_owned(), seen);
    local
}

/// A program whose build for a library or a language failed today holds it,
/// whether it declares what that drops, only links it, or is in the language's
/// directory, and so does one that cannot be built as the AUR is down or does
/// not have it. A person may still pick the library, and a fix for a flaw under
/// attack that installs only with it, or with what is built with that, does not
/// wait.
#[test]
fn a_library_waits_for_a_program_not_built_again_unless_picked_or_under_attack() {
    let rules = Rules::default();
    let app = || pkg("app", "1.0-1");
    let python = Machine::new()
        .installed([
            pkg("python", "3.13.5-1"),
            app().file("usr/lib/python3.13/site-packages/app.py", Vec::new()),
        ])
        .repo("extra", [pkg("python", "3.14.0-1")]);
    let declares = app().depends("libfoo.so=1-64");
    let links = app().file("usr/bin/app", program_linking_libfoo());
    for (machine, declares, library, version, drops) in [
        (
            libfoo_drops_its_soname(declares),
            true,
            "libfoo",
            "2-1",
            "libfoo.so=1-64",
        ),
        (
            libfoo_drops_its_soname(links),
            false,
            "libfoo",
            "2-1",
            "libfoo.so=1-64",
        ),
        (python, false, "python", "3.14.0-1", "python=3.13"),
    ] {
        // `reader`'s new build needs the library's, and `suite` is built with it.
        let reader = pkg("reader", "2-1").depends(&format!("{library}={version}"));
        let suite = |version| pkg("suite", version).base("reader");
        let machine = machine
            .installed([pkg("reader", "1-1"), suite("1-1")])
            .repo("fixes", [reader, suite("2-1")]);
        let cause = drops.replace('=', if library == "python" { " " } else { "=" });
        let failed = with_failed_build("app", &cause);
        for (why, local) in [
            ("failed", failed),
            ("the AUR is down", Local::default()),
            ("not in the AUR", Local::default()),
        ] {
            let which = format!("{drops}, {why}");
            let is_gone = why == "not in the AUR";
            // Such a one makes way for the library if a person has it do so.
            if is_gone && declares {
                continue;
            }
            let plan = |flaw: Option<(&str, bool)>, picks: Option<&Plan>| {
                let mut recorded = match why {
                    "not in the AUR" => Recorded::new(),
                    _ => Recorded::new().in_aur("app", "1.0-1", &[], &["gcc"]),
                };
                if why == "the AUR is down" {
                    recorded = recorded.aur_down();
                }
                if let Some((fixed, exploited)) = flaw {
                    recorded = recorded.flaw("CVE-2026-1", exploited, fixed, "1-1", "2-1");
                }
                let shown = picks.map(|plan| {
                    let others = ["reader", "suite"].map(|name| pick_from(plan, name, "2-1"));
                    [vec![pick_from(plan, library, version)], others.to_vec()].concat()
                });
                let mut local = Local {
                    picks: shown,
                    ..local.clone()
                };
                machine.plan_settled(&rules, &mut recorded, &mut local)
            };

            let waits = plan(Some(("reader", false)), None);
            let reason = HoldReason::NeededByHeld {
                waits_for: "app".to_owned(),
                dependency: drops.to_owned(),
            };
            assert_eq!(holds(&waits, library), &reason, "{which}");
            if why == "failed" {
                let failed = status(&waits, "app");
                let says = matches!(failed, Status::Hold { reason: HoldReason::BuildFailed {
                    built_for: Some(built_for), .. } } if built_for == library);
                assert!(says, "{which}: {failed:?}");
            }

            for plan in [
                plan(None, Some(&waits)),
                plan(Some(("reader", true)), None),
                plan(Some(("suite", true)), None),
            ] {
                for name in [library, "reader", "suite"] {
                    installs(&plan, name);
                }
                assert_eq!(plan.foreign_installs().count(), 0, "{which}");
                let mut warnings = plan.warnings().iter();
                let warns = warnings.any(|warning| warning.contains("app needs libfoo.so=1-64"));
                assert_eq!(warns, is_gone && library == "libfoo", "{which}");
            }
        }
    }
}

#[test]
fn a_build_that_failed_for_a_library_is_tried_again_with_it_when_picked() {
    let app = pkg("app", "1.0-1").depends("libfoo.so=1-64");
    let machine = libfoo_drops_its_soname(app);
    let mut recorded = Recorded::new().in_aur("app", "1.0-1", &[], &["gcc"]);
    let mut local = with_failed_build("app", "libfoo.so=1-64");
    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);
    assert_eq!(
        foreign(&plan, "app").picking.needs,
        BTreeSet::from(["libfoo".to_owned()])
    );

    let picks = [("app", "1.0-1"), ("libfoo", "2-1")];
    let picks = picks.map(|(name, version)| pick_from(&plan, name, version));
    local.picks = Some(picks.to_vec());
    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    installs(&plan, "libfoo");
    assert_eq!(*status(&plan, "app"), Status::Install);
}

/// It is tried again the next night, then each week, or as soon as the AUR or
/// what it is built against has something new or a person picks it. What it
/// needs new from the AUR is not installed meanwhile.
#[test]
fn an_update_that_did_not_build_waits_until_it_may() {
    const SAME: [&str; 5] = ["2-1", "6.0-1", "15.1-1", "1-1", "0"];
    let against = [("qt", "6.0"), ("gcc", "15.1"), ("helper", "1-1 0")];
    for (what, [version, qt, gcc, helper, pushed], times, hours_ago, builds) in [
        ("the same night", SAME, 1, 3, false),
        ("the next night", SAME, 1, 23, true),
        ("the night after", SAME, 2, 24, false),
        ("the next week", SAME, 2, 7 * 24, true),
        (
            "version",
            ["3-1", "6.0-1", "15.1-1", "1-1", "0"],
            2,
            3,
            true,
        ),
        (
            "revision",
            ["2-1", "6.0-1", "15.1-1", "1-1", "9"],
            2,
            3,
            true,
        ),
        (
            "library",
            ["2-1", "6.1-1", "15.1-1", "1-1", "0"],
            2,
            3,
            true,
        ),
        (
            "rebuild",
            ["2-1", "6.0-2", "15.1-1", "1-1", "0"],
            2,
            3,
            false,
        ),
        (
            "compiler",
            ["2-1", "6.0-1", "15.2-1", "1-1", "0"],
            2,
            3,
            true,
        ),
        ("helper", ["2-1", "6.0-1", "15.1-1", "1-2", "0"], 2, 3, true),
    ] {
        let machine = Machine::new()
            .installed([pkg("app", "1-1"), pkg("qt", qt), pkg("editor", "1-1")])
            .repo("extra", [pkg("gcc", gcc), pkg("editor", "2-1")]);
        let mut recorded = Recorded::new()
            .in_aur("app", version, &["qt", "helper"], &["gcc"])
            .pushed("app", pushed.parse().unwrap())
            .in_aur("helper", helper, &[], &[]);
        let failed = FailedBuild {
            version: "2-1".to_owned(),
            against: against
                .map(|(name, version)| (name.to_owned(), version.to_owned()))
                .into(),
            at: CREATED - hours_ago * 3_600,
            times,
            ..FailedBuild::default()
        };
        let seen = Seen {
            failed: Some(failed),
            ..Seen::of(&recorded.aur.packages[0], "1-1")
        };
        let waiting = Waiting::of(&recorded.aur.packages[1], None, 0);
        let mut local = Local::default();
        let maintainers = &mut local.maintainers;
        maintainers.packages.insert("app".to_owned(), seen);
        maintainers.new.insert("helper".to_owned(), waiting);

        let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

        installs(&plan, "editor");
        let built = plan.foreign_installs().count();
        assert_eq!(built, if builds { 2 } else { 0 }, "{what}: {plan:#?}");
        if !builds {
            let reason = &foreign(&plan, "app").status;
            let is_told = matches!(
                reason,
                Status::Hold {
                    reason: HoldReason::UpdateBuildFailed { .. }
                }
            );
            assert!(is_told, "{what}: {reason:?}");

            let picks = [("app", "2-1"), ("helper", "1-1")];
            let picks = picks.map(|(name, version)| pick_from(&plan, name, version));
            local.picks = Some(picks.to_vec());
            let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);
            let built = plan.foreign_installs().count();
            assert_eq!(built, 2, "{what}, and picked: {plan:#?}");
        }
    }
}

/// The plan says only that it waits for its maintainer.
#[test]
fn a_failed_build_of_one_that_also_waits_is_tried_again_when_picked() {
    let machine = Machine::new().installed([pkg("app", "1-1")]);
    let mut recorded = Recorded::new().in_aur("app", "2-1", &[], &[]);
    let failed = FailedBuild {
        version: "2-1".to_owned(),
        at: CREATED - 3_600,
        times: 1,
        ..FailedBuild::default()
    };
    let seen = Seen {
        maintainer: Some("before".to_owned()),
        failed: Some(failed),
        ..Seen::of(&recorded.aur.packages[0], "1-1")
    };
    let mut local = Local::default();
    let packages = &mut local.maintainers.packages;
    packages.insert("app".to_owned(), seen);
    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);
    let reason = waits(&plan, "app").clone();
    assert!(matches!(reason, HoldReason::MaintainerChanged { .. }));

    local.picks = Some(vec![pick_from(&plan, "app", "2-1")]);
    local.approved = vec![Held {
        name: "app".to_owned(),
        version: "2-1".to_owned(),
        reason,
    }];
    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert_eq!(*status(&plan, "app"), Status::Install);
}

/// A person who had Python install without it is not asked again at Python's
/// next update.
#[test]
fn a_package_left_on_the_python_before_holds_no_update_of_this_one() {
    let thing = pkg("thing", "1.0-1").file("usr/lib/python3.13/a.py", Vec::new());
    let of_both = thing.clone().file("usr/lib/python3.14/a.py", Vec::new());
    for (thing, offered, goes) in [
        (&thing, "3.14.1-1", true),
        (&thing, "3.15.0-1", true),
        (&of_both, "3.15.0-1", false),
    ] {
        let machine = Machine::new()
            .installed([pkg("python", "3.14.0-1"), thing.clone()])
            .repo("core", [pkg("python", offered)]);

        let plan = machine.plan_with(&Rules::default(), &mut Recorded::new());

        if goes {
            installs(&plan, "python");
        } else {
            holds(&plan, "python");
        }
    }
}

/// A kernel with an update, and `module`, which no repository has.
fn kernel_with(module: Pkg) -> Machine {
    let new = pkg("linux", "7.4-1").without_files().built(days_ago(60));
    Machine::new()
        .installed([pkg("linux", "7.3-1").kernel(), module])
        .repo("core", [new])
}

fn network_module() -> Pkg {
    pkg("r8168", "8.055-1").module("7.3-1-linux")
}

/// `network_module` as seen once its build for `cause` has failed this many
/// `times`, the last of them `hours_ago`.
fn failed_for(cause: &str, times: u32, hours_ago: i64) -> Seen {
    let recorded = Recorded::new().in_aur("r8168", "8.055-1", &[], &[]);
    Seen {
        failed: Some(FailedBuild {
            version: "8.055-1".to_owned(),
            cause: cause.to_owned(),
            at: CREATED - hours_ago * 3_600,
            times,
            ..FailedBuild::default()
        }),
        ..Seen::of(&recorded.aur.packages[0], "8.055-1")
    }
}

#[test]
fn a_module_is_built_again_with_the_kernel_it_is_for() {
    let mut recorded = Recorded::new().in_aur("r8168", "8.055-1", &["linux"], &[]);

    let plan = kernel_with(network_module()).plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "linux");
    let module = foreign(&plan, "r8168");
    assert_eq!(module.status, Status::Install);
    assert_eq!(
        module.update.rebuild,
        Some(Rebuild::Kernel {
            package: "linux".to_owned(),
            version: "7.4-1".to_owned(),
        })
    );
    assert_eq!(plan.sets()[0].packages, ["linux", "r8168"]);
}

#[test]
fn a_kernel_waits_for_a_module_not_built_again_unless_picked() {
    let rules = Rules::default();
    let in_aur = |needs| Recorded::new().in_aur("r8168", "8.055-1", needs, &[]);
    let failed = |times, hours_ago: i64| {
        let mut local = Local::default();
        let seen = failed_for("linux 7.4-1", times, hours_ago);
        local.maintainers.packages.insert("r8168".to_owned(), seen);
        local
    };
    let with_dkms = pkg("r8168", "8.055-1");
    for (waits, module, mut recorded, local) in [
        (true, network_module(), Recorded::new(), Local::default()),
        (
            true,
            network_module(),
            Recorded::new().aur_down(),
            Local::default(),
        ),
        (
            true,
            network_module(),
            in_aur(&["libnowhere"]),
            Local::default(),
        ),
        (true, network_module(), in_aur(&[]), failed(1, 3)),
        (false, network_module(), in_aur(&[]), failed(1, 9)),
        (true, network_module(), in_aur(&[]), failed(2, 6 * 24)),
        (false, network_module(), in_aur(&[]), failed(3, 7 * 24)),
        (false, with_dkms, Recorded::new(), Local::default()),
    ] {
        let machine = kernel_with(module);
        let plan = machine.plan_settled(&rules, &mut recorded, &mut local.clone());
        if !waits {
            installs(&plan, "linux");
            continue;
        }
        let waits_for = "r8168".to_owned();
        assert_eq!(
            holds(&plan, "linux"),
            &HoldReason::NeedsModule { waits_for }
        );
        let picking = &plan.package("linux").unwrap().picking;
        assert!(
            picking.may_be_picked && picking.needs.is_empty(),
            "{picking:?}"
        );

        let mut picked = Local {
            picks: Some(vec![pick_from(&plan, "linux", "7.4-1")]),
            ..local
        };
        let plan = machine.plan_settled(&rules, &mut recorded, &mut picked);
        installs(&plan, "linux");
        assert_eq!(plan.foreign_installs().count(), 0);
    }
}

#[test]
fn a_module_an_installed_kernel_lacks_is_built_and_holds_no_kernel() {
    let rules = Rules::default();
    let machine = |kernel: &str, offered: &str| {
        let new = pkg("linux", offered).without_files().built(days_ago(60));
        Machine::new()
            .installed([pkg("linux", kernel).kernel(), network_module()])
            .repo("core", [new])
    };
    for (kernel, offered, in_aur, hours_ago, builds) in [
        ("7.3-1", "7.3-1", "8.055-1", 24, false),
        ("7.4-1", "7.4-1", "8.055-1", 24, true),
        ("7.4-1", "7.4-1", "8.055-1", 3, false),
        ("7.4-1", "7.4-1", "8.054-1", 24, false),
        ("7.4-1", "7.5-1", "8.055-1", 24, true),
        ("7.4-1", "7.5-1", "8.055-1", 3, false),
    ] {
        let mut recorded = Recorded::new().in_aur("r8168", in_aur, &[], &[]);
        let mut local = Local::default();
        let seen = failed_for(&format!("linux {offered}"), 1, hours_ago);
        local.maintainers.packages.insert("r8168".to_owned(), seen);

        let plan = machine(kernel, offered).plan_settled(&rules, &mut recorded, &mut local);

        let built: Vec<&str> = plan
            .foreign_installs()
            .map(|update| update.name.as_str())
            .collect();
        assert_eq!(
            built == ["r8168"],
            builds,
            "{offered}, {in_aur}, {hours_ago} hours"
        );
        if builds {
            let missing = Rebuild::MissingModule {
                package: "linux".to_owned(),
                version: offered.to_owned(),
            };
            assert_eq!(foreign(&plan, "r8168").update.rebuild, Some(missing));
        }
        if kernel != offered {
            installs(&plan, "linux");
        }
    }

    let plan = machine("7.4-1", "7.5-1").plan_with(&rules, &mut Recorded::new());
    installs(&plan, "linux");

    // The same build makes the tools. The next night's update tries it again,
    // though less than a day after the last one failed.
    let machine = machine("7.4-1", "7.4-1").installed([pkg("r8168-tools", "8.054-1")]);
    for (hours_ago, builds) in [(3, 0), (23, 2)] {
        let mut recorded = Recorded::new()
            .in_aur("r8168", "8.055-1", &[], &[])
            .in_aur("r8168-tools", "8.055-1", &[], &[])
            .based_on("r8168-tools", "r8168");
        let mut local = Local::default();
        let packages = &mut local.maintainers.packages;
        packages.insert("r8168".to_owned(), failed_for("linux 7.4-1", 1, hours_ago));

        let plan = machine.plan_settled(&rules, &mut recorded, &mut local);

        assert_eq!(plan.foreign_installs().count(), builds);
    }
}

/// libfoo 2 installed, with nothing offered, and `app` from the AUR still
/// linking libfoo 1: the state a rebuild that failed leaves.
/// Whatever it would be built for, and what would leave it broken waits too,
/// but for a kernel that a person picks.
#[test]
fn what_pacman_ignores_is_not_built() {
    let rules = Rules::default();
    let app = || pkg("app", "1.0-1").group("pinned");
    let linked = app().file("usr/bin/app", program_linking_libfoo());
    let new_library = HoldReason::NeededByHeld {
        waits_for: "app".to_owned(),
        dependency: "libfoo.so=1-64".to_owned(),
    };
    let new_python = HoldReason::NeededByHeld {
        waits_for: "app".to_owned(),
        dependency: "python=3.13".to_owned(),
    };
    let new_kernel = HoldReason::NeedsModule {
        waits_for: "app".to_owned(),
    };
    let for_python = app().file("usr/lib/python3.13/site-packages/app.py", Vec::new());
    let python = Machine::new()
        .installed([pkg("python", "3.13.5-1"), for_python])
        .repo("core", [pkg("python", "3.14.0-1")]);
    for (machine, in_aur, needs, waits) in [
        (
            Machine::new().installed([app()]),
            "1.1-1",
            &["helper"][..],
            None,
        ),
        (python, "1.0-1", &[], Some(("python", new_python))),
        (
            libfoo_drops_its_soname(linked),
            "1.0-1",
            &[],
            Some(("libfoo", new_library)),
        ),
        (
            kernel_with(app().module("7.3-1-linux")),
            "1.0-1",
            &[],
            Some(("linux", new_kernel)),
        ),
    ] {
        let recorded = || {
            Recorded::new()
                .in_aur("app", in_aur, needs, &[])
                .in_aur("helper", "1-1", &[], &[])
        };
        for machine in [
            machine.clone().ignoring("app"),
            machine.ignoring_group("pinned"),
        ] {
            let plan = machine.plan_with(&rules, &mut recorded());

            let of_app = plan.foreign().iter().all(|entry| {
                let reason = HoldReason::Ignored;
                entry.update.name == "app" && entry.status == Status::Hold { reason }
            });
            assert!(of_app, "{:?}", plan.foreign());
            let Some((package, reason)) = &waits else {
                assert_eq!(plan.foreign().len(), 1);
                continue;
            };
            assert_eq!(holds(&plan, package), reason);
            if *package == "linux" {
                let mut picked = Local {
                    picks: Some(vec![pick_from(&plan, "linux", "7.4-1")]),
                    ..Local::default()
                };
                let plan = machine.plan_settled(&rules, &mut recorded(), &mut picked);
                installs(&plan, "linux");
                assert_eq!(plan.foreign_installs().count(), 0);
            }
        }
    }
}

fn libfoo_gone_already() -> Machine {
    let app = pkg("app", "1.0-1").file("usr/bin/app", program_linking_libfoo());
    Machine::new()
        .installed([
            pkg("glibc", "2.42-1").file("usr/lib/libc.so.6", Vec::new()),
            pkg("libfoo", "2-1")
                .provides("libfoo.so=2-64")
                .file("usr/lib/libfoo.so.2", Vec::new()),
            app,
        ])
        .repo("core", [pkg("glibc", "2.42-1"), pkg("libfoo", "2-1")])
}

#[test]
fn a_package_linking_a_library_gone_already_is_built_again() {
    let mut recorded = Recorded::new().in_aur("app", "1.0-1", &["libfoo"], &[]);

    let plan = libfoo_gone_already().plan_with(&Rules::default(), &mut recorded);

    let app = foreign(&plan, "app");
    assert_eq!(app.status, Status::Install);
    assert_eq!(
        app.update.rebuild,
        Some(Rebuild::Unresolved {
            soname: "libfoo.so.1".to_owned()
        })
    );
}

#[test]
fn a_rebuild_that_did_not_cure_it_is_not_tried_again() {
    let mut recorded = Recorded::new().in_aur("app", "1.0-1", &["libfoo"], &[]);
    let mut local = Local::default();
    local.maintainers.packages.insert(
        "app".to_owned(),
        Seen {
            maintainer: Some(MAINTAINER.to_owned()),
            comaintainers: BTreeSet::new(),
            version: "1.0-1".to_owned(),
            rebuilt: Some("libfoo.so.1".to_owned()),
            failed: None,
            changed: None,
            probation: None,
            changed_hands: None,
            record_lost: None,
        },
    );

    let plan = libfoo_gone_already().plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert_eq!(plan.foreign(), []);
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("app was built again")),
        "{:?}",
        plan.warnings()
    );
}

#[test]
fn a_build_named_outside_its_directory_is_no_update() {
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &[], &[])
        .based_on("tool", "../victim");

    let plan = tool_machine().plan_with(&Rules::default(), &mut recorded);

    assert_eq!(plan.foreign(), []);
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("../victim")),
        "{:?}",
        plan.warnings()
    );
}

#[test]
fn a_package_whose_links_all_resolve_is_not_built_again() {
    let app = pkg("app", "1.0-1").file("usr/bin/app", program_linking_libfoo());
    let machine = Machine::new()
        .installed([
            pkg("glibc", "2.42-1").file("usr/lib/libc.so.6", Vec::new()),
            pkg("libfoo", "1-1").file("usr/lib/libfoo.so.1", Vec::new()),
            app,
        ])
        .repo("core", [pkg("glibc", "2.42-1"), pkg("libfoo", "1-1")]);
    let mut recorded = Recorded::new().in_aur("app", "1.0-1", &["libfoo"], &[]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(plan.foreign(), []);
}

#[test]
fn a_package_for_the_python_before_is_built_again() {
    let machine = Machine::new()
        .installed([
            pkg("python", "3.13.5-1"),
            pkg("python-thing", "1.0-1")
                .file("usr/lib/python3.13/site-packages/thing.py", Vec::new()),
        ])
        .repo("core", [pkg("python", "3.14.0-1")]);
    let mut recorded = Recorded::new().in_aur("python-thing", "1.0-1", &["python"], &[]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    installs(&plan, "python");
    let thing = foreign(&plan, "python-thing");
    assert_eq!(thing.status, Status::Install);
    assert_eq!(
        thing.update.rebuild,
        Some(Rebuild::Language {
            package: "python".to_owned(),
            from: "3.13".to_owned(),
            to: "3.14".to_owned(),
            left: false,
        })
    );
}

/// `tool` and `other` from the AUR installed, with updates there; `tool`'s
/// needs `helper`, which nothing installed provides, and `helper` needs
/// `codec`, both from the AUR.
fn needs_new() -> (Machine, Recorded) {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1"), pkg("other", "1-1")])
        .repo("core", [pkg("glibc", "2.42-1")]);
    let recorded = Recorded::new()
        .in_aur("tool", "2-1", &["helper>=1"], &[])
        .in_aur("other", "2-1", &[], &[])
        .in_aur("helper", "1-1", &["glibc"], &["codec"])
        .in_aur("codec", "1-1", &[], &[]);
    (machine, recorded)
}

/// Why a package new to the machine waits, for `need`, the only one that
/// meets it.
fn new_from_aur(need: Need) -> HoldReason {
    HoldReason::NewFromAur {
        need,
        alternatives: Vec::new(),
        qualifies: WAITED,
    }
}

fn approved_new(name: &str, version: &str, need: Need) -> Held {
    Held {
        name: name.to_owned(),
        version: version.to_owned(),
        reason: new_from_aur(need),
    }
}

#[test]
fn what_an_update_needs_new_from_the_aur_waits_and_the_rest_installs() {
    let (machine, mut recorded) = needs_new();

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    let helper = foreign(&plan, "helper");
    assert_eq!(
        helper.update.change,
        ForeignChange::Dependency(need("helper>=1", "tool"))
    );
    let reason = waits(&plan, "helper");
    assert_eq!(*reason, new_from_aur(need("helper>=1", "tool")));
    assert_eq!(
        reason.to_string(),
        "A dependency of tool. To be installed automatically with the next update."
    );
    assert_eq!(
        *waits(&plan, "codec"),
        new_from_aur(need("codec", "helper")),
        "and in turn what it needs"
    );
    assert!(matches!(
        waits(&plan, "tool"),
        HoldReason::DependsOnHeld { waits_for, .. } if waits_for == "helper"
    ));
    assert_eq!(*status(&plan, "other"), Status::Install);
    assert_eq!(
        plan.set_aside()
            .iter()
            .map(|held| held.name.as_str())
            .collect::<Vec<_>>(),
        ["codec", "helper"],
        "only what needs a person is set aside"
    );
}

#[test]
fn approved_new_packages_install_with_what_needs_them() {
    let (machine, mut recorded) = needs_new();
    let mut local = Local {
        approved: vec![
            approved_new("helper", "1-1", need("helper>=1", "tool")),
            approved_new("codec", "1-1", need("codec", "helper")),
        ],
        ..Local::default()
    };

    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    for name in ["tool", "other", "helper", "codec"] {
        assert_eq!(*status(&plan, name), Status::Install, "{name}: {plan:#?}");
    }
    assert_eq!(plan.set_aside(), []);
}

#[test]
fn new_packages_install_by_themselves_once_they_have_waited() {
    let (machine, mut recorded) = needs_new();
    let mut local = Local::default();
    let rules = Rules::default();
    machine.plan_settled(&rules, &mut recorded, &mut local);

    let plan = machine.plan_at(&rules, &mut recorded, &mut local, WAITED);

    for name in ["tool", "other", "helper", "codec"] {
        assert_eq!(*status(&plan, name), Status::Install, "{name}: {plan:#?}");
    }
}

#[test]
fn a_new_package_changing_hands_while_it_waits_starts_afresh() {
    let (machine, mut recorded) = needs_new();
    let mut local = Local::default();
    let rules = Rules::default();
    machine.plan_settled(&rules, &mut recorded, &mut local);
    let mut adopted = recorded.maintained_by("helper", Some("newcomer"));

    let plan = machine.plan_at(&rules, &mut adopted, &mut local, WAITED);

    assert!(matches!(
        waits(&plan, "helper"),
        HoldReason::NewFromAur { qualifies, .. } if *qualifies == WAITED + 14 * 86_400
    ));
    assert!(local.maintainers.new["helper"].changed_hands);
    assert!(matches!(
        waits(&plan, "codec"),
        HoldReason::NeededByHeld { waits_for, .. } if waits_for == "helper"
    ));
}

#[test]
fn a_new_package_no_update_needs_any_more_is_forgotten() {
    let (machine, mut recorded) = needs_new();
    let mut local = Local::default();
    machine.plan_settled(&Rules::default(), &mut recorded, &mut local);
    let mut not_needed =
        Recorded::new()
            .in_aur("tool", "2-1", &[], &[])
            .in_aur("other", "2-1", &[], &[]);

    machine.plan_settled(&Rules::default(), &mut not_needed, &mut local);

    assert!(
        local.maintainers.new.is_empty(),
        "{:?}",
        local.maintainers.new
    );
}

#[test]
fn an_approval_of_another_version_is_asked_again() {
    let (machine, mut recorded) = needs_new();
    let mut local = Local {
        approved: vec![approved_new("helper", "0.9-1", need("helper>=1", "tool"))],
        ..Local::default()
    };

    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert!(matches!(
        waits(&plan, "helper"),
        HoldReason::NewFromAur { .. }
    ));
}

#[test]
fn what_the_aur_has_only_in_another_version_is_not_added() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["helper>=2"], &[])
        .in_aur("helper", "1-1", &[], &[]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert!(
        plan.foreign()
            .iter()
            .all(|entry| entry.update.name != "helper")
    );
    assert_eq!(
        *waits(&plan, "tool"),
        HoldReason::MissingDependency(need("helper>=2", "tool"))
    );
}

#[test]
fn what_a_repository_has_is_not_taken_from_the_aur() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("extra", [pkg("helper", "1-1")]);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["helper"], &[])
        .in_aur("helper", "9-1", &[], &[]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert!(
        plan.foreign()
            .iter()
            .all(|entry| entry.update.name != "helper")
    );
    assert_eq!(
        installs(&plan, "helper").change,
        Change::Dependency(need("helper", "tool"))
    );
}

#[test]
fn a_need_every_update_has_of_a_package_is_checked() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1"), pkg("other", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["helper>=1"], &[])
        .in_aur("other", "2-1", &["helper>=3"], &[])
        .in_aur("helper", "2-1", &[], &[]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert!(
        plan.foreign()
            .iter()
            .all(|entry| entry.update.name != "helper"),
        "{plan:#?}"
    );
}

#[test]
fn a_name_one_aur_package_provides_takes_that_package() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["libtinfo5"], &[])
        .in_aur("ncurses5-compat-libs", "6.5-1", &[], &[])
        .providing("ncurses5-compat-libs", "libtinfo5=6.5");

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    let provider = foreign(&plan, "ncurses5-compat-libs");
    assert_eq!(
        provider.update.change,
        ForeignChange::Dependency(need("libtinfo5", "tool"))
    );
    assert_eq!(
        *waits(&plan, "ncurses5-compat-libs"),
        new_from_aur(need("libtinfo5", "tool")),
        "as one named directly"
    );
    assert!(matches!(
        waits(&plan, "tool"),
        HoldReason::DependsOnHeld { waits_for, .. } if waits_for == "ncurses5-compat-libs"
    ));
}

#[test]
fn of_several_aur_packages_providing_a_name_the_first_by_name_is_offered() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["libpamac"], &[])
        .in_aur("libpamac-nosnap", "11.7-1", &[], &[])
        .providing("libpamac-nosnap", "libpamac=11.7")
        .in_aur("libpamac-full", "11.7-1", &[], &[])
        .providing("libpamac-full", "libpamac=11.7");

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    let reason = waits(&plan, "libpamac-full");
    assert_eq!(
        *reason,
        HoldReason::NewFromAur {
            need: need("libpamac", "tool"),
            alternatives: vec!["libpamac-nosnap".to_owned()],
            qualifies: WAITED,
        }
    );
    assert_eq!(
        reason.to_string(),
        "A dependency of tool (libpamac-nosnap would also work). To be installed automatically \
         with the next update."
    );
    assert!(
        plan.foreign()
            .iter()
            .all(|entry| entry.update.name != "libpamac-nosnap")
    );
    assert!(matches!(
        waits(&plan, "tool"),
        HoldReason::DependsOnHeld { waits_for, .. } if waits_for == "libpamac-full"
    ));
}

#[test]
fn of_several_providers_the_most_voted_for_is_offered_whatever_its_name() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["libpamac"], &[])
        .in_aur("aaa-libpamac", "11.7-1", &[], &[])
        .providing("aaa-libpamac", "libpamac=11.7")
        .voted_for("aaa-libpamac", 1)
        .in_aur("libpamac-full", "11.7-1", &[], &[])
        .providing("libpamac-full", "libpamac=11.7")
        .voted_for("libpamac-full", 80);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        *waits(&plan, "libpamac-full"),
        HoldReason::NewFromAur {
            need: need("libpamac", "tool"),
            alternatives: vec!["aaa-libpamac".to_owned()],
            qualifies: WAITED,
        }
    );
    assert!(
        plan.foreign()
            .iter()
            .all(|entry| entry.update.name != "aaa-libpamac")
    );
}

#[test]
fn the_aur_failing_partway_holds_what_needed_it_and_says_why() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["helper"], &[])
        .in_aur("helper", "1-1", &[], &[])
        .aur_answers_only(1);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        *waits(&plan, "tool"),
        HoldReason::AurUnread {
            dependency: "helper".to_owned()
        }
    );
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.starts_with("the AUR could not be read")),
        "{:?}",
        plan.warnings()
    );
}

#[test]
fn a_chain_of_new_packages_is_followed_only_so_far() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new().in_aur("tool", "2-1", &["link-0"], &[]);
    for link in 0..12 {
        let next = format!("link-{}", link + 1);
        recorded = recorded.in_aur(&format!("link-{link}"), "1-1", &[&next], &[]);
    }

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert!(
        plan.foreign()
            .iter()
            .any(|entry| entry.update.name == "link-9")
    );
    assert!(
        plan.foreign()
            .iter()
            .all(|entry| entry.update.name != "link-10")
    );
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("a chain of more than 10")),
        "{:?}",
        plan.warnings()
    );
}

#[test]
fn no_more_than_fifty_new_packages_are_taken() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", []);
    let names: Vec<String> = (0..51).map(|index| format!("part-{index:02}")).collect();
    let depends: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut recorded = Recorded::new().in_aur("tool", "2-1", &depends, &[]);
    for name in &names {
        recorded = recorded.in_aur(name, "1-1", &[], &[]);
    }

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(
        plan.foreign()
            .iter()
            .filter(|entry| entry.update.name.starts_with("part-"))
            .count(),
        50
    );
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("more than 50 packages")),
        "{:?}",
        plan.warnings()
    );
}

#[test]
fn updates_from_the_aur_needing_each_other_both_install() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1"), pkg("helper", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["helper>=2"], &[])
        .in_aur("helper", "2-1", &[], &[]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    assert_eq!(*status(&plan, "tool"), Status::Install, "{plan:#?}");
    assert_eq!(*status(&plan, "helper"), Status::Install);
}

// --- Who maintains it.

fn held<'p>(plan: &'p Plan, name: &str) -> Option<&'p HoldReason> {
    match status(plan, name) {
        Status::Hold { reason } => Some(reason),
        Status::Install => None,
    }
}

fn waits<'p>(plan: &'p Plan, name: &str) -> &'p HoldReason {
    held(plan, name).unwrap_or_else(|| panic!("{name} should wait, but installs"))
}

fn tool_machine() -> Machine {
    Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", [])
}

fn tool_update() -> Recorded {
    Recorded::new().in_aur("tool", "2-1", &[], &[])
}

/// A record of `tool` maintained by `maintainer` with `version` installed.
fn seen(maintainer: Option<&str>, version: &str) -> Local {
    let mut local = Local::default();
    local.maintainers.packages.insert(
        "tool".to_owned(),
        Seen {
            maintainer: maintainer.map(str::to_owned),
            comaintainers: BTreeSet::new(),
            version: version.to_owned(),
            rebuilt: None,
            failed: None,
            changed: None,
            probation: None,
            changed_hands: None,
            record_lost: None,
        },
    );
    local
}

#[test]
fn a_package_first_seen_is_recorded_with_its_maintainer_and_updates() {
    let mut local = Local::default();

    let plan = tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);

    assert_eq!(*status(&plan, "tool"), Status::Install);
    assert_eq!(
        foreign(&plan, "tool").update.maintainer.as_deref(),
        Some(MAINTAINER)
    );
    assert_eq!(
        local.maintainers.packages,
        on_probation(CREATED).maintainers.packages,
        "a package first seen may be one whose record was deleted"
    );
}

#[test]
fn a_package_first_seen_is_on_probation_so_a_build_pushed_lately_waits() {
    let pushed = CREATED - 86_400;
    let mut update = tool_update().pushed("tool", pushed);

    let plan = tool_machine().plan_settled(&Rules::default(), &mut update, &mut Local::default());

    assert_eq!(
        *waits(&plan, "tool"),
        HoldReason::OnProbation {
            since: CREATED,
            changed_hands: Some(false),
            qualifies: pushed + 14 * 86_400,
        }
    );
}

#[test]
fn a_record_that_cannot_be_read_makes_each_package_wait_afresh() {
    let mut local = Local::default();
    local.maintainers.lost = true;
    let rules = Rules::default();

    let plan = tool_machine().plan_settled(&rules, &mut tool_update(), &mut local);
    let waited = tool_machine().plan_at(&rules, &mut tool_update(), &mut local, WAITED);

    assert_eq!(
        *waits(&plan, "tool"),
        HoldReason::RecordLost { qualifies: WAITED }
    );
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("could not be read")),
        "{:?}",
        plan.warnings()
    );
    assert!(
        !local.maintainers.lost,
        "the record kept after is whole again"
    );
    assert_eq!(
        local.maintainers.packages["tool"].record_lost,
        Some(CREATED)
    );
    assert_eq!(local.maintainers.packages["tool"].probation, Some(CREATED));
    assert_eq!(*status(&waited, "tool"), Status::Install);
}

#[test]
fn a_wait_said_to_start_later_starts_now() {
    let mut local = seen(Some("before"), "1-1");
    local.maintainers.packages.get_mut("tool").unwrap().changed = Some(Waiting {
        maintainer: Some(MAINTAINER.to_owned()),
        comaintainers: BTreeSet::new(),
        since: CREATED + 365 * 86_400,
        changed_hands: false,
    });
    let pushed = CREATED - 86_400;
    let mut update = tool_update().pushed("tool", pushed);

    let changed = tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);
    let probation = tool_machine().plan_settled(
        &Rules::default(),
        &mut update,
        &mut on_probation(CREATED + 365 * 86_400),
    );

    assert!(matches!(
        waits(&changed, "tool"),
        HoldReason::MaintainerChanged {
            qualifies: WAITED,
            ..
        }
    ));
    assert_eq!(
        *waits(&probation, "tool"),
        HoldReason::OnProbation {
            since: CREATED,
            changed_hands: Some(false),
            qualifies: pushed + 14 * 86_400,
        }
    );
}

#[test]
fn skip_wait_leaves_the_aur_s_wait_alone() {
    let mut local = seen(Some("before"), "1-1");

    let plan = tool_machine().plan_settled(
        &Rules::default().without_time_waits(),
        &mut tool_update(),
        &mut local,
    );

    assert!(matches!(
        waits(&plan, "tool"),
        HoldReason::MaintainerChanged {
            qualifies: WAITED,
            ..
        }
    ));
}

#[test]
fn a_new_maintainer_since_the_version_installed_holds_the_update() {
    let mut local = seen(Some("before"), "1-1");

    let plan = tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);

    let reason = waits(&plan, "tool");
    assert_eq!(
        *reason,
        HoldReason::MaintainerChanged {
            from: Some("before".to_owned()),
            to: MAINTAINER.to_owned(),
            active_since: None,
            qualifies: WAITED,
        }
    );
    assert_eq!(
        reason.to_string(),
        "Its maintainer has changed from before to maintainer, which is a recurring malware \
             risk factor. It has been validated, and installs automatically with the next update."
    );
    assert_eq!(
        local.maintainers.packages["tool"].maintainer.as_deref(),
        Some("before"),
        "the change is not taken as seen"
    );
}

#[test]
fn a_maintainer_change_installs_by_itself_once_it_has_waited() {
    let mut local = seen(Some("before"), "1-1");
    let rules = Rules::default();
    tool_machine().plan_settled(&rules, &mut tool_update(), &mut local);

    let a_day_short =
        tool_machine().plan_at(&rules, &mut tool_update(), &mut local, WAITED - 86_400);
    let waited = tool_machine().plan_at(&rules, &mut tool_update(), &mut local, WAITED);

    assert!(matches!(
        waits(&a_day_short, "tool"),
        HoldReason::MaintainerChanged {
            qualifies: WAITED,
            ..
        }
    ));
    assert_eq!(*status(&waited, "tool"), Status::Install);
}

#[test]
fn changing_hands_again_starts_the_wait_afresh() {
    let mut local = seen(Some("before"), "1-1");
    let rules = Rules::default();
    tool_machine().plan_settled(&rules, &mut tool_update(), &mut local);
    let mut again = tool_update().maintained_by("tool", Some("someone-else"));

    let plan = tool_machine().plan_at(&rules, &mut again, &mut local, WAITED);

    assert_eq!(
        *waits(&plan, "tool"),
        HoldReason::MaintainerChanged {
            from: Some("before".to_owned()),
            to: "someone-else".to_owned(),
            active_since: None,
            qualifies: WAITED + 14 * 86_400,
        }
    );
}

#[test]
fn a_package_deleted_while_it_waits_never_installs() {
    let mut local = seen(Some("before"), "1-1");
    let rules = Rules::default();
    tool_machine().plan_settled(&rules, &mut tool_update(), &mut local);
    let mut deleted = tool_update().deleted_from_aur("tool");

    let plan = tool_machine().plan_at(&rules, &mut deleted, &mut local, WAITED);

    assert_eq!(plan.foreign(), []);
}

#[test]
fn a_package_flagged_once_it_has_waited_waits_until_the_flag_is_cleared() {
    let mut local = seen(Some("before"), "1-1");
    let rules = Rules::default();
    tool_machine().plan_settled(&rules, &mut tool_update(), &mut local);
    let flagged_at = CREATED + 86_400;
    let mut flagged = tool_update().flagged("tool", flagged_at);

    let plan = tool_machine().plan_at(&rules, &mut flagged, &mut local, WAITED);
    let cleared = tool_machine().plan_at(&rules, &mut tool_update(), &mut local, WAITED);

    let reason = waits(&plan, "tool");
    assert_eq!(*reason, HoldReason::Flagged { since: flagged_at });
    assert_eq!(
        reason.to_string(),
        "It is new here or its maintainer changed recently, and users have flagged it. Both are \
         recurring malware risk factors. Held until the flag is cleared."
    );
    assert_eq!(*status(&cleared, "tool"), Status::Install);
}

#[test]
fn a_flag_holds_nothing_that_did_not_change_hands() {
    let mut local = seen(Some(MAINTAINER), "1-1");
    let mut flagged = tool_update().flagged("tool", CREATED);

    let plan = tool_machine().plan_settled(&Rules::default(), &mut flagged, &mut local);

    assert_eq!(*status(&plan, "tool"), Status::Install);
}

#[test]
fn an_administrator_sets_how_long_a_change_waits() {
    let mut local = seen(Some("before"), "1-1");
    let dir = tempfile::tempdir().unwrap();
    let overrides = dir.path().join("saferupdate.conf");
    std::fs::write(&overrides, "[aur]\nwait_days = 3\n").unwrap();
    let rules = Rules::with_overrides(&overrides).unwrap();

    let plan = tool_machine().plan_settled(&rules, &mut tool_update(), &mut local);

    assert!(matches!(
        waits(&plan, "tool"),
        HoldReason::MaintainerChanged { qualifies, .. } if *qualifies == CREATED + 3 * 86_400
    ));
}

#[test]
fn a_build_pushed_partway_through_the_wait_waits_from_when_it_was_pushed() {
    let mut local = seen(Some("before"), "1-1");
    let rules = Rules::default();
    tool_machine().plan_settled(&rules, &mut tool_update(), &mut local);
    let pushed = CREATED + 13 * 86_400;
    let mut payload = tool_update().pushed("tool", pushed);

    let plan = tool_machine().plan_at(&rules, &mut payload, &mut local, WAITED);

    assert!(matches!(
        waits(&plan, "tool"),
        HoldReason::MaintainerChanged { qualifies, .. } if *qualifies == pushed + 14 * 86_400
    ));
}

/// A record of `tool` with 1-1 installed, maintained by [`MAINTAINER`],
/// on probation since `since`.
fn on_probation(since: i64) -> Local {
    let mut local = seen(Some(MAINTAINER), "1-1");
    let seen = local.maintainers.packages.get_mut("tool").unwrap();
    seen.probation = Some(since);
    seen.changed_hands = Some(false);
    local
}

#[test]
fn on_probation_each_new_build_waits_from_when_it_was_pushed() {
    let since = CREATED - 30 * 86_400;
    let pushed = CREATED - 86_400;
    let mut sleeper = tool_update().pushed("tool", pushed);

    let plan =
        tool_machine().plan_settled(&Rules::default(), &mut sleeper, &mut on_probation(since));

    let reason = waits(&plan, "tool");
    assert_eq!(
        *reason,
        HoldReason::OnProbation {
            since,
            changed_hands: Some(false),
            qualifies: pushed + 14 * 86_400,
        }
    );
}

/// What its maintainer did before counts for a package first seen lately, and
/// for none that changed hands.
#[test]
fn a_maintainer_s_own_history_ends_only_the_probation_of_a_package_first_seen() {
    let days_alone = |days: i64| Upkeep {
        alone_since: Some(CREATED - days * 86_400),
        first: Some(CREATED - days * 86_400),
    };
    let first_seen = || on_probation(CREATED - 86_400);
    let but = |change: fn(&mut Seen)| {
        let mut local = first_seen();
        change(local.maintainers.packages.get_mut("tool").unwrap());
        local
    };
    let helped = |seen: &mut Seen| seen.comaintainers = BTreeSet::from(["helper".to_owned()]);
    let taken_over = but(|seen| seen.changed_hands = Some(true));
    // Installed by hand while it waited as it had changed hands.
    let installed_since = but(|seen| {
        seen.maintainer = Some("before".to_owned());
        seen.version = "0-1".to_owned();
    });
    let installed_since_they_left = but(|seen| {
        seen.comaintainers = BTreeSet::from(["helper".to_owned()]);
        seen.version = "0-1".to_owned();
    });
    let handed_back = but(|seen| {
        seen.changed = Some(Waiting {
            maintainer: Some("someone-else".to_owned()),
            comaintainers: BTreeSet::new(),
            since: CREATED - 86_400,
            changed_hands: false,
        });
    });
    let update = || tool_update().pushed("tool", CREATED - 3_600);
    let cases = [
        ("90 days", first_seen(), days_alone(90), update(), true),
        (
            "out already when first seen",
            first_seen(),
            days_alone(900),
            tool_update().pushed("tool", CREATED - 86_400),
            false,
        ),
        (
            "a co-maintainer left",
            but(helped),
            days_alone(900),
            update(),
            false,
        ),
        (
            "installed since they left",
            installed_since_they_left,
            days_alone(900),
            update(),
            false,
        ),
        ("89 days", first_seen(), days_alone(89), update(), false),
        ("unknown", first_seen(), Upkeep::default(), update(), false),
        (
            "others may push",
            but(helped),
            days_alone(900),
            update().comaintained_by("tool", &["helper"]),
            false,
        ),
        ("taken over", taken_over, days_alone(900), update(), false),
        (
            "installed since",
            installed_since,
            days_alone(900),
            update(),
            false,
        ),
        ("handed back", handed_back, days_alone(900), update(), false),
        (
            "changes hands",
            seen(Some("before"), "1-1"),
            days_alone(900),
            update(),
            false,
        ),
    ];
    for (case, mut local, upkeep, recorded, installs) in cases {
        let plan = tool_machine().plan_settled(
            &Rules::default(),
            &mut recorded.kept_up(upkeep),
            &mut local,
        );

        let status = status(&plan, "tool");
        assert_eq!(*status == Status::Install, installs, "{case}: {status:?}");
    }
}

#[test]
fn on_probation_a_build_that_has_waited_installs() {
    let mut waited = tool_update().pushed("tool", CREATED - 20 * 86_400);

    let plan = tool_machine().plan_settled(
        &Rules::default(),
        &mut waited,
        &mut on_probation(CREATED - 30 * 86_400),
    );

    assert_eq!(*status(&plan, "tool"), Status::Install);
}

#[test]
fn once_probation_is_over_a_new_build_installs_at_once() {
    let mut fresh = tool_update().pushed("tool", CREATED);

    let plan = tool_machine().plan_settled(
        &Rules::default(),
        &mut fresh,
        &mut on_probation(CREATED - 90 * 86_400),
    );

    assert_eq!(*status(&plan, "tool"), Status::Install);
}

#[test]
fn an_approved_maintainer_change_installs() {
    let mut local = seen(Some("before"), "1-1");
    local.approved = vec![Held {
        name: "tool".to_owned(),
        version: "2-1".to_owned(),
        reason: HoldReason::MaintainerChanged {
            from: Some("before".to_owned()),
            to: MAINTAINER.to_owned(),
            active_since: None,
            qualifies: WAITED,
        },
    }];

    let plan = tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);

    assert_eq!(*status(&plan, "tool"), Status::Install);
}

#[test]
fn an_orphaned_package_holds_its_update() {
    let mut recorded = tool_update().maintained_by("tool", None);

    let plan = tool_machine().plan_settled(&Rules::default(), &mut recorded, &mut Local::default());

    assert_eq!(
        *waits(&plan, "tool"),
        HoldReason::Orphaned { qualifies: WAITED }
    );
}

#[test]
fn an_orphaned_package_adopted_since_holds_its_update() {
    let mut local = seen(None, "1-1");

    let plan = tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);

    assert_eq!(
        *waits(&plan, "tool"),
        HoldReason::MaintainerChanged {
            from: None,
            to: MAINTAINER.to_owned(),
            active_since: None,
            qualifies: WAITED,
        }
    );
}

/// Someone updated it by hand since.
#[test]
fn a_version_installed_since_the_record_takes_the_maintainer_now() {
    let mut local = seen(Some("before"), "0.9-1");

    let plan = tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);

    assert_eq!(*status(&plan, "tool"), Status::Install);
    assert_eq!(
        local.maintainers.packages,
        seen(Some(MAINTAINER), "1-1").maintainers.packages
    );
}

#[test]
fn what_a_held_build_needs_is_not_added() {
    let reason = HoldReason::MaintainerChanged {
        from: Some("before".to_owned()),
        to: MAINTAINER.to_owned(),
        active_since: None,
        qualifies: WAITED,
    };
    for (what, is_approved, other_needs, adds) in [
        ("it waits", false, &[][..], false),
        ("another that installs needs it", false, &["helper"], true),
        ("a person approves", true, &[], true),
    ] {
        let machine = Machine::new()
            .installed([pkg("tool", "1-1"), pkg("other", "1-1")])
            .repo("extra", [pkg("rust", "1:1.92.0-1").provides("cargo")]);
        let mut recorded = Recorded::new()
            .in_aur("tool", "2-1", &["helper"], &[])
            .in_aur("other", "2-1", other_needs, &[])
            .in_aur("helper", "1-1", &[], &["cargo"]);
        let mut local = seen(Some("before"), "1-1");
        let waiting = Waiting::of(&recorded.aur.packages[2], None, 0);
        local.maintainers.new.insert("helper".to_owned(), waiting);
        if is_approved {
            local.approved = vec![Held {
                name: "tool".to_owned(),
                version: "2-1".to_owned(),
                reason: reason.clone(),
            }];
        }

        let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

        assert_eq!(*status(&plan, "other"), Status::Install, "{what}");
        let tool = (!is_approved).then_some(&reason);
        assert_eq!(held(&plan, "tool"), tool, "{what}");
        let waits_with_it = HoldReason::NeededByHeld {
            waits_for: "tool".to_owned(),
            dependency: "helper".to_owned(),
        };
        let helper = (!adds).then_some(&waits_with_it);
        assert_eq!(held(&plan, "helper"), helper, "{what}");
        assert_eq!(plan.package("rust").is_some(), adds, "{what}");
    }
}

#[test]
fn a_new_co_maintainer_holds_the_update() {
    let mut local = seen(Some(MAINTAINER), "1-1");
    let mut recorded = tool_update().comaintained_by("tool", &["helper", "newcomer"]);
    local
        .maintainers
        .packages
        .get_mut("tool")
        .unwrap()
        .comaintainers
        .insert("helper".to_owned());

    let plan = tool_machine().plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert_eq!(
        *waits(&plan, "tool"),
        HoldReason::CoMaintainersAdded {
            names: vec!["newcomer".to_owned()],
            qualifies: WAITED,
        }
    );
}

#[test]
fn a_co_maintainer_leaving_holds_nothing() {
    let mut local = seen(Some(MAINTAINER), "1-1");
    local
        .maintainers
        .packages
        .get_mut("tool")
        .unwrap()
        .comaintainers
        .insert("helper".to_owned());

    let plan = tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);

    assert_eq!(*status(&plan, "tool"), Status::Install);
}

#[test]
fn a_package_no_longer_installed_leaves_the_record() {
    let mut local = seen(Some(MAINTAINER), "1-1");
    local.maintainers.packages.insert(
        "removed".to_owned(),
        Seen {
            maintainer: Some(MAINTAINER.to_owned()),
            comaintainers: BTreeSet::new(),
            version: "1-1".to_owned(),
            rebuilt: None,
            failed: None,
            changed: None,
            probation: None,
            changed_hands: None,
            record_lost: None,
        },
    );

    tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);

    assert_eq!(
        local.maintainers.packages.keys().collect::<Vec<_>>(),
        ["tool"]
    );
}
