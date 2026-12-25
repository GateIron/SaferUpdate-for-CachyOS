// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Updates to packages no repository has, from the AUR, on small made-up
//! machines through the real libalpm, with recorded answers from the AUR:
//! what installs, what waits, and what is built again for a library that
//! drops a soname.

mod support;

use saferupdate_core::plan::{Built, Change, HoldReason, Missing, Need, Plan, Rebuild, Status};
use saferupdate_core::planner::Local;
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::Seen;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use support::{MAINTAINER, Machine, Recorded, days_ago, foreign, holds, installs, pkg};

const AUR_INFO: &str = include_str!("fixtures/aur-info.json");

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
    assert_eq!(paru.update.from, "2.1.0-1");
    assert_eq!(paru.update.built, Built::Here);
    let paru_bin = foreign(&plan, "paru-bin");
    assert_eq!(paru_bin.status, Status::Install);
    assert_eq!(paru_bin.update.built, Built::Prebuilt);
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

/// A program linking `libfoo.so.1`, built with the machine's compiler.
fn program_linking_libfoo() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let cc = |args: &[&str]| {
        let status = Command::new("cc")
            .args(args)
            .current_dir(dir.path())
            .status()
            .expect("a C compiler");
        assert!(status.success(), "cc {args:?}");
    };
    std::fs::write(dir.path().join("foo.c"), "int foo(void) { return 1; }\n").unwrap();
    std::fs::write(
        dir.path().join("app.c"),
        "int foo(void);\nint main(void) { return foo(); }\n",
    )
    .unwrap();
    cc(&[
        "-shared",
        "-fPIC",
        "-Wl,-soname,libfoo.so.1",
        "-o",
        "libfoo.so.1",
        "foo.c",
    ]);
    cc(&["-o", "app", "app.c", "./libfoo.so.1"]);
    std::fs::read(Path::new(dir.path()).join("app")).unwrap()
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
fn a_package_declaring_a_dropped_soname_the_aur_lacks_holds_the_library() {
    let app = pkg("app", "1.0-1").depends("libfoo.so=1-64");

    let plan = libfoo_drops_its_soname(app).plan_with(&Rules::default(), &mut Recorded::new());

    assert!(matches!(
        holds(&plan, "libfoo"),
        HoldReason::MissingDependency(need) if need.needed_by == "app"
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
    // With the library waiting, nothing is built again.
    assert_eq!(plan.foreign(), []);
}

#[test]
fn a_package_linking_a_dropped_soname_the_aur_lacks_is_a_warning() {
    let app = pkg("app", "1.0-1").file("usr/bin/app", program_linking_libfoo());

    let plan = libfoo_drops_its_soname(app).plan_with(&Rules::default(), &mut Recorded::new());

    installs(&plan, "libfoo");
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("app needs libfoo.so=1-64")),
        "{:?}",
        plan.warnings()
    );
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

/// libfoo 2 installed, with nothing offered, and `app` from the AUR still
/// linking libfoo 1: the state a rebuild that failed leaves.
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
        })
    );
}

#[test]
fn an_update_needing_a_package_the_aur_has_and_nothing_installed_waits() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("core", []);
    let mut recorded = Recorded::new()
        .in_aur("tool", "2-1", &["helper"], &[])
        .in_aur("helper", "1-1", &[], &[]);

    let plan = machine.plan_with(&Rules::default(), &mut recorded);

    let reason = waits(&plan, "tool");
    assert_eq!(
        *reason,
        HoldReason::NeedsFromAur {
            dependency: "helper".to_owned()
        }
    );
    assert_eq!(
        reason.to_string(),
        "needs helper from the AUR, which is not installed: install it by hand"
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

/// Why the foreign update `name` waits.
fn waits<'p>(plan: &'p Plan, name: &str) -> &'p HoldReason {
    match status(plan, name) {
        Status::Hold { reason } => reason,
        Status::Install => panic!("{name} should wait, but installs"),
    }
}

/// `tool` 1-1 from the AUR installed, with 2-1 there.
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
        seen(Some(MAINTAINER), "1-1").maintainers.packages
    );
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
        }
    );
    assert_eq!(
        reason.to_string(),
        "maintainer changed from before to maintainer: review it, then accept the change or update it by hand"
    );
    assert_eq!(
        local.maintainers.packages["tool"].maintainer.as_deref(),
        Some("before"),
        "the change is not taken as seen"
    );
}

#[test]
fn an_orphaned_package_holds_its_update() {
    let mut recorded = tool_update().maintained_by("tool", None);

    let plan = tool_machine().plan_settled(&Rules::default(), &mut recorded, &mut Local::default());

    assert_eq!(*waits(&plan, "tool"), HoldReason::Orphaned);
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
        }
    );
}

/// The person reviewed it and updated it by hand, as the hold asked.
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
    let mut local = seen(Some("before"), "1-1");
    let machine = Machine::new()
        .installed([pkg("tool", "1-1")])
        .repo("extra", [pkg("rust", "1:1.92.0-1").provides("cargo")]);
    let mut recorded = Recorded::new().in_aur("tool", "2-1", &[], &["cargo"]);

    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut local);

    assert!(matches!(
        waits(&plan, "tool"),
        HoldReason::MaintainerChanged { .. }
    ));
    assert!(plan.package("rust").is_none(), "{plan:#?}");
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
            names: vec!["newcomer".to_owned()]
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
        },
    );

    tool_machine().plan_settled(&Rules::default(), &mut tool_update(), &mut local);

    assert_eq!(
        local.maintainers.packages.keys().collect::<Vec<_>>(),
        ["tool"]
    );
}
