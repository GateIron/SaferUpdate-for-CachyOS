// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What happens to an installed package in the way of an upgrade, on small
//! made-up machines, through the real libalpm: when it goes, when a person
//! is asked first, and when it stays.

mod support;

use saferupdate_core::conflicts::{FileConflict, FileConflicts};
use saferupdate_core::plan::{
    ConflictChoice, HoldReason, InTheWay, KeptFor, Need, Plan, Removal, Status, WouldRemove,
};
use saferupdate_core::planner::{ChosenRemoval, Local};
use saferupdate_core::rules::Rules;
use std::collections::{BTreeMap, BTreeSet};
use support::shown::{chosen_from, pick_from};
use support::{Machine, Pkg, Recorded, days_ago, foreign, holds, installs, names, pkg};

/// A codec installed as a dependency of a player whose new build needs
/// another, which conflicts with it.
fn leftover() -> Pkg {
    pkg("codec", "1-1").pulled_in()
}

/// The machine with `codec` installed and offered at the same version, on
/// which the player's upgrade brings in `codec-ng`.
fn player_changes_codec(codec: Pkg) -> Machine {
    Machine::new()
        .installed([pkg("player", "1-1").depends("codec"), codec])
        .repo(
            "extra",
            [
                pkg("player", "2-1").depends("codec-ng"),
                pkg("codec-ng", "1-1").conflicts("codec"),
                pkg("codec", "1-1"),
            ],
        )
}

fn in_the_way(removes: &[(&str, Option<KeptFor>)]) -> HoldReason {
    let removes = removes
        .iter()
        .map(|(name, kept_for)| WouldRemove {
            name: (*name).to_owned(),
            kept_for: kept_for.clone(),
        })
        .collect();
    HoldReason::InTheWay { removes }
}

fn conflict(name: &str, version: &str, with: &str) -> Removal {
    Removal {
        name: name.to_owned(),
        version: version.to_owned(),
        because: InTheWay::Conflict {
            with: with.to_owned(),
        },
    }
}

/// The player waits for a person to approve removing the codec, which is of
/// use for `kept_for`.
fn asks_first(plan: &Plan, kept_for: KeptFor) {
    assert_eq!(
        holds(plan, "player"),
        &in_the_way(&[("codec", Some(kept_for))])
    );
    assert_eq!(plan.removals(), []);
    let offered: Vec<String> = plan.set_aside().into_iter().map(|held| held.name).collect();
    assert_eq!(offered, ["player"]);
}

/// No one is asked: the codec is needed.
fn stays(plan: &Plan) {
    assert!(
        matches!(holds(plan, "player"), HoldReason::Conflict { with, .. } if with == "codec"),
        "{:?}",
        holds(plan, "player")
    );
    assert_eq!(plan.removals(), []);
    assert_eq!(plan.set_aside(), []);
}

#[test]
fn a_dependency_nothing_needs_any_more_makes_way() {
    let plan = player_changes_codec(leftover()).plan();

    installs(&plan, "player");
    installs(&plan, "codec-ng");
    assert_eq!(plan.removals(), [conflict("codec", "1-1", "codec-ng")]);
}

#[test]
fn one_with_an_upgrade_of_its_own_makes_way_and_is_not_upgraded() {
    let plan = Machine::new()
        .installed([pkg("player", "1-1").depends("codec"), leftover()])
        .repo(
            "extra",
            [
                pkg("player", "2-1").depends("codec-ng"),
                pkg("codec-ng", "1-1").conflicts("codec"),
                pkg("codec", "2-1"),
            ],
        )
        .plan();

    installs(&plan, "player");
    assert!(plan.package("codec").is_none());
    assert_eq!(plan.removals(), [conflict("codec", "1-1", "codec-ng")]);
}

#[test]
fn one_an_installed_package_still_needs_stays() {
    let plan = player_changes_codec(leftover())
        .installed([pkg("editor", "1-1").depends("codec")])
        .plan();

    stays(&plan);
}

#[test]
fn one_that_what_installs_needs_stays() {
    let plan = player_changes_codec(leftover())
        .installed([pkg("editor", "1-1")])
        .repo("multilib", [pkg("editor", "2-1").depends("codec")])
        .plan();

    stays(&plan);
    installs(&plan, "editor");
}

/// A package from the AUR is installed after the rest, so libalpm does not
/// see what its update needs.
#[test]
fn one_an_update_from_the_aur_needs_stays() {
    let plan = player_changes_codec(leftover())
        .installed([pkg("tool", "1-1")])
        .plan_with(
            &Rules::default(),
            &mut Recorded::new().in_aur("tool", "2-1", &["codec"], &[]),
        );

    stays(&plan);
}

/// Nor does it see what an archived build needs.
#[test]
fn one_an_archived_build_needs_stays() {
    let mut recorded = Recorded::new().archived(
        "cachyos-v3",
        "nvidia-utils",
        "2-1",
        days_ago(16),
        &["codec"],
    );
    let plan = player_changes_codec(leftover())
        .installed([pkg("nvidia-utils", "1-1")])
        .repo(
            "cachyos-v3",
            [pkg("nvidia-utils", "3-1").built(days_ago(2))],
        )
        .plan_with(&Rules::default(), &mut recorded);

    stays(&plan);
    assert_eq!(plan.archived()[0].build.version, "2-1");
}

#[test]
fn one_installed_for_itself_goes_only_when_approved() {
    let machine = player_changes_codec(pkg("codec", "1-1"));
    let shown = machine.plan();
    asks_first(&shown, KeptFor::Itself);

    let mut approved = Local {
        approved: shown.set_aside(),
        ..Local::default()
    };
    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut approved);

    installs(&plan, "player");
    assert_eq!(plan.removals(), [conflict("codec", "1-1", "codec-ng")]);
}

#[test]
fn one_approval_covers_every_package_an_upgrade_removes() {
    let machine = Machine::new()
        .installed([
            pkg("jdk", "1-1"),
            pkg("jre", "1-1"),
            pkg("jre-headless", "1-1"),
        ])
        .repo(
            "extra",
            [
                pkg("jdk", "2-1").conflicts("jre").conflicts("jre-headless"),
                pkg("jre", "1-1"),
                pkg("jre-headless", "1-1"),
            ],
        );
    let shown = machine.plan();
    assert_eq!(
        holds(&shown, "jdk"),
        &in_the_way(&[
            ("jre", Some(KeptFor::Itself)),
            ("jre-headless", Some(KeptFor::Itself))
        ])
    );

    let mut approved = Local {
        approved: shown.set_aside(),
        ..Local::default()
    };
    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut approved);

    installs(&plan, "jdk");
    assert_eq!(plan.removals().len(), 2);
}

#[test]
fn an_approval_of_another_version_does_not_count() {
    let machine = player_changes_codec(pkg("codec", "1-1"));
    let mut approved = machine.plan().set_aside();
    approved[0].version = "1.9-1".to_owned();
    let mut local = Local {
        approved,
        ..Local::default()
    };

    asks_first(
        &machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local),
        KeptFor::Itself,
    );
}

/// What an update from the AUR brings in from the repositories is in the
/// upgrade, though the update itself is not.
#[test]
fn an_update_from_the_aur_waits_for_the_approval_too() {
    let machine = Machine::new()
        .installed([pkg("tool", "1-1"), pkg("codec", "1-1")])
        .repo(
            "extra",
            [
                pkg("codec-ng", "1-1").conflicts("codec"),
                pkg("codec", "1-1"),
            ],
        );
    let mut recorded = Recorded::new().in_aur("tool", "2-1", &["codec-ng"], &[]);

    let shown = machine.plan_with(&Rules::default(), &mut recorded);
    assert_eq!(
        foreign(&shown, "tool").status,
        Status::Hold {
            reason: in_the_way(&[("codec", Some(KeptFor::Itself))]),
        }
    );

    let mut approved = Local {
        approved: shown.set_aside(),
        ..Local::default()
    };
    let plan = machine.plan_settled(&Rules::default(), &mut recorded, &mut approved);
    assert_eq!(foreign(&plan, "tool").status, Status::Install);
    assert_eq!(plan.removals(), [conflict("codec", "1-1", "codec-ng")]);
}

#[test]
fn one_that_another_package_can_use_goes_only_when_approved() {
    let plan = player_changes_codec(leftover())
        .installed([pkg("editor", "1-1").optional("codec: to play what it edits")])
        .plan();

    asks_first(
        &plan,
        KeptFor::Optional {
            package: "editor".to_owned(),
        },
    );
}

/// Whatever the file, unless it is known to do nothing by itself.
#[test]
fn one_with_a_file_that_may_be_in_use_goes_only_when_approved() {
    let library = "usr/lib/libcodec.so.1";
    for path in ["usr/lib/firmware/codec.bin", "usr/share/fonts/codec.ttf"] {
        let codec = leftover().file(library, Vec::new()).file(path, Vec::new());

        asks_first(
            &player_changes_codec(codec).plan(),
            KeptFor::File {
                path: path.to_owned(),
            },
        );
    }
}

#[test]
fn one_with_libraries_and_documentation_alone_makes_way() {
    let codec = leftover()
        .file("usr/lib/libcodec.so.1", Vec::new())
        .file("usr/include/codec.h", Vec::new())
        .file("usr/share/licenses/codec/COPYING", Vec::new());

    let plan = player_changes_codec(codec).plan();

    assert_eq!(plan.removals(), [conflict("codec", "1-1", "codec-ng")]);
}

#[test]
fn one_pacman_is_told_to_keep_goes_only_when_approved() {
    asks_first(
        &player_changes_codec(leftover())
            .asking_before_removing("cod*")
            .plan(),
        KeptFor::Configured,
    );
    asks_first(
        &player_changes_codec(leftover()).ignoring("codec").plan(),
        KeptFor::Configured,
    );
}

/// A library upgrade that drops the soname an old build of it was made for,
/// which no repository has any more.
fn library_drops_what_an_obsolete_package_needs(obsolete: Pkg) -> Machine {
    Machine::new()
        .installed([
            pkg("x264", "1-1").provides("libx264.so=148-64"),
            obsolete.depends("libx264.so=148-64"),
        ])
        .repo("extra", [pkg("x264", "2-1").provides("libx264.so=152-64")])
}

fn waits_for_the_obsolete_package(plan: &Plan) {
    assert_eq!(
        holds(plan, "x264"),
        &HoldReason::MissingDependency(Need {
            dependency: "libx264.so=148-64".to_owned(),
            needed_by: "ffmpeg2.8".to_owned(),
        })
    );
    assert_eq!(plan.removals(), []);
}

#[test]
fn an_obsolete_dependency_nothing_needs_makes_way() {
    let ffmpeg = pkg("ffmpeg2.8", "2.8.14-1").pulled_in();

    let plan = library_drops_what_an_obsolete_package_needs(ffmpeg).plan();

    installs(&plan, "x264");
    assert_eq!(
        plan.removals(),
        [Removal {
            name: "ffmpeg2.8".to_owned(),
            version: "2.8.14-1".to_owned(),
            because: InTheWay::Obsolete {
                dependency: "libx264.so=148-64".to_owned(),
            },
        }]
    );
}

#[test]
fn an_obsolete_package_installed_for_itself_goes_only_when_approved() {
    let ffmpeg = pkg("ffmpeg2.8", "2.8.14-1");

    let plan = library_drops_what_an_obsolete_package_needs(ffmpeg).plan();

    assert_eq!(
        holds(&plan, "x264"),
        &in_the_way(&[("ffmpeg2.8", Some(KeptFor::Itself))])
    );
    assert_eq!(plan.removals(), []);
}

#[test]
fn an_obsolete_package_still_needed_stays() {
    let ffmpeg = pkg("ffmpeg2.8", "2.8.14-1").pulled_in();

    waits_for_the_obsolete_package(
        &library_drops_what_an_obsolete_package_needs(ffmpeg)
            .installed([pkg("player", "1-1").depends("ffmpeg2.8")])
            .plan(),
    );
}

#[test]
fn a_package_the_aur_has_or_may_have_is_not_obsolete() {
    let machine =
        library_drops_what_an_obsolete_package_needs(pkg("ffmpeg2.8", "2.8.14-1").pulled_in());
    let in_aur = Recorded::new().in_aur("ffmpeg2.8", "2.8.14-1", &["x264"], &[]);
    for mut recorded in [in_aur, Recorded::new().aur_down()] {
        let plan = machine.plan_with(&Rules::default(), &mut recorded);

        assert_eq!(plan.removals(), []);
    }
}

/// Three packages that came as one another's dependencies now each hold the
/// whole, and conflict. The first takes the place of the others only with
/// approval, and what waits for that is not removed for them in turn.
#[test]
fn upgrades_that_conflict_with_one_that_waits_wait_too() {
    let plan = Machine::new()
        .installed([
            pkg("jdk", "1-1").depends("jre"),
            pkg("jre", "1-1").depends("jre-headless"),
            pkg("jre-headless", "1-1").pulled_in(),
        ])
        .repo(
            "extra",
            [
                pkg("jdk", "2-1").conflicts("jre").conflicts("jre-headless"),
                pkg("jre", "2-1").conflicts("jdk").conflicts("jre-headless"),
                pkg("jre-headless", "2-1").conflicts("jdk").conflicts("jre"),
            ],
        )
        .plan();

    assert_eq!(plan.removals(), []);
    let offered: Vec<String> = plan.set_aside().into_iter().map(|held| held.name).collect();
    assert_eq!(offered, ["jdk"]);
    assert_eq!(plan.held().count(), 3);
}

/// A package renamed, whose old name comes back as another that something
/// needs, stays.
#[test]
fn one_whose_new_build_is_added_stays() {
    let plan = Machine::new()
        .installed([
            pkg("analitza", "1-1").pulled_in(),
            pkg("cantor", "1-1").depends("analitza"),
        ])
        .repo(
            "extra",
            [
                pkg("analitza5", "1-2")
                    .replaces("analitza<2")
                    .conflicts("analitza"),
                pkg("analitza", "2-1").conflicts("analitza5"),
                pkg("cantor", "1-1").depends("analitza"),
            ],
        )
        .plan();

    assert_eq!(plan.removals(), []);
}

/// The driver's next build has a file of the one built from its latest
/// source, which `needing` depends on.
fn two_drivers(needing: &str) -> (Machine, FileConflicts) {
    let machine = Machine::new()
        .installed([
            pkg("driver", "1-1"),
            pkg("driver-git", "9-1"),
            pkg("editor", "1-1"),
            pkg("game", "1-1").depends(needing),
        ])
        .repo(
            "extra",
            [
                pkg("driver", "2-1"),
                pkg("driver-git", "9-1"),
                pkg("editor", "2-1"),
                pkg("game", "1-1").depends(needing),
            ],
        );
    let mut conflicts = FileConflicts::default();
    conflicts.add([FileConflict {
        package: "driver".to_owned(),
        version: "2-1".to_owned(),
        with: "driver-git".to_owned(),
        with_version: "9-1".to_owned(),
    }]);
    (machine, conflicts)
}

fn choice(removes: &str, version: &str, installs: &[&str]) -> ConflictChoice {
    ConflictChoice {
        removes: removes.to_owned(),
        version: version.to_owned(),
        may_be_made: true,
        installs: names(installs).into_iter().collect(),
        brings: BTreeMap::new(),
        needed_by: BTreeSet::new(),
        computer_needs: false,
        blocked_by: BTreeSet::new(),
    }
}

#[test]
fn only_the_two_that_conflict_wait_and_either_may_go() {
    let (machine, conflicts) = two_drivers("editor");
    let mut local = Local {
        conflicts,
        ..Local::default()
    };
    let shown = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

    installs(&shown, "editor");
    assert!(matches!(
        holds(&shown, "driver"),
        HoldReason::Conflict { .. }
    ));
    assert_eq!(shown.removals(), []);
    assert_eq!(
        shown.conflicts()[0].choices,
        [
            choice("driver", "1-1", &[]),
            choice("driver-git", "9-1", &["driver"]),
        ]
    );

    for (picks, removes) in [(vec![], "driver"), (vec!["driver"], "driver-git")] {
        let picks = picks.iter().map(|name| pick_from(&shown, name, "2-1"));
        local.picks = Some(picks.collect());
        local.remove = Some(chosen_from(&shown, removes));
        let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

        let gone: Vec<&str> = plan.removals().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(gone, [removes]);
        assert!(matches!(
            plan.removals()[0].because,
            InTheWay::Chosen { .. }
        ));
        assert_eq!(holds(&plan, "editor"), &HoldReason::NotPicked);
        assert!(local.left_out.is_empty(), "{:?}", local.left_out);
    }
}

#[test]
fn one_of_two_that_conflict_stays_when_something_needs_it() {
    let (machine, conflicts) = two_drivers("driver-git");
    let mut local = Local {
        conflicts,
        ..Local::default()
    };

    let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

    let [driver, git] = &plan.conflicts()[0].choices;
    assert!(driver.may_be_made);
    assert!(!git.may_be_made);
    assert_eq!(git.needed_by, BTreeSet::from(["game".to_owned()]));
}

/// `package`, whose update to 2-1 has a file of `with`, both otherwise at 1-1.
fn clash(package: &str, with: &str) -> FileConflict {
    FileConflict {
        package: package.to_owned(),
        version: "2-1".to_owned(),
        with: with.to_owned(),
        with_version: "1-1".to_owned(),
    }
}

fn found(conflicts: impl IntoIterator<Item = FileConflict>) -> Local {
    let mut local = Local::default();
    local.conflicts.add(conflicts);
    local
}

fn blocked(package: &str, with: &str) -> HoldReason {
    HoldReason::Conflict {
        package: package.to_owned(),
        with: with.to_owned(),
    }
}

/// The machine with `package` and a tool, of which the tool has an update.
fn with_tool(package: Pkg) -> Machine {
    Machine::new()
        .installed([package.clone(), pkg("tool", "1-1")])
        .repo("extra", [package, pkg("tool", "2-1")])
}

/// Whether it was picked with a package to remove or alone.
#[test]
fn what_was_reported_since_it_was_shown_stays() {
    let machine = with_tool(pkg("driver", "1-1"));
    for conflicts in [vec![clash("tool", "driver")], Vec::new()] {
        let is_asked = !conflicts.is_empty();
        let mut local = found(conflicts);
        let shown = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);
        local.picks = Some(vec![pick_from(&shown, "tool", "2-1")]);
        local.remove = is_asked.then(|| chosen_from(&shown, "driver"));

        let title = "tool 2-1 crashes at start";
        let mut reported = Recorded::new().reported("tool", title, title, days_ago(1));
        let plan = machine.plan_settled(&Rules::default(), &mut reported, &mut local);

        holds(&plan, "tool");
        assert_eq!(plan.removals(), []);
        assert!(
            local.left_out[0].contains("reported problem"),
            "{:?}",
            local.left_out
        );
    }
}

#[test]
fn what_the_computer_runs_on_is_never_offered_nor_removed() {
    let held = pkg("helper", "1-1");
    for package in [
        held.clone(),
        pkg("linux-a", "1-1").kernel(),
        pkg("nvidia-utils", "1-1"),
        pkg("grub", "1-1"),
        pkg("sudo", "1-1"),
        pkg("plasma-desktop", "1-1"),
        pkg("saferupdate", "1-1"),
        pkg("kwin-git", "1-1").provides("kwin=6.5"),
        pkg("some-module-dkms", "1-1").depends("dkms"),
        pkg("nvidia-open-variant", "1-1").provides("NVIDIA-MODULE"),
        pkg("some-keyring", "1-1"),
        pkg("cachyos-v3-mirrorlist", "1-1"),
        pkg("own-mirrors", "1-1").file("etc/pacman.d/own", Vec::new()),
        pkg("own-repositories", "1-1").file("etc/pacman.d/more/own.conf", Vec::new()),
    ] {
        let name = &package.name().to_owned();
        let machine = with_tool(package)
            .installed([pkg("dkms", "1-1")])
            .repo("core", [pkg("dkms", "1-1")])
            .asking_before_removing("help*")
            .including("etc/pacman.d/own")
            .including("etc/pacman.d/more/*.conf");
        let mut local = found([clash("tool", name)]);
        let shown = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);

        let asked = &shown.conflicts()[0];
        let [tool, other] = &asked.choices;
        assert!(tool.may_be_made, "{name}");
        assert!(!other.may_be_made && other.computer_needs, "{name}");

        local.picks = Some(vec![pick_from(&shown, "tool", "2-1")]);
        local.remove = Some(ChosenRemoval {
            removes: name.to_owned(),
            conflict: asked.clone(),
        });
        let plan = machine.plan_settled(&Rules::default(), &mut Recorded::new(), &mut local);
        assert_eq!(plan.removals(), [], "{name}");
        holds(&plan, "tool");
    }
}

#[test]
fn an_update_waits_when_what_it_newly_needs_has_a_file_of_another() {
    let machine = Machine::new()
        .installed([pkg("app", "1-1"), pkg("editor", "1-1"), pkg("tool", "1-1")])
        .repo(
            "extra",
            [
                pkg("app", "2-1").depends("libnew"),
                pkg("libnew", "2-1"),
                pkg("editor", "2-1"),
                pkg("tool", "1-1"),
            ],
        );

    let plan = machine.plan_settled(
        &Rules::default(),
        &mut Recorded::new(),
        &mut found([clash("libnew", "tool")]),
    );

    installs(&plan, "editor");
    assert_eq!(holds(&plan, "app"), &blocked("libnew", "tool"));
    assert!(plan.package("libnew").is_none());
    // Each is offered as what it is, and what it brings is told.
    let [_, tool] = &plan.conflicts()[0].choices;
    assert!(tool.may_be_made);
    assert_eq!(
        tool.brings,
        BTreeMap::from([("libnew".to_owned(), "2-1".to_owned())])
    );
}

#[test]
fn an_update_that_conflicts_with_two_names_both_and_removes_neither() {
    let packages = ["driver-git", "driver-old"].map(|name| pkg(name, "1-1"));
    let machine = Machine::new()
        .installed(packages.clone())
        .installed([pkg("driver", "1-1")])
        .repo("extra", packages)
        .repo("core", [pkg("driver", "2-1")]);

    let plan = machine.plan_settled(
        &Rules::default(),
        &mut Recorded::new(),
        &mut found(["driver-git", "driver-old"].map(|with| clash("driver", with))),
    );

    let told = [holds(&plan, "driver").clone()]
        .into_iter()
        .chain(plan.package("driver").unwrap().picking.also.clone());
    let both = ["driver-git", "driver-old"].map(|with| blocked("driver", with));
    assert!(told.clone().all(|reason| both.contains(&reason)));
    assert_eq!(told.count(), 2);
    let [asked] = plan.conflicts() else {
        panic!("one question: {:#?}", plan.conflicts());
    };
    let [_, other] = &asked.choices;
    assert!(!other.may_be_made);
    assert_eq!(asked.with, "driver-old");
    assert_eq!(other.blocked_by, BTreeSet::from(["driver-git".to_owned()]));
}

/// Each of the two has an update.
#[test]
fn each_of_two_that_conflict_names_the_other() {
    let machine = Machine::new()
        .installed([pkg("driver", "1-1"), pkg("driver-git", "0-1")])
        .repo("extra", [pkg("driver", "2-1"), pkg("driver-git", "1-1")]);

    let plan = machine.plan_settled(
        &Rules::default(),
        &mut Recorded::new(),
        &mut found([clash("driver", "driver-git")]),
    );

    assert_eq!(holds(&plan, "driver"), &blocked("driver", "driver-git"));
    assert_eq!(holds(&plan, "driver-git"), &blocked("driver-git", "driver"));
}
