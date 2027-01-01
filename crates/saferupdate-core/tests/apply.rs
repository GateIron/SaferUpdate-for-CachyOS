// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Applying a plan to a machine made up for each test, with packages built
//! for it and served over HTTP, through the real libalpm and pacman's own
//! sandboxed downloader.
//!
//! Installing takes root: those tests are ignored unless asked for, and fail
//! outside a throwaway container, whose own file system cannot have the files
//! that stand for hidden ones: `/tmp` has to be another. To run them, from the
//! repository:
//!
//! ```sh
//! podman run --rm --tmpfs /tmp:exec -v "$PWD":/src:ro,Z -w /src \
//!     -e CARGO_TARGET_DIR=/target archlinux:latest sh -c 'pacman -Syu --noconfirm --needed base-devel rust \
//!     && cargo test --locked --test apply -- --include-ignored'
//! ```

mod support;

use saferupdate_core::apply::{Progress, Step, Update};
use saferupdate_core::conflicts::{FileConflict, FileConflicts};
use saferupdate_core::kept::Kept;
use saferupdate_core::offered::FirstOffered;
use saferupdate_core::plan::{HoldReason, InTheWay, Need, Plan, Status, Unsigned};
use saferupdate_core::planner::Pick;
use saferupdate_core::record::{Held, Installed, LastRun, Outcome, Removed};
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{Issue, Maintainers, Releases, Sources, Tracker, Unavailable};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use support::shown::{chosen_from, pick_from};
use support::{
    MAINTAINER, Machine, Pkg, Recorded, Sandbox, Signer, keyring, pass_signals, pkg, rules_with,
    write_repo,
};

const LAST_RUN_SCHEMA: &str = include_str!("../../../schema/last-run.schema.json");

/// One run at a time: a run stops downloads by interrupting the process's
/// download child, and the process's SIGINT goes to one run.
static SERIAL: Mutex<()> = Mutex::new(());

fn serially() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

fn in_container() -> bool {
    let container = Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists();
    container && rustix::process::geteuid().is_root()
}

fn installing() -> MutexGuard<'static, ()> {
    assert!(
        in_container(),
        "this test installs packages, as root in a throwaway container only"
    );
    serially()
}

fn update<'a>(sandbox: &Sandbox, rules: &'a Rules) -> Update<'a> {
    let update = Update::new(sandbox.target.clone(), rules);
    pass_signals(update.cancel());
    update
}

fn days_ago(days: i64) -> i64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    i64::try_from(now).unwrap() - days * 86_400
}

fn run(sandbox: &Sandbox, recorded: &mut Recorded) -> LastRun {
    let rules = Rules::default();
    let record = update(sandbox, &rules).run(recorded.sources());
    assert_follows_schema(&record);
    record
}

fn assert_follows_schema(record: &LastRun) {
    let schema: serde_json::Value = serde_json::from_str(LAST_RUN_SCHEMA).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let json = serde_json::to_value(record).unwrap();
    if let Err(error) = validator.validate(&json) {
        panic!("the record does not follow its schema: {error}\n{json:#}");
    }
    let read: LastRun = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), json, "it reads back");
}

fn installed(name: &str, from: Option<&str>, version: &str) -> Installed {
    Installed {
        name: name.to_owned(),
        from: from.map(str::to_owned),
        version: version.to_owned(),
    }
}

/// An editor that gains a library and a spell checker that pacman's
/// configuration ignores.
fn editor_machine() -> Machine {
    Machine::new()
        .installed([
            pkg("editor", "1-1"),
            pkg("spellcheck", "1-1"),
            pkg("tool", "1-1"),
        ])
        .repo(
            "core",
            [
                pkg("editor", "1-1"),
                pkg("spellcheck", "1-1"),
                pkg("tool", "1-1"),
            ],
        )
        .mirror(
            "core",
            [
                pkg("editor", "2-1").depends("libnew"),
                pkg("libnew", "1-1"),
                pkg("spellcheck", "2-1"),
                pkg("tool", "1-1"),
            ],
        )
        .ignoring("spellcheck")
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn the_plan_installs_and_its_record_says_so() {
    let _serial = installing();
    let sandbox = editor_machine().sandbox(&[None], &[]);

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        record.installed,
        [
            installed("editor", Some("1-1"), "2-1"),
            installed("libnew", None, "1-1"),
        ]
    );
    assert_eq!(record.held.len(), 1);
    assert_eq!(record.held[0].name, "spellcheck");
    assert_eq!(record.held[0].reason, HoldReason::Ignored);
    assert!(record.errors.is_empty(), "{:?}", record.errors);
    assert!(!record.restart);
    assert!(!sandbox.target.restart_needed(&Rules::default()).unwrap());

    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("spellcheck").as_deref(), Some("1-1"));
    assert_eq!(
        fs::read_to_string(sandbox.root().join("usr/share/editor/version")).unwrap(),
        "2-1"
    );
    assert!(sandbox.installed_as_dependency("libnew"));
    assert!(!sandbox.installed_as_dependency("editor"));
    assert_eq!(
        fs::read(sandbox.db().join("sync/core.db")).unwrap(),
        fs::read(sandbox.target.databases().join("sync/core.db")).unwrap(),
        "the plan's databases are the system's"
    );
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
    let kept: serde_json::Value =
        serde_json::from_slice(&fs::read(sandbox.target.last_run()).unwrap()).unwrap();
    assert_eq!(kept, serde_json::to_value(&record).unwrap());
}

fn player_2() -> support::Pkg {
    pkg("player", "2-1").conflicts("codec")
}

/// A machine on which `player`, the player's next build, conflicts with
/// `codec`, which nothing needs any more.
fn makes_way_for(player: support::Pkg, codec: support::Pkg) -> Machine {
    Machine::new()
        .installed([pkg("player", "1-1").depends("codec"), codec])
        .repo("extra", [pkg("player", "1-1"), pkg("codec", "1-1")])
        .mirror("extra", [player, pkg("codec", "1-1")])
}

fn library(name: &str, version: &str) -> support::Pkg {
    pkg(name, version).file(&format!("usr/lib/lib{name}.so.1"), Vec::new())
}

fn assert_made_way(sandbox: &Sandbox, record: &LastRun) {
    assert_eq!(
        record.removed,
        [Removed {
            name: "codec".to_owned(),
            version: "1-1".to_owned(),
            because: Some(InTheWay::Conflict {
                with: "player".to_owned(),
            }),
        }]
    );
    assert_eq!(sandbox.installed("player").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("codec"), None);
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_dependency_nothing_needs_any_more_makes_way() {
    let _serial = installing();
    let sandbox =
        makes_way_for(player_2(), library("codec", "1-1").pulled_in()).sandbox(&[None], &[]);

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_made_way(&sandbox, &record);
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_package_installed_for_itself_makes_way_once_approved() {
    let _serial = installing();
    let sandbox = makes_way_for(player_2(), pkg("codec", "1-1")).sandbox(&[None], &[]);
    let rules = Rules::default();
    let mut recorded = Recorded::new();

    let waited = run(&sandbox, &mut recorded);
    assert_eq!(waited.outcome, Outcome::NothingToInstall, "{waited:#?}");
    assert_eq!(sandbox.installed("codec").as_deref(), Some("1-1"));
    let record = update(&sandbox, &rules)
        .with_approved(waited.set_aside())
        .run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_made_way(&sandbox, &record);
}

/// A package merely named like a keyring does not.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn keyrings_install_first_on_their_own() {
    let _serial = installing();
    let installed = [
        pkg("editor", "1-1"),
        pkg("archlinux-keyring", "1-1"),
        pkg("foo-keyring", "1-1"),
    ];
    let sandbox = Machine::new()
        .installed(installed.clone())
        .repo("core", installed)
        .mirror(
            "core",
            [
                pkg("editor", "2-1"),
                pkg("archlinux-keyring", "2-1"),
                pkg("foo-keyring", "2-1"),
            ],
        )
        .sandbox(&[None], &[]);

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        sandbox.alpm_log(),
        [
            "transaction started",
            "upgraded archlinux-keyring (1-1 -> 2-1)",
            "transaction completed",
            "transaction started",
            "upgraded editor (1-1 -> 2-1)",
            "upgraded foo-keyring (1-1 -> 2-1)",
            "transaction completed",
        ]
    );
    let log = fs::read_to_string(sandbox.path("pacman.log")).unwrap();
    assert_eq!(
        log.matches("[SAFERUPDATE] Running 'saferupdate update'")
            .count(),
        1
    );
}

/// libalpm takes a database it finds missing as missing for good, so the
/// plan's is put there first.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_repository_pacman_never_downloaded_installs() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1")])
        .mirror("core", [pkg("editor", "2-1")])
        .sandbox(&[None], &[]);

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert!(sandbox.db().join("sync/core.db").exists());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_error_in_a_packages_script_names_the_package() {
    let _serial = installing();
    let editor = pkg("ed", "2-1").scriptlet("post_upgrade() { kill -SYS $$; }");
    let sandbox = Machine::new()
        .installed([pkg("ed", "1-1")])
        .mirror("core", [editor])
        .sandbox(&[None], &[]);
    sandbox.with_shell();

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let signal = "ed: command terminated by signal 31: Bad system call";
    assert!(
        record.errors.iter().any(|error| error == signal),
        "{record:#?}"
    );
}

/// A commit that fails before a package installs, here on a file nothing
/// owns, puts back the system's databases: the one it had and the one it
/// lacked.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_failed_install_puts_the_databases_back() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1"), pkg("tool", "1-1")])
        .repo("extra", [pkg("tool", "1-1")])
        .mirror(
            "core",
            [pkg("editor", "2-1").file("usr/share/stray", Vec::new())],
        )
        .mirror("extra", [pkg("tool", "2-1")])
        .sandbox(&[None], &[]);
    fs::create_dir_all(sandbox.root().join("usr/share")).unwrap();
    fs::write(sandbox.root().join("usr/share/stray"), "nobody's").unwrap();
    let system_sync = sandbox.system_sync();

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Failed, "{record:#?}");
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
    assert_eq!(sandbox.installed("tool").as_deref(), Some("1-1"));
    assert_eq!(sandbox.system_sync(), system_sync);
    assert!(!sandbox.db().join("sync/core.db").exists());
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
    assert_eq!(
        record.errors,
        [
            "editor could not be updated because /usr/share/stray already exists, and no package \
          put it there. Move it somewhere else, then update again."
        ]
    );
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn two_packages_with_the_same_file_wait_until_one_is_chosen() {
    let _serial = installing();
    let tool = || pkg("tool", "1-1").file("usr/share/shared", b"tool's".to_vec());
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1"), pkg("shell", "1-1"), tool()])
        .repo("core", [pkg("editor", "1-1"), pkg("shell", "1-1"), tool()])
        .mirror(
            "core",
            [
                pkg("editor", "2-1").file("usr/share/shared", b"editor's".to_vec()),
                pkg("shell", "2-1"),
                tool(),
            ],
        )
        .sandbox(&[None], &[]);
    fs::create_dir_all(sandbox.root().join("usr/share")).unwrap();
    fs::write(sandbox.root().join("usr/share/shared"), "tool's").unwrap();

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("shell").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
    assert_eq!(
        record.held[0].reason,
        HoldReason::Conflict {
            package: "editor".to_owned(),
            with: "tool".to_owned(),
        }
    );

    let rules = Rules::default();
    let shown = update(&sandbox, &rules)
        .plan(Recorded::new().sources())
        .unwrap();
    let record = update(&sandbox, &rules)
        .with_picks(vec![pick_from(&shown, "editor", "2-1")])
        .with_removal(chosen_from(&shown, "tool"))
        .run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("tool"), None);
    assert!(record.errors.is_empty(), "{:?}", record.errors);
}

/// One of the two has no update, so that nothing installs.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_package_chosen_to_go_goes_though_nothing_installs() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1"), pkg("tool", "1-1")])
        .mirror("core", [pkg("editor", "2-1"), pkg("tool", "1-1")])
        .sandbox(&[None], &[]);
    let mut conflicts = FileConflicts::default();
    conflicts.add([FileConflict {
        package: "editor".to_owned(),
        version: "2-1".to_owned(),
        with: "tool".to_owned(),
        with_version: "1-1".to_owned(),
    }]);
    conflicts.save(&sandbox.target.conflicts()).unwrap();

    let rules = Rules::default();
    let shown = update(&sandbox, &rules)
        .plan(Recorded::new().sources())
        .unwrap();
    let record = update(&sandbox, &rules)
        .with_picks(Vec::new())
        .with_removal(chosen_from(&shown, "editor"))
        .run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("editor"), None);
    assert_eq!(sandbox.installed("tool").as_deref(), Some("1-1"));
}

/// Only its download shows that the editor has a file of `other` too.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn nothing_is_removed_when_what_it_was_for_cannot_install() {
    let _serial = installing();
    let with_file = |name: &str| {
        let path = format!("usr/share/{name}");
        pkg(name, "1-1").file(&path, name.into())
    };
    let editor = pkg("editor", "2-1")
        .file("usr/share/tool", b"editor's".to_vec())
        .file("usr/share/other", b"editor's".to_vec());
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1"), with_file("other"), with_file("tool")])
        .mirror("core", [editor, with_file("other"), with_file("tool")])
        .sandbox(&[None], &[]);
    fs::create_dir_all(sandbox.root().join("usr/share")).unwrap();
    for name in ["other", "tool"] {
        fs::write(sandbox.root().join("usr/share").join(name), name).unwrap();
    }
    let mut conflicts = FileConflicts::default();
    conflicts.add([FileConflict {
        package: "editor".to_owned(),
        version: "2-1".to_owned(),
        with: "tool".to_owned(),
        with_version: "1-1".to_owned(),
    }]);
    conflicts.save(&sandbox.target.conflicts()).unwrap();
    let rules = Rules::default();
    let shown = update(&sandbox, &rules)
        .plan(Recorded::new().sources())
        .unwrap();

    let record = update(&sandbox, &rules)
        .with_picks(vec![pick_from(&shown, "editor", "2-1")])
        .with_removal(chosen_from(&shown, "tool"))
        .run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::NothingToInstall, "{record:#?}");
    for name in ["editor", "other", "tool"] {
        assert_eq!(sandbox.installed(name).as_deref(), Some("1-1"), "{name}");
    }
    assert_eq!(
        record.errors.last().unwrap(),
        "tool was not removed, because this changed since you saw it"
    );
}

/// pacman itself, upgrading from the databases the run installed from and
/// ignoring what it held, installs the same packages, at the same versions
/// and for the same reasons, and logs the same.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn the_run_installs_as_pacman_does() {
    let _serial = installing();
    let ours = editor_machine().sandbox(&[None], &[]);
    let pacmans = editor_machine().sandbox(&[None], &[]);

    let record = run(&ours, &mut Recorded::new());
    fs::copy(
        ours.db().join("sync/core.db"),
        pacmans.db().join("sync/core.db"),
    )
    .unwrap();
    let mut pacman = Command::new("pacman");
    pacman
        .arg("--config")
        .arg(&pacmans.target.pacman_conf)
        .args(["-Su", "--noconfirm"]);
    for held in &record.held {
        pacman.args(["--ignore", &held.name]);
    }
    let status = pacman.status().unwrap();

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert!(status.success());
    assert_eq!(ours.local_packages(), pacmans.local_packages());
    assert_eq!(ours.alpm_log(), pacmans.alpm_log());
}

/// A machine where a person ran `pacman -Sy editor`: the system's
/// databases are the mirrors', and the editor is upgraded, with the library
/// it gained, while the rest of what they offer is not; with `offered`
/// besides.
fn upgraded_by_hand(offered: &[support::Pkg]) -> Machine {
    let mut mirror = vec![
        pkg("editor", "2-1").depends("libnew"),
        pkg("libnew", "1-1"),
        pkg("tool", "2-1"),
        pkg("viewer", "2-1").depends("libnew"),
    ];
    mirror.extend_from_slice(offered);
    Machine::new()
        .installed([
            pkg("editor", "2-1").depends("libnew"),
            pkg("libnew", "1-1"),
            pkg("tool", "1-1"),
            pkg("viewer", "1-1"),
        ])
        .repo("core", mirror.clone())
        .mirror("core", mirror)
}

/// The rest installs as pacman would upgrade it, and what the person
/// installed stays.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_partial_upgrade_made_by_hand_catches_up() {
    let _serial = installing();
    let ours = upgraded_by_hand(&[]).sandbox(&[None], &[]);
    let pacmans = upgraded_by_hand(&[]).sandbox(&[None], &[]);

    let record = run(&ours, &mut Recorded::new());
    // The sandbox writes the system's databases without the files to
    // download; the run's copy is the mirrors'.
    fs::copy(
        ours.db().join("sync/core.db"),
        pacmans.db().join("sync/core.db"),
    )
    .unwrap();
    let status = Command::new("pacman")
        .arg("--config")
        .arg(&pacmans.target.pacman_conf)
        .args(["-Su", "--noconfirm"])
        .status()
        .unwrap();

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        record.installed,
        [
            installed("tool", Some("1-1"), "2-1"),
            installed("viewer", Some("1-1"), "2-1"),
        ]
    );
    assert!(status.success());
    assert_eq!(ours.local_packages(), pacmans.local_packages());
}

/// While the rest of the upgrade waits, here on glibc, nothing installs:
/// not the rest, and not the editor again or as it was.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_partial_upgrade_made_by_hand_keeps_waiting() {
    let _serial = installing();
    let glibc = pkg("glibc", "2.45-1").built(days_ago(0));
    let sandbox = upgraded_by_hand(&[glibc])
        .installed([pkg("glibc", "2.44-1")])
        .sandbox(&[None], &[]);
    let local = sandbox.local_packages();
    let system_sync = sandbox.system_sync();

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::NothingToInstall, "{record:#?}");
    let held: Vec<(&str, &HoldReason)> = record
        .held
        .iter()
        .map(|held| (held.name.as_str(), &held.reason))
        .collect();
    let everything_waits = HoldReason::EverythingWaits {
        waits_for: "glibc".to_owned(),
    };
    assert!(
        matches!(held[0], ("glibc", HoldReason::NewSeries { .. })),
        "{held:?}"
    );
    assert_eq!(
        held[1..],
        [("tool", &everything_waits), ("viewer", &everything_waits)]
    );
    let first_offered = FirstOffered::load(&sandbox.target.first_offered());
    assert!(
        first_offered.since("glibc", "0:2.45").is_some(),
        "the wait is kept"
    );
    assert_eq!(sandbox.local_packages(), local);
    assert_eq!(sandbox.system_sync(), system_sync);
}

/// The tracker, asked once planning has refreshed the private copy, which
/// then changes the private copy's database: the mirrors moving under the
/// plan.
struct MovingTracker<'a> {
    sandbox: &'a Sandbox,
    offered: Vec<support::Pkg>,
}

impl Tracker for MovingTracker<'_> {
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
        let moved = self.sandbox.path("moved");
        write_repo(&moved, "core", &self.offered);
        fs::copy(
            moved.join("core.db"),
            self.sandbox.target.databases().join("sync/core.db"),
        )
        .unwrap();
        Ok(Vec::new())
    }
}

/// A kernel that installs, so that planning asks the tracker.
fn with_kernel(machine: Machine, offered: &mut Vec<support::Pkg>) -> Machine {
    offered.push(pkg("linux-test", "2-1").kernel());
    machine.installed([pkg("linux-test", "1-1").kernel()])
}

fn run_moved(sandbox: &Sandbox, offered: Vec<support::Pkg>) -> LastRun {
    let rules = Rules::default();
    let mut recorded = Recorded::new();
    let mut tracker = MovingTracker { sandbox, offered };
    let sources = Sources {
        tracker: &mut tracker,
        reports: &mut recorded.reports,
        flaws: &mut recorded.flaws,
        archive: &mut recorded.archive,
        aur: &mut recorded.aur,
        news: &mut recorded.news,
        hardware: &mut recorded.hardware,
        releases: &mut recorded.releases,
    };
    let record = update(sandbox, &rules).run(sources);
    assert_follows_schema(&record);
    record
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_plan_the_mirrors_moved_from_is_refused() {
    let _serial = installing();
    let mut offered = vec![pkg("editor", "2-1")];
    let machine = with_kernel(
        Machine::new().installed([pkg("editor", "1-1")]),
        &mut offered,
    );
    let sandbox = machine
        .mirror("core", offered.clone())
        .sandbox(&[None], &[]);
    let system_sync = sandbox.system_sync();
    offered[0] = pkg("editor", "2-2");

    let record = run_moved(&sandbox, offered);

    assert_eq!(record.outcome, Outcome::Refused, "{record:#?}");
    assert!(
        record.errors[0].contains("editor would install at 2-2 from core, not 2-1 from core"),
        "{:?}",
        record.errors
    );
    assert_eq!(record.installed, []);
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
    assert_eq!(sandbox.system_sync(), system_sync);
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
}

/// pacman's --noconfirm would install the spell checker it ignores once the
/// new editor needs it; the plan holds it, and so does the run.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_held_package_is_not_pulled_in() {
    let _serial = installing();
    let mut offered = vec![pkg("editor", "2-1"), pkg("spellcheck", "2-1")];
    let machine = with_kernel(
        Machine::new()
            .installed([pkg("editor", "1-1"), pkg("spellcheck", "1-1")])
            .ignoring("spellcheck"),
        &mut offered,
    );
    let sandbox = machine
        .mirror("core", offered.clone())
        .sandbox(&[None], &[]);
    offered[0] = pkg("editor", "2-1").depends("spellcheck>=2");

    let record = run_moved(&sandbox, offered);

    assert_eq!(record.outcome, Outcome::Refused, "{record:#?}");
    assert!(
        record.errors[0].contains("spellcheck"),
        "{:?}",
        record.errors
    );
    assert_eq!(sandbox.installed("spellcheck").as_deref(), Some("1-1"));
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_download_stopped_midway_leaves_the_system_as_it_was() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("big", "1-1")])
        .repo("core", [pkg("big", "1-1")])
        .mirror("core", [pkg("big", "2-1").payload(8_000_000)])
        .sandbox(&[Some(400_000)], &[]);
    let system_sync = sandbox.system_sync();
    let rules = Rules::default();
    let (sender, progress) = mpsc::channel();
    let update = update(&sandbox, &rules).with_progress(sender);
    let cancel = update.cancel();
    let watcher = thread::spawn(move || {
        for event in progress {
            if matches!(event, Progress::Download(downloaded) if downloaded.bytes > 0) {
                cancel.request();
            }
        }
    });
    let started = Instant::now();

    let record = update.run(Recorded::new().sources());
    drop(update);
    watcher.join().unwrap();

    assert_eq!(record.outcome, Outcome::Cancelled, "{record:#?}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the download stopped at once, not when it finished"
    );
    assert_eq!(sandbox.installed("big").as_deref(), Some("1-1"));
    assert_eq!(sandbox.system_sync(), system_sync);
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
    assert!(!sandbox.root().join("usr/share/big").exists());
}

/// A kernel installed at 1-1 and offered at 3-1, built yesterday, with 2-1
/// in the archive since twenty days ago.
fn walkback(options: &[&str]) -> (Sandbox, Recorded) {
    walkback_to(&pkg("linux-test", "2-1").kernel(), Machine::new(), options)
}

/// The same with `archived` in the archive, on a machine that has more.
fn walkback_to(archived: &support::Pkg, machine: Machine, options: &[&str]) -> (Sandbox, Recorded) {
    let sandbox = machine
        .installed([pkg("linux-test", "1-1").kernel()])
        .repo("cachyos-v3", [pkg("linux-test", "1-1").kernel()])
        .mirror(
            "cachyos-v3",
            [pkg("linux-test", "3-1").kernel().built(days_ago(1))],
        )
        .sandbox(&[None], options);
    write_repo(
        &sandbox.path("mirror/archive"),
        "archive",
        std::slice::from_ref(archived),
    );
    let url = format!(
        "{}/archive/{}",
        sandbox.servers[0].url(),
        archived.file_name()
    );
    let recorded = Recorded::new().archived_at(&url, "cachyos-v3", archived, days_ago(20));
    (sandbox, recorded)
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_archived_build_installs_in_place_of_one_that_waits() {
    let _serial = installing();
    let (sandbox, mut recorded) = walkback(&[]);

    let record = run(&sandbox, &mut recorded);

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        record.installed,
        [installed("linux-test", Some("1-1"), "2-1")]
    );
    assert_eq!(record.archived.len(), 1);
    assert_eq!(record.archived[0].version, "2-1");
    assert!(matches!(
        record.held[0].reason,
        HoldReason::NewBootBuild { .. }
    ));
    assert_eq!(sandbox.installed("linux-test").as_deref(), Some("2-1"));
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_plan_says_whether_an_archived_build_is_downloaded() {
    let _serial = installing();
    let (sandbox, mut recorded) = walkback(&[]);
    let rules = Rules::default();
    let mut downloaded = || {
        let plan = update(&sandbox, &rules).plan(recorded.sources()).unwrap();
        plan.archived()[0].downloaded
    };

    let before = downloaded();
    fs::write(sandbox.path("cache/linux-test-2-1-any.pkg.tar.zst"), "").unwrap();

    assert!(!before);
    assert!(downloaded());
}

/// A kernel, its own module and one from another source that needs it at no
/// version, offered ten days, and then replaced on the mirror by builds a day
/// old.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_build_kept_while_it_waited_installs_once_the_mirror_has_moved_on() {
    let _serial = installing();
    let builds = |version: &str, age| {
        [
            pkg("linux-test", version).kernel().built(days_ago(age)),
            pkg("linux-test-module", version)
                .base("linux-test")
                .depends(&format!("linux-test={version}"))
                .built(days_ago(age)),
            pkg("network-module", version)
                .depends("linux-test")
                .module(&format!("{version}-linux-test"))
                .built(days_ago(age)),
        ]
    };
    let sandbox = Machine::new()
        .installed(builds("1-1", 30))
        .mirror("core", builds("2-1", 10))
        .sandbox(&[None], &[]);
    let rules = Rules::default();
    let keep = || {
        update(&sandbox, &rules)
            .keep_waiting(Recorded::new().sources())
            .unwrap();
        let mut files: Vec<String> = fs::read_dir(sandbox.target.kept())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != "index.json")
            .collect();
        files.sort();
        files
    };
    let files = |versions: &[&str]| -> Vec<String> {
        let of = |name| {
            versions
                .iter()
                .map(move |version| format!("{name}-{version}-any.pkg.tar.zst"))
        };
        let names = ["linux-test", "linux-test-module", "network-module"];
        names.into_iter().flat_map(of).collect()
    };
    assert_eq!(keep(), files(&["2-1"]));

    fs::remove_dir_all(sandbox.path("mirror/core")).unwrap();
    write_repo(&sandbox.path("mirror/core"), "core", &builds("3-1", 1));
    assert_eq!(keep(), files(&["2-1", "3-1"]));
    let sent = sandbox.servers[0].sent.load(Ordering::Relaxed);
    assert_eq!(keep(), files(&["2-1", "3-1"]));
    assert!(
        sandbox.servers[0].sent.load(Ordering::Relaxed) - sent < 1000,
        "nothing kept downloads again"
    );

    let conf = sandbox.path("saferupdate.conf");
    fs::write(&conf, "[boot]\nwait_days = 9\n").unwrap();
    let sooner = Rules::with_overrides(&conf).unwrap();
    let record = update(&sandbox, &sooner).run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        record.installed,
        [
            installed("linux-test", Some("1-1"), "2-1"),
            installed("linux-test-module", Some("1-1"), "2-1"),
            installed("network-module", Some("1-1"), "2-1")
        ]
    );
    assert_eq!(keep(), files(&["3-1"]));
}

/// What goes wrong with a file kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Damage {
    Bytes,
    Signature,
    /// Its bytes, once all is planned and downloaded.
    BytesLate,
}

impl Damage {
    fn of(self, file: &Path) {
        if self == Self::Signature {
            fs::remove_file(format!("{}.sig", file.display())).unwrap();
        } else {
            let size = file.metadata().unwrap().len();
            fs::write(file, vec![0; size.try_into().unwrap()]).unwrap();
        }
    }
}

/// A set whose second version has waited while the third is offered, beside an
/// update of `tool`. The file of each of `parts` is damaged in turn: the set
/// stays, `tool` installs, and the file is kept no more. At the end, with
/// nothing damaged, `installs` do.
fn damage_each(
    set: impl Fn(u32) -> Vec<Pkg>,
    parts: &[&str],
    installs: &[(&str, &str)],
    damage: Damage,
) {
    let offer = |sandbox: &Sandbox, version: u32, age, tool: u32| {
        let dir = sandbox.path("mirror/core");
        let _ = fs::remove_dir_all(&dir);
        let set = set(version)
            .into_iter()
            .map(|part| part.built(days_ago(age)));
        let builds: Vec<Pkg> = set.chain([pkg("tool", &format!("{tool}-1"))]).collect();
        write_repo(&dir, "core", &builds);
        if damage == Damage::Signature {
            let files: Vec<PathBuf> = builds.iter().map(|pkg| dir.join(pkg.file_name())).collect();
            sign(&files);
        }
    };
    let options: &[&str] = match damage {
        Damage::Signature => &["SigLevel = PackageRequired"],
        _ => &[],
    };
    let sandbox = Machine::new()
        .installed(set(1).into_iter().chain([pkg("tool", "1-1")]))
        .mirror("core", [pkg("tool", "1-1")])
        .sandbox(&[None], options);
    let waiting = |days: u32| {
        let conf = sandbox.path("saferupdate.conf");
        let packages = r#"packages = ["nvidia-utils", "library"]"#;
        fs::write(&conf, format!("[boot]\nwait_days = {days}\n{packages}\n")).unwrap();
        Rules::with_overrides(&conf).unwrap()
    };
    let rules = waiting(14);
    for (version, age) in [(2, 10), (3, 1)] {
        offer(&sandbox, version, age, 1);
        update(&sandbox, &rules)
            .keep_waiting(Recorded::new().sources())
            .unwrap();
    }
    let rules = waiting(9);
    let kept = sandbox.target.kept();
    let whole: Vec<(PathBuf, Vec<u8>)> = fs::read_dir(&kept)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), fs::read(path).unwrap()))
        .collect();
    let restore = || {
        for (path, contents) in &whole {
            fs::write(path, contents).unwrap();
        }
    };

    for (tool, part) in (2..).zip(parts) {
        restore();
        offer(&sandbox, 3, 1, tool);
        let file = kept.join(format!("{part}-2-1-any.pkg.tar.zst"));
        let (sender, progress) = mpsc::channel();
        let late = (damage == Damage::BytesLate).then(|| file.clone());
        if late.is_none() {
            damage.of(&file);
        }
        let watcher = thread::spawn(move || {
            let mut late = late;
            for event in progress {
                if matches!(event, Progress::Step(Step::Checking))
                    && let Some(file) = late.take()
                {
                    damage.of(&file);
                }
            }
        });
        let record = update(&sandbox, &rules)
            .with_progress(sender)
            .run(Recorded::new().sources());
        watcher.join().unwrap();

        let case = format!("{part}, {damage:?}: {record:#?}");
        assert_eq!(record.outcome, Outcome::Installed, "{case}");
        let (before, now) = (format!("{}-1", tool - 1), format!("{tool}-1"));
        assert_eq!(
            record.installed,
            [installed("tool", Some(&before), &now)],
            "{case}"
        );
        assert_eq!(record.errors, Vec::<String>::new(), "{case}");
        assert!(!Kept::load(&kept).has(part, "2-1"), "{case}");
        assert!(!file.exists(), "{case}");
    }
    restore();
    let record = update(&sandbox, &rules).run(Recorded::new().sources());
    let all: Vec<_> = installs
        .iter()
        .map(|(name, version)| installed(name, Some("1-1"), version))
        .collect();
    assert_eq!(record.installed, all, "{record:#?}");
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_damaged_file_of_any_part_holds_its_set_and_nothing_else() {
    let _serial = installing();
    let graphics = |version: u32| {
        let full = format!("{version}-1");
        let pin = format!("nvidia-utils={version}");
        vec![
            pkg("lib32-nvidia-utils", &full).depends(&pin),
            pkg("linux-test", &full).kernel(),
            pkg("nvidia-open", &full)
                .depends("linux-test")
                .depends(&pin)
                .module(&format!("{full}-linux-test")),
            pkg("nvidia-utils", &full),
        ]
    };
    let parts = [
        "lib32-nvidia-utils",
        "linux-test",
        "nvidia-open",
        "nvidia-utils",
    ];
    // The program's new build needs the library's second.
    let library = |version: u32| {
        let program = pkg("program", &format!("{}-1", version.min(2)));
        vec![
            pkg("library", &format!("{version}-1")),
            program.depends(&format!("library={}", version.min(2))),
        ]
    };
    for damage in [Damage::Bytes, Damage::Signature, Damage::BytesLate] {
        damage_each(graphics, &parts, &parts.map(|part| (part, "2-1")), damage);
        let both = [("library", "2-1"), ("program", "2-1")];
        damage_each(library, &["library"], &both, damage);
    }
}

/// The build offered is damaged while it waits: it downloads again.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_damaged_file_still_offered_downloads_again() {
    let _serial = installing();
    let builds = |version: &str| {
        [
            pkg("linux-test", version).kernel().built(days_ago(1)),
            pkg("network-module", version)
                .depends("linux-test")
                .module(&format!("{version}-linux-test"))
                .built(days_ago(1)),
            pkg("tool", version),
        ]
    };
    for (part, other) in [
        ("linux-test", "network-module"),
        ("network-module", "linux-test"),
    ] {
        let sandbox = Machine::new()
            .installed(builds("1-1"))
            .mirror("core", builds("2-1"))
            .sandbox(&[None], &[]);
        let conf = sandbox.path("saferupdate.conf");
        fs::write(&conf, "[boot]\nwait_days = 0\n").unwrap();
        let rules = Rules::with_overrides(&conf).unwrap();
        let keep = || {
            update(&sandbox, &rules)
                .keep_waiting(Recorded::new().sources())
                .unwrap();
            Kept::load(&sandbox.target.kept())
        };
        keep();
        let file = format!("{part}-2-1-any.pkg.tar.zst");
        Damage::Bytes.of(&sandbox.target.kept().join(file));

        let run = || update(&sandbox, &rules).run(Recorded::new().sources());
        let record = run();
        assert_eq!(
            record.installed,
            [installed("tool", Some("1-1"), "2-1")],
            "{record:#?}"
        );
        assert!(!Kept::load(&sandbox.target.kept()).has(part, "2-1"));
        let kept = keep();
        assert!(kept.has(part, "2-1") && kept.has(other, "2-1"));
        let names: Vec<String> = run().installed.into_iter().map(|one| one.name).collect();
        assert_eq!(names, ["linux-test", "network-module"]);
    }
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_build_no_trusted_key_signed_is_not_kept() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("linux-test", "1-1").kernel()])
        .mirror(
            "core",
            [pkg("linux-test", "2-1").kernel().built(days_ago(1))],
        )
        .sandbox(&[None], &["RemoteFileSigLevel = Required"]);

    update(&sandbox, &Rules::default())
        .keep_waiting(Recorded::new().sources())
        .unwrap();

    let left = fs::read_dir(sandbox.target.kept()).unwrap().count();
    assert_eq!(left, 1, "only the list");
}

/// Nothing else waits, and the library installs without what its tool needs.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_archived_build_that_would_lack_a_library_is_left_out_and_the_rest_installs() {
    const LIBRARY: &str = "usr/lib/libQt6Core.so.6";
    let _serial = installing();
    let built = tempfile::tempdir().unwrap();
    let (without, with, tool) = build_qt(built.path());
    let machine = Machine::new()
        .installed([pkg("qt6-base", "1-1").file(LIBRARY, with.clone())])
        .mirror("core", [pkg("qt6-base", "2-1").file(LIBRARY, without)]);
    let archived = pkg("linux-test", "2-1")
        .kernel()
        .file("usr/lib/modules/2/build/tool", tool);
    let (sandbox, mut recorded) = walkback_to(&archived, machine, &[]);
    fs::create_dir_all(sandbox.root().join("usr/lib")).unwrap();
    fs::write(sandbox.root().join(LIBRARY), with).unwrap();

    let record = run(&sandbox, &mut recorded);

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("qt6-base").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("linux-test").as_deref(), Some("1-1"));
}

/// The signature level for files from elsewhere falls back to the one for
/// everything, as pacman has it, and here that requires a signature.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_archived_build_without_its_signature_does_not_install() {
    let _serial = installing();
    let (sandbox, mut recorded) = walkback(&["SigLevel = PackageRequired"]);

    let record = run(&sandbox, &mut recorded);

    assert_eq!(record.outcome, Outcome::Failed, "{record:#?}");
    assert_eq!(record.installed, []);
    assert_eq!(sandbox.installed("linux-test").as_deref(), Some("1-1"));
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_archived_build_signed_by_a_trusted_key_installs() {
    let _serial = installing();
    let (sandbox, mut recorded) = walkback(&["SigLevel = PackageRequired"]);
    let archived = sandbox.path("mirror/archive/linux-test-2-1-any.pkg.tar.zst");
    sign(&[archived]);

    let record = run(&sandbox, &mut recorded);

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("linux-test").as_deref(), Some("2-1"));
}

/// Logout Screen Plus 0.7.0 installed, its signed release 0.8.0 served
/// over HTTP under GitHub's paths, and an upgrade to what it depends on.
/// Temporary, with the rules' `[gateiron]`.
fn gateiron_release(options: &[&str], signer: &Signer) -> (Sandbox, Recorded) {
    const LATEST: &str = "https://github.com/GateIron/Logout-Screen-Plus/releases/latest/download/logout-screen-plus.pkg.tar.zst";
    const RELEASE: &str =
        "/GateIron/Logout-Screen-Plus/releases/download/v0.8.0/logout-screen-plus.pkg.tar.zst";
    let sandbox = Machine::new()
        .installed([
            pkg("logout-screen-plus", "0.7.0-1").depends("plasma-workspace"),
            pkg("plasma-workspace", "1-1"),
        ])
        .repo("extra", [pkg("plasma-workspace", "1-1")])
        .mirror("extra", [pkg("plasma-workspace", "2-1")])
        .sandbox(&[None], options);
    let package = pkg("logout-screen-plus", "0.8.0-1").depends("plasma-workspace>=2");
    let built = package.build();
    let file = sandbox.path(&format!("mirror{RELEASE}"));
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, &built).unwrap();
    fs::write(format!("{}.sig", file.display()), signer.sign(&built)).unwrap();
    let recorded = Recorded::new()
        .redirect(LATEST, &format!("https://github.com{RELEASE}"))
        .releases_served_by(&sandbox.servers[0].url());
    (sandbox, recorded)
}

/// Under the level pacman.conf ships for files it is handed, which checks
/// a signature it finds beside one against pacman's keyring.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_signed_gateiron_release_installs_with_the_upgrade() {
    let _serial = installing();
    let signer = Signer::new();
    let (sandbox, mut recorded) = gateiron_release(&["LocalFileSigLevel = Optional"], &signer);
    let rules = signer.rules();

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_follows_schema(&record);
    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        sandbox.installed("logout-screen-plus").as_deref(),
        Some("0.8.0-1")
    );
    assert_eq!(
        sandbox.installed("plasma-workspace").as_deref(),
        Some("2-1")
    );
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_package_is_told_of_once_however_many_files_it_has() {
    let _serial = installing();
    // Noise, which stays its size in the package: libalpm tells how far it
    // is by that, and is at 0 percent for as long as its first read lasts.
    let mut noise = 1_u32;
    let large = (0..1000).fold(pkg("editor", "2-1"), |editor, file| {
        let contents = (0..8192).flat_map(|_| {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            noise.to_le_bytes()
        });
        editor.file(&format!("usr/share/editor/{file}"), contents.collect())
    });
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1"), pkg("tool", "1-1")])
        .repo("extra", [pkg("editor", "1-1"), pkg("tool", "1-1")])
        .mirror("extra", [large, pkg("tool", "2-1")])
        .sandbox(&[None], &[]);
    let (sender, progress) = mpsc::channel();
    let rules = Rules::default();

    let record = update(&sandbox, &rules)
        .with_progress(sender)
        .run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let told: Vec<(String, usize)> = progress
        .iter()
        .filter_map(|event| match event {
            Progress::Package { name, done, .. } => Some((name, done)),
            _ => None,
        })
        .collect();
    assert_eq!(told, [("editor".to_owned(), 1), ("tool".to_owned(), 2)]);
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn the_record_says_why_an_update_picked_was_left_out() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1"), pkg("tool", "1-1")])
        .repo("extra", [pkg("editor", "1-1"), pkg("tool", "1-1")])
        .mirror(
            "extra",
            [pkg("editor", "2-1"), pkg("tool", "2-1").depends("gone")],
        )
        .sandbox(&[None], &[]);
    let picks = ["editor", "tool"].map(|name| Pick {
        name: name.to_owned(),
        version: "2-1".to_owned(),
        reasons: Vec::new(),
        provider: None,
    });
    let rules = Rules::default();

    let record = update(&sandbox, &rules)
        .with_picks(picks.to_vec())
        .run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let [why] = &record.errors[..] else {
        panic!("one was left out: {record:#?}");
    };
    assert!(why.starts_with("tool 2-1 was left out: "), "{why}");
}

const ITSELF: &str = "https://github.com/GateIron/SaferUpdate-for-CachyOS/releases/latest/download/saferupdate.pkg.tar.zst";

/// SaferUpdate 1.0 installed beside an editor with an update, and its
/// release 1.1, signed by `signer`, as `package` makes it.
fn itself(package: &Pkg, signer: &Signer) -> (Sandbox, Recorded) {
    itself_on(Machine::new(), &[], package, signer)
}

/// The same on `machine`, with pacman's `options`.
fn itself_on(
    machine: Machine,
    options: &[&str],
    package: &Pkg,
    signer: &Signer,
) -> (Sandbox, Recorded) {
    const RELEASE: &str = "https://github.com/GateIron/SaferUpdate-for-CachyOS/releases/download/v1.1/saferupdate.pkg.tar.zst";
    let sandbox = machine
        .installed([pkg("saferupdate", "1.0-1"), pkg("editor", "1-1")])
        .repo("extra", [pkg("editor", "1-1")])
        .mirror("extra", [pkg("editor", "2-1")])
        .sandbox(
            &[None],
            &[&["LocalFileSigLevel = Optional"], options].concat(),
        );
    let built = package.build();
    let recorded = Recorded::new()
        .redirect(ITSELF, RELEASE)
        .release_file(RELEASE, built.clone())
        .release_file(&format!("{RELEASE}.sig"), signer.sign(&built));
    (sandbox, recorded)
}

fn saferupdate() -> Pkg {
    pkg("saferupdate", "1.1-1").depends("editor")
}

#[test]
fn its_own_newer_release_is_found_and_not_downloaded_to_look() {
    let signer = Signer::new();
    let (sandbox, mut recorded) = itself(&saferupdate(), &signer);
    let rules = signer.rules();

    let found = update(&sandbox, &rules).newer_itself(&mut recorded.releases);

    assert_eq!(found.unwrap().unwrap().version(), "1.1");
    assert_eq!(recorded.releases.downloads, 0);
}

#[test]
fn it_does_not_update_itself_where_something_else_decides_that() {
    let signer = Signer::new();
    let rules = signer.rules();
    let in_a_repository = Machine::new()
        .repo("cachyos", [pkg("saferupdate", "1.0-1")])
        .mirror("cachyos", [pkg("saferupdate", "1.0-1")]);
    for (machine, options) in [
        (in_a_repository, &[][..]),
        (Machine::new(), &["IgnorePkg = saferupdate"]),
    ] {
        let (sandbox, mut recorded) = itself_on(machine, options, &saferupdate(), &signer);
        let found = update(&sandbox, &rules).newer_itself(&mut recorded.releases);
        assert_eq!(found.unwrap(), None);
    }

    let (sandbox, mut recorded) = itself(&saferupdate(), &signer);
    fs::create_dir_all(&sandbox.target.state_dir).unwrap();
    fs::write(sandbox.target.state_dir.join("installing.json"), "{}").unwrap();
    let found = update(&sandbox, &rules).newer_itself(&mut recorded.releases);
    assert_eq!(
        found.unwrap(),
        None,
        "an update cut short is finished first"
    );
}

/// What an update would refuse to start on, it says itself.
#[test]
fn it_does_not_update_itself_on_a_low_battery() {
    let signer = Signer::new();
    let (sandbox, mut recorded) = itself(&saferupdate(), &signer);
    let battery = sandbox.target.power_supplies.join("BAT0");
    fs::create_dir_all(&battery).unwrap();
    fs::write(battery.join("type"), "Battery\n").unwrap();
    fs::write(battery.join("capacity"), "12\n").unwrap();

    let found = update(&sandbox, &signer.rules()).newer_itself(&mut recorded.releases);

    assert_eq!(found.unwrap(), None);
}

#[test]
fn its_release_is_not_offered_where_no_signature_on_it_could_count() {
    let signer = Signer::new();
    let required = &["LocalFileSigLevel = Required"];
    let (sandbox, mut recorded) = itself_on(Machine::new(), required, &saferupdate(), &signer);

    let found = update(&sandbox, &signer.rules()).newer_itself(&mut recorded.releases);

    let why = Unsigned::KeyringRequired.to_string();
    assert_eq!(found.unwrap_err().to_string(), why);
    assert_eq!(recorded.releases.downloads, 0);
}

/// Another run may have installed it, or a newer one, since it was found.
#[test]
fn a_release_no_longer_newer_than_what_is_installed_is_left() {
    let signer = Signer::new();
    let (sandbox, mut recorded) = itself(&saferupdate(), &signer);
    let release = update(&sandbox, &signer.rules())
        .newer_itself(&mut recorded.releases)
        .unwrap()
        .unwrap();

    for installed in ["1.1-1", "1.2-1"] {
        let machine = Machine::new().installed([pkg("saferupdate", installed)]);
        let sandbox = machine.sandbox(&[None], &["LocalFileSigLevel = Optional"]);
        let rules = signer.rules();
        let updated = update(&sandbox, &rules).update_itself(&release, &mut recorded.releases);
        assert!(!updated.unwrap(), "{installed}");
    }
    assert_eq!(recorded.releases.downloads, 0);
}

/// Built on a newer library than the machine has.
#[test]
fn its_release_waits_for_what_it_lacks() {
    let signer = Signer::new();
    let built = tempfile::tempdir().unwrap();
    let (old_qt, _, viewer) = build_qt(built.path());
    let qt = "usr/lib/libQt6Core.so.6";
    let machine = Machine::new().installed([pkg("qt6-base", "1-1").file(qt, old_qt.clone())]);
    let release = saferupdate().file("usr/bin/saferupdate-tray", viewer);
    let (sandbox, mut recorded) = itself_on(machine, &[], &release, &signer);
    fs::create_dir_all(sandbox.root().join("usr/lib")).unwrap();
    fs::write(sandbox.root().join(qt), old_qt).unwrap();
    let rules = signer.rules();
    let update = update(&sandbox, &rules);
    let release = update
        .newer_itself(&mut recorded.releases)
        .unwrap()
        .unwrap();

    let refused = update.update_itself(&release, &mut recorded.releases);

    let why = refused.unwrap_err().to_string();
    assert!(why.contains("libQt6Core.so.6"), "{why}");
}

/// A pacman's version, which is its library's, a program that links that, and
/// the library.
type Alpm = (u32, Vec<u8>, Vec<u8>);

/// The pacman this is built with, and the next one.
fn alpms() -> &'static [Alpm; 2] {
    static ALPMS: LazyLock<[Alpm; 2]> = LazyLock::new(|| {
        let version: u32 = alpm::version().split('.').next().unwrap().parse().unwrap();
        [version, version + 1].map(|version| {
            let (program, mut libraries) = support::program_linking(&["alpm"], version);
            (version, program, libraries.remove(0))
        })
    });
    &ALPMS
}

/// SaferUpdate `version`, built with that pacman's library.
fn saferupdate_with((_, program, _): &Alpm, version: &str) -> Pkg {
    pkg("saferupdate", version).file("usr/bin/saferupdate", program.clone())
}

fn pacman((version, _, library): &Alpm) -> Pkg {
    pkg("pacman", &format!("{version}-1"))
        .provides(&format!("libalpm.so={version}-64"))
        .file(&format!("usr/lib/libalpm.so.{version}"), library.clone())
}

/// SaferUpdate `installed` with the old pacman on `machine`, and its release
/// 1.1, for the next pacman, with `old` as its build for the old one.
fn itself_between_pacmans(
    machine: Machine,
    installed: &str,
    old: Option<(&Pkg, &Signer)>,
    signer: &Signer,
) -> (Sandbox, Recorded) {
    const RELEASE: &str =
        "https://github.com/GateIron/SaferUpdate-for-CachyOS/releases/download/v1.1/saferupdate";
    let [now, next] = alpms();
    let sandbox = machine
        .installed([saferupdate_with(now, installed), pacman(now)])
        .repo("core", [pacman(now)])
        .mirror("core", [pacman(next)])
        .sandbox(&[None], &["LocalFileSigLevel = Optional"]);
    let (version, program, library) = now;
    for (file, contents) in [
        ("usr/bin/saferupdate".to_owned(), program),
        (format!("usr/lib/libalpm.so.{version}"), library),
    ] {
        let path = sandbox.root().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let newest = saferupdate_with(next, "1.1-1");
    let newest = (format!("{RELEASE}.pkg.tar.zst"), &newest, signer);
    let old = old.map(|(package, signer)| {
        let url = format!("{RELEASE}-libalpm{version}.pkg.tar.zst");
        (url, package, signer)
    });
    let mut recorded = Recorded::new().redirect(ITSELF, &newest.0);
    for (url, package, signer) in [newest].into_iter().chain(old) {
        let built = package.build();
        recorded = recorded
            .release_file(&format!("{url}.sig"), signer.sign(&built))
            .release_file(&url, built);
    }
    (sandbox, recorded)
}

/// Its build for the old one installs only if all that a release has to be
/// holds for it too, and the release can take its place later.
#[test]
fn its_release_for_the_next_pacman_waits_without_a_build_for_this_one() {
    let (signer, stranger) = (Signer::new(), Signer::new());
    let [now, next] = alpms();
    let old = saferupdate_with(now, "1.1-0.1");
    let needs_next = saferupdate_with(next, "1.1-0.1");
    let older = saferupdate_with(now, "1.0-0.1");
    let never_replaced = saferupdate_with(now, "1.1-1");
    for (installed, build, goes) in [
        ("1.0-1", Some((&old, &signer)), true),
        ("1.0-1", None, false),
        ("1.0-1", Some((&old, &stranger)), false),
        ("1.0-1", Some((&needs_next, &signer)), false),
        ("1.0-1", Some((&older, &signer)), false),
        ("1.0-1", Some((&never_replaced, &signer)), false),
        ("1.1-0.1", Some((&old, &signer)), false),
    ] {
        let (sandbox, mut recorded) =
            itself_between_pacmans(Machine::new(), installed, build, &signer);
        let rules = signer.rules();
        let update = update(&sandbox, &rules);
        let release = recorded.releases.latest(ITSELF).unwrap();
        // What is kept is looked at whole before it is offered.
        recorded.releases.download(&release).unwrap();

        let found = update.newer_itself(&mut recorded.releases);

        if goes {
            assert_eq!(found.unwrap(), Some(release));
        } else {
            let why = found.unwrap_err().to_string();
            assert!(why.contains(&format!("libalpm.so.{}", next.0)), "{why}");
        }
    }
}

/// `helper`, which cannot be built for the next pacman, keeps the old one, until
/// a fix for a flaw under attack goes without it.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn it_updates_itself_beside_an_old_pacman_and_then_moves_to_the_next_with_it() {
    let _serial = installing();
    let signer = Signer::new();
    let [now, next] = alpms();
    let helper = pkg("helper", "1-1").depends(&format!("libalpm.so={}-64", now.0));
    let old = saferupdate_with(now, "1.1-0.1");
    let machine = Machine::new().installed([helper]);
    let (sandbox, recorded) =
        itself_between_pacmans(machine, "1.0-1", Some((&old, &signer)), &signer);
    let mut recorded = recorded.in_aur("helper", "1-1", &[], &["gone"]);
    let rules = signer.rules();
    let update = update(&sandbox, &rules);
    let versions = || ["saferupdate", "pacman"].map(|name| sandbox.installed(name).unwrap());
    let release = update
        .newer_itself(&mut recorded.releases)
        .unwrap()
        .unwrap();

    let updated = update.update_itself(&release, &mut recorded.releases);

    assert!(updated.unwrap());
    let [old, new] = [now, next].map(|(version, ..)| format!("{version}-1"));
    let before = ["1.1-0.1", &old];
    assert_eq!(versions(), before);
    update.newer_itself(&mut recorded.releases).unwrap_err();
    let record = update.run(recorded.sources());
    assert_eq!(record.errors, Vec::<String>::new());
    assert_eq!(versions(), before);

    let mut recorded = recorded.flaw("CVE-2026-1", true, "pacman", &old, &new);
    let record = update.run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(versions(), ["1.1-1", &new]);
    let with_it = transaction_of(&sandbox, "upgraded saferupdate (1.1-0.1 -> 1.1-1)");
    assert!(
        with_it
            .iter()
            .any(|line| line.starts_with("upgraded pacman")),
        "{with_it:#?}"
    );
}

/// Told once, by the download that found it, and not each time a window
/// opens.
#[test]
fn its_release_that_has_to_wait_is_not_offered_once_it_is_kept() {
    let signer = Signer::new();
    let rules = signer.rules();
    let needs_more = saferupdate().depends("editor>=2");
    let other = Signer::new();
    for (package, signed_by, why) in [
        (needs_more, &signer, "it needs editor>=2"),
        (
            saferupdate(),
            &other,
            "its release is not signed with GateIron's key",
        ),
    ] {
        let (sandbox, mut recorded) = itself(&package, signed_by);
        let update = update(&sandbox, &rules);
        let release = update
            .newer_itself(&mut recorded.releases)
            .unwrap()
            .unwrap();

        let refused = update.update_itself(&release, &mut recorded.releases);

        assert_eq!(refused.unwrap_err().to_string(), why);
        assert_eq!(sandbox.installed("saferupdate").as_deref(), Some("1.0-1"));
        if recorded.releases.kept().is_empty() {
            continue;
        }
        let again = update.newer_itself(&mut recorded.releases);
        assert_eq!(again.unwrap_err().to_string(), why);
    }
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn it_updates_itself_and_nothing_else() {
    let _serial = installing();
    let signer = Signer::new();
    let (sandbox, mut recorded) = itself(&saferupdate(), &signer);
    let rules = signer.rules();
    let update = update(&sandbox, &rules);
    let release = update
        .newer_itself(&mut recorded.releases)
        .unwrap()
        .unwrap();

    let updated = update.update_itself(&release, &mut recorded.releases);
    assert!(updated.unwrap());

    assert_eq!(sandbox.installed("saferupdate").as_deref(), Some("1.1-1"));
    assert!(!sandbox.installed_as_dependency("saferupdate"));
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
    assert!(!sandbox.target.last_run().exists());
    assert!(!sandbox.target.state_dir.join("installing.json").exists());
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
    let again = update.newer_itself(&mut recorded.releases);
    assert_eq!(again.unwrap(), None);

    let record = update.run(recorded.sources());
    assert_eq!(record.installed, [installed("editor", Some("1-1"), "2-1")]);
}

/// GateIron's key vouches for the release, and pacman's policy for files
/// it is handed still applies: where that wants a signature its own
/// keyring trusts, the release waits and the rest of the update installs.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_gateiron_release_waits_where_pacman_requires_signed_files() {
    let _serial = installing();
    let signer = Signer::new();
    let (sandbox, mut recorded) =
        gateiron_release(&["LocalFileSigLevel = PackageRequired"], &signer);
    let rules = signer.rules();

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_follows_schema(&record);
    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        record.installed,
        [installed("plasma-workspace", Some("1-1"), "2-1")]
    );
    assert!(
        matches!(
            record.held[0].reason,
            HoldReason::UnsignedRelease {
                problem: Unsigned::KeyringRequired
            }
        ),
        "{record:#?}"
    );
    assert_eq!(
        sandbox.installed("logout-screen-plus").as_deref(),
        Some("0.7.0-1")
    );
    assert_eq!(
        sandbox.installed("plasma-workspace").as_deref(),
        Some("2-1")
    );
}

/// Signs `files` with a key made here, which the sandboxes' keyring trusts.
fn sign(files: &[PathBuf]) {
    let keyring = keyring(Path::new(""));
    let home = keyring.with_file_name("signer");
    for dir in [&keyring, &home] {
        fs::create_dir_all(dir).unwrap();
        fs::set_permissions(dir, PermissionsExt::from_mode(0o700)).unwrap();
    }
    let uid = "SaferUpdate Tests <tests@saferupdate.invalid>";
    let gpg = |args: &[&str]| {
        let status = Command::new("gpg")
            .arg("--homedir")
            .arg(&home)
            .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", ""])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "gpg {args:?}");
    };
    let pacman_key = |args: &[&str]| {
        let status = Command::new("pacman-key")
            .arg("--gpgdir")
            .arg(&keyring)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "pacman-key {args:?}");
    };
    let key = home.join("signer.asc");
    if !key.exists() {
        gpg(&["--quick-gen-key", uid, "ed25519", "sign", "never"]);
        gpg(&[
            "--armor",
            "--output",
            key.to_str().unwrap(),
            "--export",
            uid,
        ]);
        pacman_key(&["--init"]);
        pacman_key(&["--add", key.to_str().unwrap()]);
        pacman_key(&["--lsign-key", "tests@saferupdate.invalid"]);
    }
    for file in files {
        let signature = format!("{}.sig", file.display());
        gpg(&[
            "--detach-sign",
            "--output",
            &signature,
            file.to_str().unwrap(),
        ]);
    }
    for home in [&home, &keyring] {
        let _ = Command::new("gpgconf")
            .arg("--homedir")
            .arg(home)
            .args(["--kill", "all"])
            .status();
    }
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_program_built_on_a_newer_library_than_stays_waits_and_the_rest_installs() {
    let _serial = installing();
    let built = tempfile::tempdir().unwrap();
    let (old_qt, new_qt, viewer) = build_qt(built.path());
    let sandbox = Machine::new()
        .installed([
            pkg("editor", "1-1"),
            pkg("qt6-base", "1-1").file("usr/lib/libQt6Core.so.6", old_qt.clone()),
            pkg("viewer", "1-1"),
            pkg("legacy", "1-1"),
            pkg("bindings", "1-1"),
            pkg("script", "1-1"),
        ])
        .mirror(
            "core",
            [
                pkg("editor", "2-1"),
                pkg("qt6-base", "2-1").file("usr/lib/libQt6Core.so.6", new_qt),
                pkg("viewer", "2-1")
                    .depends("qt6-base")
                    .file("usr/bin/viewer", viewer),
                pkg("legacy", "1-1"),
                // Only a person can approve removing the other.
                pkg("bindings", "2-1").conflicts("legacy"),
                pkg("script", "2-1").depends("bindings"),
            ],
        )
        .ignoring("qt6-base")
        .sandbox(&[None], &[]);
    fs::create_dir_all(sandbox.root().join("usr/lib")).unwrap();
    fs::write(sandbox.root().join("usr/lib/libQt6Core.so.6"), old_qt).unwrap();

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("viewer").as_deref(), Some("1-1"));
    assert_eq!(sandbox.installed("script").as_deref(), Some("1-1"));
    for (name, library) in [("viewer", "qt6-base"), ("script", "bindings")] {
        let waits = record.held.iter().find(|held| held.name == name);
        assert_eq!(
            waits.map(|held| &held.reason),
            Some(&HoldReason::DependsOnHeld {
                waits_for: library.to_owned(),
                dependency: format!("{library}>1-1"),
            })
        );
    }
}

/// Builds a Qt library as installed, the newer one it waits for, and a
/// program built on the newer one.
fn build_qt(dir: &Path) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let cc = |args: &[&str]| {
        let status = Command::new("cc")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "cc {args:?}");
    };
    fs::write(dir.join("old.c"), "int qt_old(void){return 1;}").unwrap();
    fs::write(dir.join("old.map"), "Qt_6.8 { qt_old; };").unwrap();
    fs::write(
        dir.join("new.c"),
        "int qt_old(void){return 1;} int qt_new(void){return 2;}",
    )
    .unwrap();
    fs::write(
        dir.join("new.map"),
        "Qt_6.8 { qt_old; }; Qt_6.9 { qt_new; } Qt_6.8;",
    )
    .unwrap();
    fs::write(
        dir.join("viewer.c"),
        "int qt_new(void); int main(void){return qt_new();}",
    )
    .unwrap();
    for build in ["old", "new"] {
        fs::create_dir_all(dir.join(build)).unwrap();
        cc(&[
            "-shared",
            "-fPIC",
            "-Wl,-soname,libQt6Core.so.6",
            &format!("-Wl,--version-script={build}.map"),
            "-o",
            &format!("{build}/libQt6Core.so.6"),
            &format!("{build}.c"),
        ]);
    }
    cc(&["-o", "viewer", "viewer.c", "-Lnew", "-l:libQt6Core.so.6"]);
    let read = |path: &str| fs::read(dir.join(path)).unwrap();
    (
        read("old/libQt6Core.so.6"),
        read("new/libQt6Core.so.6"),
        read("viewer"),
    )
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_update_with_no_room_is_refused() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("huge", "1-1")])
        .mirror("core", [pkg("huge", "2-1").claiming(1 << 60)])
        .sandbox(&[None], &[]);

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Refused, "{record:#?}");
    assert!(record.errors[0].contains("free"), "{:?}", record.errors);
    assert_eq!(sandbox.installed("huge").as_deref(), Some("1-1"));
    assert!(
        fs::read_dir(sandbox.path("cache"))
            .unwrap()
            .next()
            .is_none(),
        "nothing was downloaded"
    );
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_plan_downloads_and_changes_nothing() {
    let _serial = installing();
    let sandbox = editor_machine().sandbox(&[None], &[]);
    let system_sync = sandbox.system_sync();
    let rules = Rules::default();

    let plan = update(&sandbox, &rules)
        .plan(Recorded::new().sources())
        .unwrap();

    assert_eq!(support::installs(&plan, "editor").version, "2-1");
    assert_eq!(sandbox.system_sync(), system_sync);
    assert!(
        fs::read_dir(sandbox.path("cache"))
            .unwrap()
            .next()
            .is_none()
    );
    assert!(!sandbox.target.last_run().exists());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn the_mirror_test_finds_the_faster_mirror() {
    let _serial = installing();
    let packages: Vec<support::Pkg> = (1..=4)
        .map(|n| pkg(&format!("data{n}"), "2-1").payload(2_200_000))
        .collect();
    let sandbox = Machine::new()
        .installed((1..=4).map(|n| pkg(&format!("data{n}"), "1-1")))
        .mirror("core", packages)
        .sandbox(&[Some(500_000), None], &[]);
    let rules = Rules::default();
    let update = update(&sandbox, &rules);

    let report = update.test_mirrors(Recorded::new().sources()).unwrap();

    let slow = format!("{}/core", sandbox.servers[0].url());
    let fast = format!("{}/core", sandbox.servers[1].url());
    let servers: Vec<&str> = report
        .tests
        .iter()
        .map(|(server, _)| server.as_str())
        .collect();
    assert_eq!(servers, [slow.as_str(), fast.as_str(), slow.as_str()]);
    assert!(report.tests[1].1 > 2 * report.tests[0].1, "{report:?}");
    assert_eq!(report.chosen.as_deref(), Some(fast.as_str()));
    assert!(sandbox.path("state/download-speeds.json").exists());

    // What the test downloaded would not be downloaded again.
    fs::remove_dir_all(sandbox.path("cache")).unwrap();
    fs::create_dir(sandbox.path("cache")).unwrap();
    let report = update.test_mirrors(Recorded::new().sources()).unwrap();
    assert_eq!(report.tests[0].0, fast, "the next test starts on it");
}

#[test]
fn a_snapshot_started_from_the_boot_menu_is_refused() {
    let _serial = serially();
    let sandbox = editor_machine().sandbox(&[], &[]);
    fs::write(
        &sandbox.target.mountinfo,
        "25 1 0:25 /@/.snapshots/12/snapshot / ro shared:1 - btrfs /dev/vda2 ro\n",
    )
    .unwrap();
    let rules = Rules::default();

    let record = update(&sandbox, &rules).run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::Refused);
    assert!(
        record.errors[0].contains("snapshot 12")
            && record.errors[0].contains("limine-snapper-restore"),
        "{:?}",
        record.errors
    );
    assert_follows_schema(&record);
}

#[test]
fn a_battery_below_the_minimum_is_refused() {
    let _serial = serially();
    let sandbox = editor_machine().sandbox(&[], &[]);
    let battery = sandbox.target.power_supplies.join("BAT0");
    fs::create_dir_all(&battery).unwrap();
    fs::write(battery.join("type"), "Battery\n").unwrap();
    fs::write(battery.join("capacity"), "12\n").unwrap();
    let rules = Rules::default();

    let record = update(&sandbox, &rules).run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::Refused);
    assert!(record.errors[0].contains("12%"), "{:?}", record.errors);
}

#[test]
fn a_download_command_libalpm_cannot_run_is_refused() {
    let _serial = serially();
    let sandbox = editor_machine().sandbox(&[], &["XferCommand = /usr/bin/curl -o %o %u"]);
    let rules = Rules::default();

    let record = update(&sandbox, &rules).run(Recorded::new().sources());

    assert_eq!(record.outcome, Outcome::Refused);
    assert!(
        record.errors[0].contains("XferCommand"),
        "{:?}",
        record.errors
    );
    assert_follows_schema(&record);
}

// --- Updates from the AUR, built by makepkg as the build account.

/// The build account, made in the container as the package's sysusers
/// file makes it.
fn build_account(sandbox: &Sandbox) {
    let home = sandbox.target.state_dir.join("build");
    let made = Command::new("useradd")
        .args(["--system", "--shell", "/usr/bin/nologin", "--home-dir"])
        .arg(&home)
        .arg(&sandbox.target.build_account)
        .status()
        .unwrap();
    // 9: it is there from an earlier test.
    assert!(matches!(made.code(), Some(0 | 9)), "{made}");
    // As in /var/lib, the account can reach its own directory.
    for dir in [sandbox.dir.path(), &sandbox.target.state_dir] {
        fs::create_dir_all(dir).unwrap();
        fs::set_permissions(dir, PermissionsExt::from_mode(0o755)).unwrap();
    }
}

/// An AUR of one git repository, `app`, whose .SRCINFO says `listed` and
/// whose PKGBUILD builds `version` running `build`, which `sandbox` clones
/// from.
fn local_aur(sandbox: &mut Sandbox, listed: &str, version: &str, build: &str) -> tempfile::TempDir {
    let aur = empty_aur(sandbox);
    in_local_aur(aur.path(), "app", listed, version, build);
    aur
}

fn empty_aur(sandbox: &mut Sandbox) -> tempfile::TempDir {
    let aur = tempfile::tempdir().unwrap();
    fs::set_permissions(aur.path(), PermissionsExt::from_mode(0o755)).unwrap();
    sandbox.target.aur_git = Some(format!("file://{}", aur.path().display()));
    aur
}

/// Adds to the AUR at `aur` the git repository `name`, whose .SRCINFO says
/// `listed` and whose PKGBUILD builds `version` running `build`.
fn in_local_aur(aur: &Path, name: &str, listed: &str, version: &str, build: &str) {
    let functions = format!(
        "build() {{\n  {build}\n}}\n\
         package() {{\n  install -Dm0644 /dev/null \"$pkgdir/usr/share/{name}/$pkgver\"\n}}\n"
    );
    in_local_aur_with(aur, name, listed, version, &functions);
}

/// The same, with `rest` as all of the PKGBUILD but what every one has.
fn in_local_aur_with(aur: &Path, name: &str, listed: &str, version: &str, rest: &str) {
    let repo = aur.join(format!("{name}.git"));
    fs::create_dir(&repo).unwrap();
    let split = |version: &str| {
        let (ver, rel) = version.rsplit_once('-').unwrap();
        (ver.to_owned(), rel.to_owned())
    };
    let (pkgver, pkgrel) = split(version);
    let (listed_ver, listed_rel) = split(listed);
    fs::write(
        repo.join("PKGBUILD"),
        format!(
            "pkgname={name}\npkgver={pkgver}\npkgrel={pkgrel}\narch=(any)\nlicense=(MIT)\n{rest}"
        ),
    )
    .unwrap();
    fs::write(
        repo.join(".SRCINFO"),
        format!(
            "pkgbase = {name}\n\tpkgver = {listed_ver}\n\tpkgrel = {listed_rel}\n\tarch = any\n\n\
             pkgname = {name}\n"
        ),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let ran = Command::new("git")
            .args([
                "-c",
                "user.name=AUR",
                "-c",
                "user.email=aur@localhost",
                "-C",
            ])
            .arg(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(ran.success());
    };
    git(&["init", "--quiet"]);
    git(&["add", "PKGBUILD", ".SRCINFO"]);
    git(&["commit", "--quiet", "-m", name]);
    // git serves a repository only to its owner unless told otherwise.
    let owned = Command::new("chown")
        .args(["-R", "saferupdate-build:"])
        .arg(&repo)
        .status()
        .unwrap();
    assert!(owned.success());
}

/// The editor machine, with `app` 1-1 from the AUR installed, offered at
/// 2-1 there.
fn aur_sandbox() -> (Sandbox, Recorded) {
    let sandbox = editor_machine()
        .installed([pkg("app", "1-1")])
        .sandbox(&[None], &[]);
    build_account(&sandbox);
    let recorded = Recorded::new().in_aur("app", "2-1", &[], &[]);
    (sandbox, recorded)
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_plan_gives_the_size_an_update_from_the_aur_was_found_to_download() {
    let _serial = installing();
    let (sandbox, recorded) = aur_sandbox();
    let mut recorded = recorded.pushed("app", 5);
    let rules = Rules::default();
    let sizes = sandbox.target.aur_sizes();
    let mut size_when_kept_for = |last_modified: i64| {
        let kept =
            format!(r#"{{"app": {{"last_modified": {last_modified}, "size": 4096, "at": 0}}}}"#);
        fs::write(&sizes, kept).unwrap();
        let plan = update(&sandbox, &rules).plan(recorded.sources()).unwrap();
        plan.foreign()[0].update.size
    };

    assert_eq!(size_when_kept_for(5), Some(4_096));
    assert_eq!(size_when_kept_for(4), None);
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_update_from_the_aur_builds_as_its_account_after_the_rest() {
    let _serial = installing();
    let (mut sandbox, mut recorded) = aur_sandbox();
    let rules = Rules::default();
    let _aur = local_aur(
        &mut sandbox,
        "2-1",
        "2-1",
        "test \"$(id -un)\" = saferupdate-build",
    );
    let since = days_ago(20);
    let maintainers = sandbox.target.maintainers();
    fs::create_dir_all(maintainers.parent().unwrap()).unwrap();
    fs::write(
        &maintainers,
        format!(r#"{{"packages": {{"app": {{"maintainer": "before", "version": "1-1", "changed": {{"maintainer": "{MAINTAINER}", "since": {since}}}}}}}}}"#),
    )
    .unwrap();

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_follows_schema(&record);
    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        record.installed,
        [
            installed("app", Some("1-1"), "2-1"),
            installed("editor", Some("1-1"), "2-1"),
            installed("libnew", None, "1-1"),
        ]
    );
    let log = sandbox.alpm_log();
    let at = |event: &str| log.iter().position(|line| line.starts_with(event));
    assert!(at("upgraded editor") < at("upgraded app"), "{log:#?}");
    assert!(sandbox.root().join("usr/share/app/2").exists());
    let seen = saferupdate_core::sources::Maintainers::load(&sandbox.target.maintainers());
    assert_eq!(
        seen.packages["app"].version, "2-1",
        "seen with what was built"
    );
    assert_eq!(
        (
            seen.packages["app"].probation,
            seen.packages["app"].changed_hands
        ),
        (Some(since), Some(true)),
        "on probation from when it changed hands"
    );
    // What changed in the build is kept for a person to review.
    assert_eq!(record.reviews.len(), 1, "{record:#?}");
    assert_eq!(record.reviews[0].name, "app");
    let changes = fs::read_to_string(&record.reviews[0].changes).unwrap();
    assert!(changes.contains("+pkgver=2"), "{changes}");
    assert!(!changes.contains(".SRCINFO"), "{changes}");
}

/// `app`'s update needs `helper`, new from the AUR and waiting since `since`;
/// with the approval a person would give it. makepkg checks what a PKGBUILD
/// depends on against the container's own system, not the sandbox's, so
/// `app`'s leaves `helper` out: the AUR's answer is what orders the builds.
fn needing_helper(
    depends: &[&str],
    make_depends: &[&str],
    since: i64,
) -> (Sandbox, Recorded, Held, tempfile::TempDir) {
    let (mut sandbox, _) = aur_sandbox();
    let recorded = Recorded::new()
        .in_aur("app", "2-1", depends, make_depends)
        .in_aur("helper", "1-1", &[], &[]);
    let aur = empty_aur(&mut sandbox);
    in_local_aur(aur.path(), "app", "2-1", "2-1", "true");
    in_local_aur(aur.path(), "helper", "1-1", "1-1", "true");
    let record = sandbox.target.maintainers();
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(
        &record,
        format!(r#"{{"packages": {{}}, "new": {{"helper": {{"maintainer": "{MAINTAINER}", "since": {since}, "changed_hands": true}}}}}}"#),
    )
    .unwrap();
    let approved = Held {
        name: "helper".to_owned(),
        version: "1-1".to_owned(),
        reason: HoldReason::NewFromAur {
            need: Need {
                dependency: "helper".to_owned(),
                needed_by: "app".to_owned(),
            },
            alternatives: Vec::new(),
            qualifies: since + i64::from(Rules::default().aur_wait_days()) * 86_400,
        },
    };
    (sandbox, recorded, approved, aur)
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_approved_new_dependency_builds_and_installs_first_as_a_dependency() {
    let _serial = installing();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let since = i64::try_from(now).unwrap();
    let (sandbox, mut recorded, approved, _aur) = needing_helper(&["helper"], &[], since);
    let rules = Rules::default();

    let record = update(&sandbox, &rules)
        .with_approved(vec![approved])
        .run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let log = sandbox.alpm_log();
    let at = |event: &str| log.iter().position(|line| line.starts_with(event));
    assert!(at("installed helper").is_some(), "{log:#?}");
    assert!(at("installed helper") < at("upgraded app"), "{log:#?}");
    assert!(sandbox.installed_as_dependency("helper"));
    assert!(
        record.installed.contains(&installed("helper", None, "1-1")),
        "{record:#?}"
    );
    let kept = Maintainers::load(&sandbox.target.maintainers());
    let helper = &kept.packages["helper"];
    assert_eq!(
        (helper.probation, helper.changed_hands),
        (Some(since), Some(true)),
        "on probation from when it changed hands as it waited: {kept:#?}"
    );
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_new_package_only_building_needed_is_removed_after() {
    let _serial = installing();
    let (sandbox, mut recorded, _, _aur) = needing_helper(&[], &["helper"], 0);
    let rules = Rules::default();

    // It has waited long since, so it installs by itself.
    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let log = sandbox.alpm_log();
    let at = |event: &str| log.iter().position(|line| line.starts_with(event));
    assert!(at("installed helper") < at("upgraded app"), "{log:#?}");
    assert!(at("upgraded app") < at("removed helper"), "{log:#?}");
    assert_eq!(sandbox.installed("helper"), None);
}

/// Kernel 2-1 offered with `installed` there, and `r8168` from the AUR, which
/// has a module for kernel 1-1, needs headers to build, and packages a module
/// for `release`. Beside them is another kernel, with a module package of its
/// own that builds as it should.
fn kernel_sandbox(installed: &str, release: &str) -> (Sandbox, Recorded, tempfile::TempDir) {
    let kernel = |version: &str| pkg("linux", version).kernel().built(days_ago(60));
    let lts = |version: &str| pkg("linux-lts", version).kernel().built(days_ago(60));
    let headers = pkg("linux-headers", "2-1")
        .base("linux")
        .file("usr/lib/modules/2-1-linux/build/version", Vec::new())
        .built(days_ago(60));
    let mut sandbox = Machine::new()
        .installed([
            kernel(installed),
            pkg("r8168", "1-1").module("1-1-linux"),
            lts(installed),
            pkg("r8168-lts", "1-1").module(&format!("{installed}-linux-lts")),
            pkg("editor", "1-1"),
        ])
        .repo("core", [kernel("1-1"), lts("1-1"), pkg("editor", "1-1")])
        .mirror(
            "core",
            [kernel("2-1"), lts("2-1"), headers, pkg("editor", "2-1")],
        )
        .sandbox(&[None], &[]);
    build_account(&sandbox);
    let aur = empty_aur(&mut sandbox);
    // makepkg looks for what it names on the machine that tests, not in the
    // sandbox, but for a build with files of a kernel not installed yet.
    let headers = if installed == "2-1" {
        ""
    } else {
        "linux-headers"
    };
    for (name, needs, release) in [
        ("r8168", headers, release),
        ("r8168-lts", "", "2-1-linux-lts"),
    ] {
        let rest = format!(
            "makedepends=({needs})\npackage() {{\n  \
             install -Dm0644 /dev/null \"$pkgdir/usr/lib/modules/{release}/r8168.ko\"\n}}\n"
        );
        in_local_aur_with(aur.path(), name, "1-1", "1-1", &rest);
    }
    (sandbox, modules_in_aur(), aur)
}

fn modules_in_aur() -> Recorded {
    Recorded::new()
        .in_aur("r8168", "1-1", &[], &["linux-headers"])
        .in_aur("r8168-lts", "1-1", &[], &[])
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_kernel_installs_only_with_the_module_built_for_it() {
    let _serial = installing();
    let rules = Rules::default();

    let (sandbox, mut recorded, _aur) = kernel_sandbox("1-1", "2-1-linux");
    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let log = sandbox.alpm_log();
    let at = |event: &str| log.iter().position(|line| line.starts_with(event));
    assert!(at("upgraded editor") < at("upgraded linux"), "{log:#?}");
    let transaction = |event: &str| {
        let started = |line: &&String| line.starts_with("transaction started");
        log[..at(event).unwrap()].iter().filter(started).count()
    };
    assert_eq!(
        transaction("upgraded linux"),
        transaction("reinstalled r8168"),
        "{log:#?}"
    );
    for release in ["2-1-linux", "2-1-linux-lts"] {
        let modules = sandbox.root().join("usr/lib/modules").join(release);
        assert!(modules.join("r8168.ko").exists(), "{release}");
        assert!(modules.join("pkgbase").exists(), "{release}");
    }
    assert_eq!(sandbox.installed("linux-headers"), None);

    // A build that finds no other kernel than the one that runs.
    let (sandbox, mut recorded, _aur) = kernel_sandbox("1-1", "1-1-linux");
    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Failed, "{record:#?}");
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("linux").as_deref(), Some("1-1"));
    let waits = HoldReason::NeedsModule {
        waits_for: "r8168".to_owned(),
    };
    let held = record.held.iter().find(|held| held.name == "linux");
    assert_eq!(held.unwrap().reason, waits);
    let next = update(&sandbox, &rules).plan(recorded.sources()).unwrap();
    assert_eq!(support::holds(&next, "linux"), &waits, "not tried again");
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_module_an_installed_kernel_lacks_installs_only_if_it_is_for_it() {
    let _serial = installing();
    let rules = Rules::default();
    for (release, outcome) in [
        ("2-1-linux", Outcome::Installed),
        ("1-1-linux", Outcome::Failed),
    ] {
        let (sandbox, mut recorded, _aur) = kernel_sandbox("2-1", release);

        let record = update(&sandbox, &rules).run(recorded.sources());

        assert_eq!(record.outcome, outcome, "{record:#?}");
        let module = sandbox.root().join("usr/lib/modules/2-1-linux/r8168.ko");
        assert_eq!(module.exists(), outcome == Outcome::Installed);
        let next = update(&sandbox, &rules).plan(recorded.sources()).unwrap();
        assert_eq!(next.foreign_installs().count(), 0, "not tried again");
        if outcome == Outcome::Installed {
            continue;
        }

        let path = sandbox.target.maintainers();
        let mut seen = Maintainers::load(&path);
        let failed = seen.packages.get_mut("r8168").unwrap();
        failed.failed.as_mut().unwrap().at -= 86_400;
        seen.save(&path).unwrap();

        // Told of once.
        let record = update(&sandbox, &rules).run(recorded.sources());

        assert_eq!(record.outcome, Outcome::NothingToInstall, "{record:#?}");
        assert_eq!(record.errors, [""; 0]);
        let held = record.held.iter().find(|held| held.name == "r8168");
        let HoldReason::BuildFailed { again, .. } = held.unwrap().reason else {
            panic!("{held:?}");
        };
        let until_that_night = 7 * 86_400 - 18 * 3_600;
        assert!((again - until_that_night).abs_diff(record.finished.try_into().unwrap()) < 60);
    }
}

/// A program from the AUR: its name, the libraries it links, and what its
/// PKGBUILD has before the function that packages it. One that links none has a
/// new version there.
type Program = (&'static str, &'static [&'static str], &'static str);

/// Libraries `foo` and `bar`, whose second versions drop their sonames,
/// `viewer`, whose builds each link the `foo` of their version and do not say
/// so, `utils`, which has a file that was `foo`'s, and `editor`, which has an
/// update too, on `machine` with `programs` that need the first versions. Each
/// builds to link the second: its PKGBUILD installs what is at `$files/new`, and
/// reads what comes before that from `$files/how`. At `$files/old` is the program
/// installed.
fn library_sandbox(machine: Machine, programs: &[Program]) -> (Sandbox, tempfile::TempDir) {
    let all = |version: u32| {
        let full = format!("{version}-1");
        let (_, files) = support::program_linking(&["foo", "bar"], version);
        let (viewer, _) = support::program_linking(&["foo"], version);
        let library = |name: &str, file: &Vec<u8>| {
            let soname = format!("lib{name}.so");
            pkg(name, &full)
                .provides(&format!("{soname}={version}-64"))
                .file(&format!("usr/lib/{soname}.{version}"), file.clone())
        };
        let glibc = pkg("glibc", "1-1").file("usr/lib/libc.so.6", Vec::new());
        let with_tool = |package: Pkg| package.file("usr/bin/foo-tool", vec![1]);
        let owner = library("foo", &files[0]);
        let utils = pkg("utils", &full);
        let [owner, utils] = if version == 1 {
            [with_tool(owner), utils]
        } else {
            [owner, with_tool(utils)]
        };
        [
            owner,
            library("bar", &files[1]),
            utils,
            pkg("viewer", &full).file("usr/bin/viewer", viewer),
            pkg("editor", &full),
            glibc,
        ]
    };
    let mut sandbox = machine
        .installed(all(1))
        .installed(programs.iter().map(|(name, libraries, _)| {
            let program = pkg(name, "1-1").file(&format!("usr/bin/{name}"), Vec::new());
            let needs = libraries
                .iter()
                .map(|library| format!("lib{library}.so=1-64"));
            needs.fold(program, |program, need| program.depends(&need))
        }))
        .repo("core", all(1))
        .mirror("core", all(2))
        .sandbox(&[None], &[]);
    build_account(&sandbox);
    let aur = empty_aur(&mut sandbox);
    let bin = sandbox.root().join("usr/bin");
    let lib = sandbox.root().join("usr/lib");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&lib).unwrap();
    fs::write(bin.join("viewer"), support::program_linking(&["foo"], 1).0).unwrap();
    fs::write(bin.join("foo-tool"), [1]).unwrap();
    let (_, files) = support::program_linking(&["foo", "bar"], 1);
    fs::write(lib.join("libfoo.so.1"), &files[0]).unwrap();
    fs::write(lib.join("libbar.so.1"), &files[1]).unwrap();
    for (name, libraries, before) in programs {
        let (old, _) = support::program_linking(libraries, 1);
        fs::write(bin.join(name), &old).unwrap();
        let files = aur.path().join(format!("{name}-files"));
        fs::create_dir(&files).unwrap();
        fs::write(files.join("old"), old).unwrap();
        fs::write(files.join("new"), support::program_linking(libraries, 2).0).unwrap();
        fs::write(files.join("how"), before).unwrap();
        let rest = format!(
            "files={}\nsource $files/how\n\
             package() {{ install -Dm755 $files/new \"$pkgdir/usr/bin/{name}\"; }}\n",
            files.display()
        );
        let version = if libraries.is_empty() { "2-1" } else { "1-1" };
        in_local_aur_with(aur.path(), name, version, version, &rest);
    }
    (sandbox, aur)
}

fn programs_in_aur() -> Recorded {
    Recorded::new()
        .in_aur("app", "1-1", &[], &[])
        .in_aur("tool", "1-1", &[], &[])
}

/// What the transaction that had `event` in pacman's log did.
fn transaction_of(sandbox: &Sandbox, event: &str) -> Vec<String> {
    let log = sandbox.alpm_log();
    let transactions = log.split(|line| line.starts_with("transaction started"));
    let mut with_it = transactions.filter(|lines| lines.iter().any(|line| line.starts_with(event)));
    with_it.next().unwrap_or_default().to_vec()
}

const LSP: &str = "https://github.com/GateIron/Logout-Screen-Plus/releases";

/// Logout Screen Plus, whose builds each link the `foo` of their version and do
/// not say so.
fn lsp(version: &str, links: u32) -> Pkg {
    let (program, _) = support::program_linking(&["foo"], links);
    pkg("logout-screen-plus", version).file("usr/bin/lsp", program)
}

/// What the AUR has, as [`programs_in_aur`], and the release `built` of Logout
/// Screen Plus, which `signer` signed.
fn with_release(built: &[u8], signer: &Signer) -> Recorded {
    let latest = format!("{LSP}/latest/download/logout-screen-plus.pkg.tar.zst");
    let release = format!("{LSP}/download/v0.8.0/logout-screen-plus.pkg.tar.zst");
    programs_in_aur()
        .redirect(&latest, &release)
        .release_file(&release, built.to_vec())
        .release_file(&format!("{release}.sig"), signer.sign(built))
}

/// Has the next run try again each build that failed, as if it never did.
fn forget_failures(sandbox: &Sandbox) {
    let path = sandbox.target.maintainers();
    let mut maintainers = Maintainers::load(&path);
    for seen in maintainers.packages.values_mut() {
        seen.failed = None;
    }
    maintainers.save(&path).unwrap();
}

/// Has each build that failed have done so a day earlier.
fn fail_earlier(sandbox: &Sandbox) {
    let path = sandbox.target.maintainers();
    let mut maintainers = Maintainers::load(&path);
    let all = maintainers.packages.values_mut();
    for failed in all.filter_map(|seen| seen.failed.as_mut()) {
        failed.at -= 86_400;
    }
    maintainers.save(&path).unwrap();
}

/// Whether `program` waits in `plan` as its build for a library failed.
fn is_not_tried_again(plan: &Plan, program: &str) -> bool {
    let Status::Hold { reason } = &support::foreign(plan, program).status else {
        return false;
    };
    matches!(reason, HoldReason::BuildFailed { built_for, .. } if built_for.is_some())
}

const FAILS: &str = "build() { false; }\n";

/// How each program builds, what is under attack, and what is there in its new
/// build after.
type Night = (
    &'static [&'static str],
    &'static str,
    &'static [&'static str],
);

/// Checks what `record` and the plan for the `next` night say of each library
/// that waits after a night on which the `programs` built as `builds` has it.
fn assert_libraries_wait(
    sandbox: &Sandbox,
    (programs, builds): (&[Program], &[&str]),
    record: &LastRun,
    next: &Plan,
) {
    for library in ["foo", "bar"] {
        if sandbox.installed(library).as_deref() == Some("2-1") {
            continue;
        }
        let case = format!("{library}, {programs:?}, {builds:?}: {record:#?}");
        let held = record.held.iter().find(|held| held.name == library);
        let reason = &held.unwrap().reason;
        assert!(matches!(reason, HoldReason::NeededByHeld { .. }), "{case}");
        // One that waited only for the other can go without it next.
        let mut each = programs.iter().zip(builds);
        if each.any(|((_, links, _), how)| !how.is_empty() && links.contains(&library)) {
            assert_eq!(support::holds(next, library), reason, "{case}");
        } else {
            support::installs(next, library);
        }
    }
}

/// A library and the programs from the AUR that link it install together, once
/// each is built for the new one, or stay as they were; what has nothing to do
/// with them installs. A library that fixes a flaw under attack installs all
/// the same, with what was built.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_library_installs_only_with_every_program_built_for_it() {
    const OTHER_VERSION: &str = "pkgver() { echo 9; }\n";
    const LINKS_OLD: &str = "install() { command install \"${@/%new/old}\"; }\n";
    let _serial = installing();
    let signer = Signer::new();
    let rules = signer.rules();
    let release = lsp("0.8.0-1", 2).build();
    let app = ("app", &["foo"][..], "");
    let of_both = ("app", &["foo", "bar"][..], "");
    let of_foo = ("tool", &["foo"][..], "");
    let of_bar = ("tool", &["bar"][..], "");
    let sandboxes: [(&[Program], &[Night]); 4] = [
        (
            &[app],
            &[
                (&[FAILS], "", &["bar"]),
                (&[OTHER_VERSION], "", &["bar"]),
                (&[LINKS_OLD], "", &["bar"]),
                (&[""], "", &["bar", "foo", "app"]),
            ],
        ),
        (
            &[app, of_foo],
            &[
                (&[FAILS, ""], "", &["bar"]),
                (&[FAILS, ""], "foo", &["bar", "foo", "tool"]),
                (&[FAILS, ""], "", &["bar", "foo", "tool"]),
            ],
        ),
        (
            &[app, of_bar],
            &[
                (&["", FAILS], "", &["foo", "app"]),
                (&["", FAILS], "bar", &["foo", "app", "bar"]),
            ],
        ),
        (&[of_both, of_bar], &[(&["", FAILS], "", &[])]),
    ];
    for (programs, nights) in sandboxes {
        let machine = Machine::new().installed([lsp("0.7.0-1", 1)]);
        let (sandbox, aur) = library_sandbox(machine, programs);
        let (old, _) = support::program_linking(&["foo"], 1);
        fs::write(sandbox.root().join("usr/bin/lsp"), old).unwrap();
        for (builds, attacked, goes) in nights {
            for ((name, ..), how) in programs.iter().zip(*builds) {
                fs::write(aur.path().join(format!("{name}-files/how")), how).unwrap();
            }
            let recorded =
                || with_release(&release, &signer).flaw("CVE-2026-1", true, attacked, "1-1", "2-1");
            let is_new = |library: &str| sandbox.installed(library).as_deref() == Some("2-1");
            let was_new: Vec<&str> = ["foo", "bar"].into_iter().filter(|l| is_new(l)).collect();

            let record = update(&sandbox, &rules).run(recorded().sources());

            let case = format!("{programs:?}, {builds:?}, {attacked} under attack: {record:#?}");
            assert_follows_schema(&record);
            let all_built = programs.iter().all(|(name, ..)| goes.contains(name));
            let outcome = if all_built {
                Outcome::Installed
            } else {
                Outcome::Failed
            };
            assert_eq!(record.outcome, outcome, "{case}");
            assert!(is_new("editor"), "{case}");
            for other in ["viewer", "utils"] {
                assert_eq!(is_new(other), is_new("foo"), "{other}, {case}");
            }
            let released = sandbox.installed("logout-screen-plus").as_deref() == Some("0.8.0-1");
            assert_eq!(released, is_new("foo"), "{case}");
            let next = update(&sandbox, &rules).plan(recorded().sources()).unwrap();
            for library in ["foo", "bar"] {
                assert_eq!(
                    is_new(library),
                    goes.contains(&library),
                    "{library}, {case}"
                );
            }
            assert_libraries_wait(&sandbox, (programs, builds), &record, &next);
            if next
                .package("foo")
                .is_some_and(|foo| foo.status != Status::Install)
            {
                let reason = support::holds(&next, "utils");
                assert_eq!(reason.waits_for(), Some("foo"), "{case}");
                assert_eq!(next.conflicts(), [], "{case}");
            }
            for ((name, links, _), how) in programs.iter().zip(*builds) {
                let with_it = transaction_of(&sandbox, &format!("reinstalled {name}"));
                assert_eq!(!with_it.is_empty(), goes.contains(name), "{case}");
                let library = format!("upgraded {}", links[0]);
                let has_library = with_it.iter().any(|line| line.starts_with(&library));
                assert!(with_it.is_empty() || has_library, "{with_it:#?}, {case}");
                if !how.is_empty() && is_new(links[0]) == was_new.contains(&links[0]) {
                    assert!(is_not_tried_again(&next, name), "{case}");
                }
            }
            assert!(!sandbox.target.state_dir.join("tree").exists(), "{case}");
            forget_failures(&sandbox);
        }
    }
}

/// Temporary, with the rules' `[gateiron]`.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_release_that_links_what_a_library_drops_installs_and_holds_that() {
    let _serial = installing();
    let signer = Signer::new();
    let machine = Machine::new().installed([lsp("0.7.0-1", 1)]);
    let (sandbox, _aur) = library_sandbox(machine, &[]);
    let (old, _) = support::program_linking(&["foo"], 1);
    fs::write(sandbox.root().join("usr/bin/lsp"), old).unwrap();
    let release = lsp("0.8.0-1", 1).build();

    let record = update(&sandbox, &signer.rules()).run(with_release(&release, &signer).sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("bar").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("foo").as_deref(), Some("1-1"));
    let released = sandbox.installed("logout-screen-plus");
    assert_eq!(released.as_deref(), Some("0.8.0-1"));
}

/// What it needs from the AUR fails to build, or there is no room for the files
/// it is built against.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_program_that_could_not_be_tried_is_not_tried_again_that_night() {
    let _serial = installing();
    let rules = Rules::default();
    let app = ("app", &["foo"][..], "");
    // More than any disk has free.
    let data = |version| pkg("data", version).claiming(1 << 50);
    let larger = Machine::new()
        .installed([data("1-1").depends("foo")])
        .mirror("extra", [data("2-1").depends("foo>=2")]);
    let new = [("helper", &[][..], FAILS), app];
    for (machine, programs, needs, waits) in [
        (
            Machine::new(),
            &new[..],
            &["helper>=2"][..],
            &["app", "helper"][..],
        ),
        (larger, &[app], &[], &["app"]),
    ] {
        let (sandbox, _aur) = library_sandbox(machine, programs);
        let recorded = || {
            Recorded::new()
                .in_aur("app", "1-1", needs, &[])
                .in_aur("helper", "2-1", &[], &[])
        };

        let record = update(&sandbox, &rules).run(recorded().sources());

        assert_eq!(record.outcome, Outcome::Failed, "{record:#?}");
        assert_eq!(sandbox.installed("bar").as_deref(), Some("2-1"));
        assert_eq!(sandbox.installed("foo").as_deref(), Some("1-1"));
        let next = update(&sandbox, &rules).plan(recorded().sources()).unwrap();
        for program in waits {
            assert!(is_not_tried_again(&next, program), "{next:#?}");
        }
        fail_earlier(&sandbox);

        let record = update(&sandbox, &rules).run(recorded().sources());

        assert_eq!(record.outcome, Outcome::NothingToInstall, "{record:#?}");
    }
}

/// Whether it is its own build that fails or that of a package new to the
/// machine that it needs.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_update_that_keeps_failing_to_build_is_told_of_once() {
    let _serial = installing();
    let rules = Rules::default();
    for (depends, app, helper) in [(&[][..], "false", "true"), (&["helper"], "true", "false")] {
        let (sandbox, _, _, aur) = needing_helper(depends, &[], 0);
        for (name, version, build) in [("app", "2-1", app), ("helper", "1-1", helper)] {
            fs::rename(
                aur.path().join(format!("{name}.git")),
                aur.path().join(format!("{name}.replaced")),
            )
            .unwrap();
            in_local_aur(aur.path(), name, version, version, build);
        }
        let run = |pushed: i64| {
            let mut recorded = Recorded::new()
                .in_aur("app", "2-1", depends, &[])
                .pushed("app", pushed)
                .in_aur("helper", "1-1", &[], &[]);
            let record = update(&sandbox, &rules).run(recorded.sources());
            assert_follows_schema(&record);
            fail_earlier(&sandbox);
            let held = record.held.iter().filter(|held| held.name == "app");
            let reasons: Vec<&HoldReason> = held.map(|held| &held.reason).collect();
            let waits = matches!(reasons[..], [HoldReason::UpdateBuildFailed { .. }]);
            (record.outcome, waits)
        };

        assert_eq!(run(0), (Outcome::Failed, false));
        assert_eq!(run(0), (Outcome::NothingToInstall, true));
        assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
        assert_eq!(run(1), (Outcome::Failed, false), "a new revision");
    }
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_build_of_another_version_than_its_srcinfo_says_waits() {
    let _serial = installing();
    let (mut sandbox, mut recorded) = aur_sandbox();
    let rules = Rules::default();
    let _aur = local_aur(&mut sandbox, "2-1", "3-1", "true");

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let held = record.held.iter().find(|held| held.name == "app").unwrap();
    assert_eq!(held.reason, HoldReason::SrcinfoDiffers);
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("app").as_deref(), Some("1-1"));
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_build_cannot_forge_what_changed_in_it() {
    let _serial = installing();
    let (mut sandbox, mut recorded) = aur_sandbox();
    let rules = Rules::default();
    let aur = local_aur(
        &mut sandbox,
        "2-1",
        "2-1",
        "cd \"$startdir\" && git -c user.name=x -c user.email=x@x commit -q --amend --allow-empty -m forged",
    );
    // The repository is the build account's now.
    let commit = Command::new("git")
        .args(["-c", "safe.directory=*", "-C"])
        .arg(aur.path().join("app.git"))
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let built = fs::read(sandbox.target.changes("app").join("built")).unwrap();
    assert_eq!(
        built, commit.stdout,
        "the commit cloned, not the one the build made"
    );
    let changes = fs::read_to_string(&record.reviews[0].changes).unwrap();
    assert!(changes.contains("+pkgver=2"), "{changes}");
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn files_a_build_leaves_that_were_not_planned_are_not_read() {
    let _serial = installing();
    let (mut sandbox, mut recorded) = aur_sandbox();
    let rules = Rules::default();
    let _aur = local_aur(
        &mut sandbox,
        "2-1",
        "2-1",
        "echo junk > \"$PKGDEST/junk-1-1-any.pkg.tar.zst\"",
    );

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("app").as_deref(), Some("2-1"));
    let said = fs::read_to_string(sandbox.target.build_log()).unwrap();
    assert!(
        said.contains("not planned: junk-1-1-any.pkg.tar.zst"),
        "{said}"
    );
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_update_changed_in_the_aur_since_the_plan_waits() {
    let _serial = installing();
    let (mut sandbox, mut recorded) = aur_sandbox();
    let rules = Rules::default();
    let _aur = local_aur(&mut sandbox, "3-1", "3-1", "true");

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    let held = record.held.iter().find(|held| held.name == "app").unwrap();
    assert!(
        matches!(held.reason, HoldReason::ChangedInAur { .. }),
        "{held:?}"
    );
    assert_eq!(sandbox.installed("app").as_deref(), Some("1-1"));
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_build_that_fails_fails_the_run_and_keeps_what_installed() {
    let _serial = installing();
    let (mut sandbox, mut recorded) = aur_sandbox();
    let rules = Rules::default();
    let _aur = local_aur(&mut sandbox, "2-1", "2-1", "false");

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Failed, "{record:#?}");
    assert!(record.errors[0].contains("aur.log"), "{:?}", record.errors);
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("app").as_deref(), Some("1-1"));
    let builds = sandbox.target.state_dir.join("build/builds");
    assert!(builds.exists() && !builds.join("app").exists());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_build_cancelled_stops_and_keeps_what_installed() {
    let _serial = installing();
    let (mut sandbox, mut recorded) = aur_sandbox();
    let rules = Rules::default();
    let _aur = local_aur(&mut sandbox, "2-1", "2-1", "sleep 60");
    let (sender, progress) = mpsc::channel();
    let update = update(&sandbox, &rules).with_progress(sender);
    let cancel = update.cancel();
    let watcher = thread::spawn(move || {
        for event in progress {
            if matches!(event, Progress::Step(Step::Building)) {
                thread::sleep(Duration::from_secs(2));
                cancel.request();
            }
        }
    });
    let started = Instant::now();

    let record = update.run(recorded.sources());
    drop(update);
    watcher.join().unwrap();

    assert_eq!(record.outcome, Outcome::Cancelled, "{record:#?}");
    assert!(
        started.elapsed() < Duration::from_secs(40),
        "the build stopped"
    );
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("app").as_deref(), Some("1-1"));
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn nothing_builds_after_the_rest_of_the_update_fails() {
    let _serial = installing();
    let (mut sandbox, mut recorded) = aur_sandbox();
    let rules = Rules::default();
    let _aur = local_aur(&mut sandbox, "2-1", "2-1", "true");
    // A battery too low refuses the update before anything installs.
    let battery = sandbox.target.power_supplies.join("BAT0");
    fs::create_dir_all(&battery).unwrap();
    fs::write(battery.join("type"), "Battery\n").unwrap();
    fs::write(battery.join("capacity"), "12\n").unwrap();

    let record = update(&sandbox, &rules).run(recorded.sources());

    assert_eq!(record.outcome, Outcome::Refused, "{record:#?}");
    assert!(!sandbox.target.build_log().exists(), "nothing built");
    assert_eq!(sandbox.installed("app").as_deref(), Some("1-1"));
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn news_acknowledged_holds_the_update_no_more() {
    let _serial = installing();
    let sandbox = editor_machine().sandbox(&[None], &[]);
    let rules = Rules::default();
    let item = saferupdate_core::sources::NewsItem {
        id: "editor-3".to_owned(),
        title: "editor >= 2 requires manual intervention".to_owned(),
        link: "https://archlinux.org/news/editor-3/".to_owned(),
        published: days_ago(1),
        body: String::new(),
    };
    let recorded = || Recorded::new().feed("https://archlinux.org/feeds/news/", vec![item.clone()]);

    let plan = update(&sandbox, &rules).plan(recorded().sources()).unwrap();

    assert!(matches!(
        support::holds(&plan, "editor"),
        HoldReason::UnreadNews { .. }
    ));
    let mut acknowledged = saferupdate_core::sources::Acknowledged::default();
    acknowledged.add(plan.news());
    acknowledged.save(&sandbox.target.acknowledged()).unwrap();

    let plan = update(&sandbox, &rules).plan(recorded().sources()).unwrap();

    assert_eq!(support::installs(&plan, "editor").version, "2-1");
}

/// A directory is in the record's place.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_wait_whose_start_cannot_be_kept_is_said_to_start_again() {
    let _serial = installing();
    let sandbox = editor_machine().sandbox(&[None], &[]);
    let record = sandbox.target.first_offered();
    fs::create_dir(&record).unwrap();

    let plan = update(&sandbox, &Rules::default())
        .plan(Recorded::new().sources())
        .unwrap();

    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("starts its wait again")),
        "{:?}",
        plan.warnings()
    );
}

// --- A run cut short while it installs, as by a power cut.

/// Set, in the process a test starts to run an update in, to the sandbox's
/// directory.
const CUT_SHORT: &str = "SAFERUPDATE_TEST_CUT_SHORT";
/// Set there to the package whose install kills that process as it starts.
const CUT_AT: &str = "SAFERUPDATE_TEST_CUT_AT";
/// Set there to where the modules of `kernel_sandbox` are cloned from, if the
/// sandbox is that.
const CUT_AUR: &str = "SAFERUPDATE_TEST_CUT_AUR";
/// Set there when that process finishes a run cut short rather than updates.
const CUT_FINISHING: &str = "SAFERUPDATE_TEST_CUT_FINISHING";

/// For [`CUT_AT`]: as what was built for a library starts to install with it.
const BUILT: &str = "what was built";

/// Kills the process running it, the run, the first time only.
const CUT: &str = "[ -e /cut ] || { echo > /cut; kill -9 $PPID; }";

/// Builds the kernel's boot image from it, as mkinitcpio's hook does.
const BOOT_IMAGE_HOOK: &str = "[Trigger]\nType = Path\nOperation = Install\n\
    Operation = Upgrade\nTarget = usr/share/linux/version\n\n[Action]\n\
    Description = Building the boot image\nWhen = PostTransaction\n\
    Exec = /bin/sh -c 'read version < /usr/share/linux/version; \
    echo $version > /boot/initramfs-linux.img'\n";

/// A hook that cuts the run short `when`, `PreTransaction` or `PostTransaction`,
/// before any other runs.
fn cut_hook(sandbox: &Sandbox, when: &str) {
    sandbox.hook(
        "00-cut",
        &format!(
            "[Trigger]\nType = Package\nOperation = Upgrade\nTarget = *\n\n[Action]\n\
             When = {when}\nExec = /bin/sh -c '{CUT}'\n"
        ),
    );
}

/// The kernel and `editor` upgrading, with a hook that builds the kernel's
/// boot image.
fn kernel_machine(editor: support::Pkg) -> Sandbox {
    let sandbox = Machine::new()
        .installed([pkg("linux", "1-1"), pkg("editor", "1-1")])
        .repo("core", [pkg("linux", "1-1"), pkg("editor", "1-1")])
        .mirror("core", [pkg("linux", "2-1"), editor])
        .sandbox(&[None], &[]);
    sandbox.with_shell();
    fs::create_dir_all(sandbox.root().join("boot")).unwrap();
    sandbox.hook("90-boot-image", BOOT_IMAGE_HOOK);
    sandbox
}

/// The editor's next build, which installs after the kernel it needs.
fn editor_2() -> support::Pkg {
    pkg("editor", "2-1").depends("linux")
}

/// The kernel version the boot image was built for, if it was built.
fn boot_image(sandbox: &Sandbox) -> Option<String> {
    fs::read_to_string(sandbox.root().join("boot/initramfs-linux.img"))
        .ok()
        .map(|version| version.trim().to_owned())
}

/// Runs an update of `sandbox` in a process of its own, which the sandbox
/// kills partway, or which kills itself as package `at` starts to install.
fn cut_short(sandbox: &Sandbox, at: Option<&str>) {
    cut_short_in(sandbox, at, false);
}

/// As [`cut_short`], or `finishing` a run cut short.
fn cut_short_in(sandbox: &Sandbox, at: Option<&str>, finishing: bool) {
    killed(sandbox, at, finishing);
    assert!(sandbox.path("state/installing.json").exists());
    assert!(sandbox.db().join("db.lck").exists());
}

/// As [`cut_short_in`], whatever the run had begun.
fn killed(sandbox: &Sandbox, at: Option<&str>, finishing: bool) {
    use std::os::unix::process::ExitStatusExt;
    let mut child = Command::new(std::env::current_exe().unwrap());
    if finishing {
        child.env(CUT_FINISHING, "1");
    }
    if let Some(aur) = &sandbox.target.aur_git {
        child.env(CUT_AUR, aur);
    }
    let status = child
        .args([
            "cut_short_run",
            "--exact",
            "--include-ignored",
            "--nocapture",
        ])
        .env(CUT_SHORT, sandbox.dir.path())
        .env(CUT_AT, at.unwrap_or_default())
        .status()
        .unwrap();
    assert_eq!(
        status.signal(),
        Some(9),
        "the run was to be killed: {status}"
    );
}

/// Not a test of its own: what [`cut_short`] runs in its own process.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn cut_short_run() {
    let Some(dir) = std::env::var_os(CUT_SHORT) else {
        return;
    };
    let at = std::env::var(CUT_AT).unwrap_or_default();
    let (sender, progress) = mpsc::channel();
    thread::spawn(move || {
        let mut has_built = false;
        for event in progress {
            has_built |= matches!(event, Progress::Step(Step::Building));
            let installs_built = has_built && matches!(event, Progress::Step(Step::Installing));
            if matches!(&event, Progress::Package { name, .. } if *name == at)
                || at == BUILT && installs_built
            {
                let _ = rustix::process::kill_process(
                    rustix::process::getpid(),
                    rustix::process::Signal::KILL,
                );
            }
        }
    });
    let rules = Rules::default();
    let mut target = support::target_in(Path::new(&dir));
    target.aur_git = std::env::var(CUT_AUR).ok();
    let mut recorded = match target.aur_git {
        Some(_) => modules_in_aur().in_aur("app", "1-1", &[], &[]),
        None => Recorded::new(),
    };
    let update = Update::new(target, &rules).with_progress(sender);
    let record = if std::env::var_os(CUT_FINISHING).is_some() {
        update.finish()
    } else {
        Some(update.run(recorded.sources()))
    };
    panic!("the run was to be cut short, and ended: {record:#?}");
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_library_a_run_could_not_finish_installs_with_the_next() {
    let _serial = installing();
    let rules = Rules::default();
    // Cut short ends with no record.
    for ended in [Some(Outcome::Cancelled), Some(Outcome::Failed), None] {
        // The first build goes on until it is stopped.
        let before = if ended == Some(Outcome::Cancelled) {
            "build() { [ -e $files/stopped ] || sleep 60; }\n"
        } else {
            ""
        };
        let (sandbox, aur) = library_sandbox(Machine::new(), &[("app", &["foo"], before)]);
        if let Some(outcome) = ended {
            let (sender, progress) = mpsc::channel();
            let update = update(&sandbox, &rules).with_progress(sender);
            let cancel = update.cancel();
            let library = sandbox.path("cache/foo-2-1-any.pkg.tar.zst");
            let watcher = thread::spawn(move || {
                for event in progress {
                    if !matches!(event, Progress::Step(Step::Building)) {
                        continue;
                    }
                    if outcome == Outcome::Failed {
                        Damage::Bytes.of(&library);
                    } else {
                        thread::sleep(Duration::from_secs(3));
                        cancel.request();
                    }
                }
            });
            let record = update.run(programs_in_aur().sources());
            drop(update);
            watcher.join().unwrap();
            assert_eq!(record.outcome, outcome, "{record:#?}");
        } else {
            killed(&sandbox, Some(BUILT), false);
        }
        fs::write(aur.path().join("app-files/stopped"), "").unwrap();
        assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
        assert_eq!(sandbox.installed("foo").as_deref(), Some("1-1"));
        assert_eq!(transaction_of(&sandbox, "reinstalled app").len(), 0);
        let trees = ["tree", "kernel"].map(|name| sandbox.target.state_dir.join(name));
        for tree in &trees {
            fs::create_dir_all(tree.join("usr")).unwrap();
        }

        let record = update(&sandbox, &rules).run(programs_in_aur().sources());

        assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
        assert_eq!(sandbox.installed("foo").as_deref(), Some("2-1"));
        assert_ne!(transaction_of(&sandbox, "reinstalled app").len(), 0);
        assert!(!trees.iter().any(|tree| tree.exists()));
    }
}

/// Another install would replace the record that the next start finishes it
/// from.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_library_that_failed_partway_is_finished_before_anything_else_installs() {
    let _serial = installing();
    let rules = Rules::default();
    let programs = [("app", &["foo"][..], ""), ("tool", &[], "")];
    let (sandbox, _aur) = library_sandbox(Machine::new(), &programs);
    let recorded = || {
        Recorded::new()
            .in_aur("app", "1-1", &[], &[])
            .in_aur("tool", "2-1", &[], &[])
    };
    let obstacle = sandbox.db().join("local/viewer-2-1");
    fs::write(&obstacle, "not a folder").unwrap();

    let record = update(&sandbox, &rules).run(recorded().sources());

    assert_eq!(record.outcome, Outcome::Failed, "{record:#?}");
    assert_eq!(sandbox.installed("foo").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("tool").as_deref(), Some("1-1"));
    assert_eq!(record.held, [], "what is half installed does not wait");

    fs::remove_file(&obstacle).unwrap();
    let record = finish(&sandbox);

    assert_eq!(record.outcome, Outcome::Finished, "{record:#?}");
    assert_eq!(sandbox.installed("viewer").as_deref(), Some("2-1"));
    assert_ne!(transaction_of(&sandbox, "reinstalled app").len(), 0);

    let record = update(&sandbox, &rules).run(recorded().sources());
    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(sandbox.installed("tool").as_deref(), Some("2-1"));
}

fn finish(sandbox: &Sandbox) -> LastRun {
    let rules = Rules::default();
    let record = update(sandbox, &rules)
        .finish()
        .expect("a run was cut short");
    assert_follows_schema(&record);
    record
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_finished_after_a_cut_keeps_nothing_only_building_needed() {
    let _serial = installing();
    // The second builds only the module, and installs it over its own version.
    for (installed, cut_after, outcome) in [
        ("1-1", "linux", Outcome::Finished),
        ("2-1", "r8168", Outcome::Interrupted),
    ] {
        let (sandbox, _, _aur) = kernel_sandbox(installed, "2-1-linux");
        sandbox.with_shell();
        sandbox.hook(
            "00-cut",
            &format!(
                "[Trigger]\nType = Package\nOperation = Upgrade\nTarget = {cut_after}\n\n\
                 [Action]\nWhen = PostTransaction\nExec = /bin/sh -c '{CUT}'\n"
            ),
        );
        cut_short(&sandbox, None);
        // What is built before its kernel installs is built without them
        // installed.
        let headers = sandbox.installed("linux-headers");
        assert_eq!(headers.is_some(), installed == "2-1");

        let record = finish(&sandbox);

        assert_eq!(record.outcome, outcome, "{record:#?}");
        assert_eq!(sandbox.installed("linux").as_deref(), Some("2-1"));
        let module = "usr/lib/modules/2-1-linux/r8168.ko";
        assert!(sandbox.root().join(module).exists());
        assert_eq!(sandbox.installed("linux-headers"), None);
    }
}

fn assert_finished(sandbox: &Sandbox, record: &LastRun) {
    assert_eq!(record.outcome, Outcome::Finished, "{record:#?}");
    assert!(
        record.errors[0].contains("It was finished at this start"),
        "{record:#?}"
    );
    let mut names: Vec<&str> = record
        .installed
        .iter()
        .map(|package| package.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["editor", "linux"]);
    assert_eq!(sandbox.installed("linux").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(
        fs::read_to_string(sandbox.root().join("usr/share/editor/version")).unwrap(),
        "2-1"
    );
    assert_eq!(boot_image(sandbox).as_deref(), Some("2-1"));
    assert!(!sandbox.installed_as_dependency("editor"));
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
    assert!(!sandbox.path("state/installing.json").exists());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_before_it_changed_anything_needs_nothing_finished() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2());
    cut_hook(&sandbox, "PreTransaction");

    cut_short(&sandbox, None);
    let record = finish(&sandbox);
    let next = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Interrupted, "{record:#?}");
    assert!(
        record.errors[0].contains("before it changed anything"),
        "{record:#?}"
    );
    assert_eq!(record.installed, []);
    assert_eq!(next.outcome, Outcome::Installed, "{next:#?}");
    assert_eq!(boot_image(&sandbox).as_deref(), Some("2-1"));
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_between_packages_is_finished_at_the_next_start() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));

    cut_short(&sandbox, None);
    assert_eq!(sandbox.installed("linux").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
    assert_eq!(boot_image(&sandbox), None, "no hook ran");
    let record = finish(&sandbox);

    assert_finished(&sandbox, &record);
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_writing_a_package_is_finished_over_what_it_wrote() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().payload(32 << 20));

    cut_short(&sandbox, Some("editor"));
    assert_eq!(sandbox.installed("linux").as_deref(), Some("2-1"));
    // libalpm removes the old entry, then makes the new one's directory,
    // writing what it holds only once the files are in place.
    assert!(!sandbox.db().join("local/editor-1-1").exists());
    assert!(!sandbox.db().join("local/editor-2-1/desc").exists());
    let record = finish(&sandbox);

    assert_finished(&sandbox, &record);
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_before_its_hooks_is_finished_with_them() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2());
    cut_hook(&sandbox, "PostTransaction");

    cut_short(&sandbox, None);
    assert_eq!(sandbox.installed("linux").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(boot_image(&sandbox), None, "no hook ran after it");
    let record = finish(&sandbox);

    assert_finished(&sandbox, &record);
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_update_finishes_a_run_cut_short_and_ends_there() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));

    cut_short(&sandbox, None);
    let record = run(&sandbox, &mut Recorded::new());

    assert_finished(&sandbox, &record);
}

/// The hook is mkinitcpio's in what sets it off, and builds nothing.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn an_update_that_has_boot_images_built_again_needs_room_for_them() {
    let _serial = installing();
    let systemd = |version| pkg("systemd", version).file("usr/lib/systemd/systemd", Vec::new());
    let editor = |version| pkg("editor", version);
    for (update_to, outcome) in [
        (systemd("2-1"), Outcome::Refused),
        (editor("2-1"), Outcome::Installed),
    ] {
        let sandbox = Machine::new()
            .installed([pkg("linux", "1-1").kernel(), systemd("1-1"), editor("1-1")])
            .mirror("core", [update_to.built(days_ago(90))])
            .sandbox(&[None], &[]);
        sandbox.with_shell();
        sandbox.hook(
            "90-mkinitcpio-install",
            "[Trigger]\nType = Path\nOperation = Upgrade\nTarget = usr/lib/systemd/systemd\n\n\
             [Action]\nWhen = PostTransaction\nExec = /bin/sh -c ': mkinitcpio'\n",
        );
        let boot = sandbox.root().join("boot");
        fs::create_dir_all(&boot).unwrap();
        // Sparse, and more than any disk has free.
        let image = fs::File::create(boot.join("initramfs-linux.img")).unwrap();
        image.set_len(1 << 43).unwrap();

        let record = run(&sandbox, &mut Recorded::new());

        assert_eq!(record.outcome, outcome, "{record:#?}");
    }
}

/// mkinitcpio puts each image in place of the old one before the next.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn images_built_again_one_by_one_need_the_room_of_one() {
    let _serial = installing();
    let systemd = |version| pkg("systemd", version).file("usr/lib/systemd/systemd", Vec::new());
    let sandbox = Machine::new()
        .installed([
            pkg("linux", "1-1").kernel(),
            pkg("linux-lts", "1-1").kernel(),
            systemd("1-1"),
        ])
        .mirror("core", [systemd("2-1").built(days_ago(90))])
        .sandbox(&[None], &[]);
    sandbox.with_shell();
    sandbox.hook(
        "90-mkinitcpio-install",
        "[Trigger]\nType = Path\nOperation = Upgrade\nTarget = usr/lib/systemd/systemd\n\n\
         [Action]\nWhen = PostTransaction\nExec = /bin/sh -c ': mkinitcpio'\n",
    );
    let boot = sandbox.root().join("boot");
    fs::create_dir_all(&boot).unwrap();
    let disk = rustix::fs::statvfs(&boot).unwrap();
    for kernel in ["linux", "linux-lts"] {
        let image = fs::File::create(boot.join(format!("initramfs-{kernel}.img"))).unwrap();
        // Sparse: with the room kept spare one fits, and not both.
        image
            .set_len(disk.f_bavail * disk.f_frsize / 8 * 3)
            .unwrap();
    }

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
}

/// DKMS's hook exits 0 whatever it could not build. The lines are those its
/// hook and mkinitcpio's print.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn what_a_hook_says_failed_is_in_the_record() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2());
    fs::write(
        sandbox.root().join("said"),
        "==> dkms install --no-depmod nvidia/580.1 -k 2-1\n\
         ==> WARNING: `dkms install --no-depmod nvidia/580.1 -k 2-1' exited 10\n\
         ==> dkms install --no-depmod r8168/8.0 -k 2-1\n\
         ==> WARNING: `dkms install --no-depmod r8168/8.0 -k 2-1' exited 77\n\
         ==> ERROR: Missing 2-1 kernel headers for module zfs/2.4.\n\
         ==> ERROR: Missing 2-1 kernel headers for module zfs/2.4.\n\
         ==> WARNING: Possibly missing firmware for module: 'qat_420xx'\n",
    )
    .unwrap();
    sandbox.hook(
        "70-dkms-install",
        "[Trigger]\nType = Package\nOperation = Upgrade\nTarget = linux\n\n[Action]\n\
         When = PostTransaction\n\
         Exec = /bin/sh -c 'while read -r line; do echo \"$line\"; done < /said'\n",
    );

    let record = run(&sandbox, &mut Recorded::new());

    assert_eq!(record.outcome, Outcome::Installed, "{record:#?}");
    assert_eq!(
        record.errors,
        [
            "70-dkms-install.hook: `dkms install --no-depmod nvidia/580.1 -k 2-1' exited 10",
            "70-dkms-install.hook: Missing 2-1 kernel headers for module zfs/2.4.",
        ]
    );
}

/// Snapper's record of a pre snapshot taken now, as snap-pac takes one as
/// a commit starts.
fn pre_snapshot(sandbox: &Sandbox, number: u64) {
    let dir = sandbox.root().join(".snapshots").join(number.to_string());
    fs::create_dir_all(&dir).unwrap();
    let date = jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S");
    fs::write(
        dir.join("info.xml"),
        format!(
            "<?xml version=\"1.0\"?>\n<snapshot>\n  <type>pre</type>\n  <num>{number}</num>\n  \
             <date>{date}</date>\n  <description>saferupdated</description>\n</snapshot>\n"
        ),
    )
    .unwrap();
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_whose_package_cannot_be_had_is_finished_once_it_can() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));
    cut_short(&sandbox, None);
    pre_snapshot(&sandbox, 7);
    fs::remove_file(sandbox.path("cache/editor-2-1-any.pkg.tar.zst")).unwrap();
    let offered = sandbox.path("mirror/core/editor-2-1-any.pkg.tar.zst");
    let aside = sandbox.path("editor-2-1-any.pkg.tar.zst");
    fs::rename(&offered, &aside).unwrap();

    let refused = finish(&sandbox);
    fs::rename(&aside, &offered).unwrap();
    let record = finish(&sandbox);

    assert_eq!(refused.outcome, Outcome::Refused, "{refused:#?}");
    let said = refused.errors.join("\n");
    assert!(said.contains("cannot be finished safely"), "{said}");
    assert!(said.contains("start it from snapshot 7, of "), "{said}");
    assert_finished(&sandbox, &record);
}

/// A cut can leave what had just downloaded empty. It downloads again, from
/// CachyOS's archive when the mirror has it no more, whether it came from a
/// repository or from the archive.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_with_a_damaged_download_is_finished_with_another_copy() {
    let _serial = installing();
    let rules = rules_with("[boot.archive]\nrepositories = [\"other\", \"core\"]\n");
    for (mirror_has_it, from_a_repository) in [(true, true), (false, true), (false, false)] {
        let mut sandbox =
            kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));
        cut_short(&sandbox, None);
        let file = "editor-2-1-any.pkg.tar.zst";
        let cached = sandbox.path("cache").join(file);
        fs::write(&cached, "").unwrap();
        if !mirror_has_it {
            let archive = sandbox.path("archive/core");
            fs::create_dir_all(&archive).unwrap();
            fs::rename(sandbox.path("mirror/core").join(file), archive.join(file)).unwrap();
            let archive = sandbox.path("archive");
            sandbox.target.archive = Some(format!("file://{}/", archive.display()));
        }
        if !from_a_repository {
            let path = sandbox.path("state/installing.json");
            let mut kept: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let mut adds = kept["adds"].as_array_mut().unwrap().iter_mut();
            adds.find(|add| add["name"] == "editor").unwrap()["source"] =
                serde_json::json!({"kind": "file", "path": cached, "checked": "remote"});
            fs::write(&path, kept.to_string()).unwrap();
        }

        let record = update(&sandbox, &rules).finish().unwrap();

        assert_finished(&sandbox, &record);
    }
}

/// Cut short in its first package, one not installed before, a run leaves
/// nothing in the database but that package's entry, half made. The first
/// try clears it.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_in_a_new_package_is_finished_at_the_second_try() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1")])
        .repo("core", [pkg("editor", "1-1")])
        .mirror(
            "core",
            [
                pkg("editor", "2-1").depends("spelling"),
                pkg("spelling", "1-1").payload(32 << 20),
            ],
        )
        .sandbox(&[None], &[]);
    cut_short(&sandbox, Some("spelling"));
    assert!(sandbox.db().join("local/spelling-1-1").exists());
    fs::remove_file(sandbox.path("cache/editor-2-1-any.pkg.tar.zst")).unwrap();
    let offered = sandbox.path("mirror/core/editor-2-1-any.pkg.tar.zst");
    let aside = sandbox.path("editor-2-1-any.pkg.tar.zst");
    fs::rename(&offered, &aside).unwrap();

    refused(&sandbox);
    fs::rename(&aside, &offered).unwrap();
    let record = finish(&sandbox);

    assert_eq!(record.outcome, Outcome::Finished, "{record:#?}");
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(sandbox.installed("spelling").as_deref(), Some("1-1"));
}

/// The lock removed since, as pacman's documentation tells a person to,
/// says only that nothing holds it now.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_whose_lock_was_removed_since_is_finished_all_the_same() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));
    cut_short(&sandbox, None);
    fs::remove_file(sandbox.db().join("db.lck")).unwrap();

    let record = finish(&sandbox);

    assert_finished(&sandbox, &record);
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn with_no_run_cut_short_finishing_records_nothing() {
    let _serial = installing();
    let sandbox = editor_machine().sandbox(&[None], &[]);
    let rules = Rules::default();

    assert!(update(&sandbox, &rules).finish().is_none());
    assert!(!sandbox.target.last_run().exists());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_removal_before_a_run_was_cut_short_is_in_the_record_of_its_finish() {
    let _serial = installing();
    let codec = || library("codec", "1-1").pulled_in();

    let cut = player_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}"));
    let partway = makes_way_for(cut, codec()).sandbox(&[None], &[]);
    partway.with_shell();
    cut_short(&partway, None);
    assert_eq!(partway.installed("codec"), None);
    assert_eq!(partway.installed("player").as_deref(), Some("1-1"));
    let record = finish(&partway);
    assert_eq!(record.outcome, Outcome::Finished, "{record:#?}");
    assert_made_way(&partway, &record);

    let in_hooks = makes_way_for(player_2(), codec()).sandbox(&[None], &[]);
    in_hooks.with_shell();
    cut_hook(&in_hooks, "PostTransaction");
    cut_short(&in_hooks, None);
    assert_eq!(in_hooks.installed("player").as_deref(), Some("2-1"));
    let record = finish(&in_hooks);
    assert_eq!(record.outcome, Outcome::Finished, "{record:#?}");
    assert_made_way(&in_hooks, &record);
}

/// Finishing cut short in its turn, before it changed anything, still
/// finishes at the start after, from where the first run began.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_cut_short_twice_is_finished_at_the_next_start() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));
    sandbox.hook(
        "00-cut-again",
        "[Trigger]\nType = Package\nOperation = Upgrade\nTarget = *\n\n[Action]\n\
         When = PreTransaction\nExec = /bin/sh -c '[ ! -e /cut ] || [ -e /cut-again ] || \
         { echo > /cut-again; kill -9 $PPID; }'\n",
    );

    cut_short(&sandbox, None);
    cut_short_in(&sandbox, None, true);
    assert!(sandbox.root().join("cut-again").exists());
    let record = finish(&sandbox);

    assert_finished(&sandbox, &record);
}

/// An install that fails partway skips the hooks, as a cut does, and is
/// finished at the next start too. Here a file where libalpm makes the
/// editor's database entry stops it, after the kernel installed.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_run_that_failed_partway_is_finished_at_the_next_start() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2());
    let obstacle = sandbox.db().join("local/editor-2-1");
    fs::write(&obstacle, "a file where libalpm makes a directory").unwrap();

    let failed = run(&sandbox, &mut Recorded::new());
    assert_eq!(failed.outcome, Outcome::Failed, "{failed:#?}");
    assert!(
        failed
            .errors
            .iter()
            .any(|error| error.contains("installs again at the next start")),
        "{failed:#?}"
    );
    assert_eq!(sandbox.installed("linux").as_deref(), Some("2-1"));
    assert_eq!(boot_image(&sandbox), None, "no hook ran");
    assert!(sandbox.path("state/installing.json").exists());
    fs::remove_file(&obstacle).unwrap();
    let record = finish(&sandbox);

    assert_finished(&sandbox, &record);
}

/// The package's goes beside it, as pacman leaves it.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn finishing_keeps_a_changed_configuration_file() {
    let _serial = installing();
    let sandbox = Machine::new()
        .installed([pkg("editor", "1-1")
            .file("etc/editor.conf", b"stock".to_vec())
            .backup("etc/editor.conf")])
        .repo("core", [pkg("editor", "1-1")])
        .mirror(
            "core",
            [pkg("editor", "2-1")
                .file("etc/editor.conf", b"new".to_vec())
                .backup("etc/editor.conf")
                .payload(32 << 20)],
        )
        .sandbox(&[None], &[]);
    sandbox.with_shell();
    fs::create_dir_all(sandbox.root().join("etc")).unwrap();
    fs::write(sandbox.root().join("etc/editor.conf"), "mine").unwrap();

    cut_short(&sandbox, Some("editor"));
    let record = finish(&sandbox);

    assert_eq!(record.outcome, Outcome::Finished, "{record:#?}");
    assert_eq!(sandbox.installed("editor").as_deref(), Some("2-1"));
    assert_eq!(
        fs::read_to_string(sandbox.root().join("etc/editor.conf")).unwrap(),
        "mine"
    );
    assert_eq!(
        fs::read_to_string(sandbox.root().join("etc/editor.conf.pacnew")).unwrap(),
        "new"
    );
}

fn refused(sandbox: &Sandbox) -> String {
    let record = finish(sandbox);
    assert_eq!(record.outcome, Outcome::Refused, "{record:#?}");
    record.errors.join("\n")
}

/// A lock taken since the run was cut short, here on the inode its own had,
/// is another program's, and is never broken.
#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_lock_taken_since_a_run_was_cut_short_is_left_alone() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));
    cut_short(&sandbox, None);
    let lock = sandbox.db().join("db.lck");
    fs::remove_file(&lock).unwrap();
    thread::sleep(Duration::from_millis(20));
    fs::write(&lock, "").unwrap();

    let said = refused(&sandbox);

    assert!(said.contains("pacman's database is locked"), "{said}");
    assert!(lock.exists());
    assert_eq!(sandbox.installed("editor").as_deref(), Some("1-1"));
    assert!(sandbox.path("state/installing.json").exists());
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_record_that_cannot_be_read_is_refused_and_can_be_discarded() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));
    cut_short(&sandbox, None);
    fs::write(sandbox.path("state/installing.json"), "{").unwrap();
    let rules = Rules::default();

    let said = refused(&sandbox);
    let discarded = update(&sandbox, &rules).discard().unwrap();

    assert!(said.contains("cannot be finished safely"), "{said}");
    assert!(said.contains("saferupdate finish --discard"), "{said}");
    assert!(!said.contains("1970"), "{said}");
    assert_eq!(discarded, Some(Vec::new()));
    assert!(!sandbox.path("state/installing.json").exists());
    assert!(
        sandbox.db().join("db.lck").exists(),
        "whose lock it is cannot be told"
    );
}

#[test]
#[ignore = "installs packages: root in a throwaway container only"]
fn a_package_moved_to_a_third_version_is_refused_and_can_be_discarded() {
    let _serial = installing();
    let sandbox = kernel_machine(editor_2().scriptlet(&format!("pre_upgrade() {{ {CUT}; }}")));
    cut_short(&sandbox, None);
    let local = sandbox.db().join("local");
    let desc = fs::read_to_string(local.join("linux-2-1/desc")).unwrap();
    fs::write(
        local.join("linux-2-1/desc"),
        desc.replace("%VERSION%\n2-1", "%VERSION%\n3-1"),
    )
    .unwrap();
    fs::rename(local.join("linux-2-1"), local.join("linux-3-1")).unwrap();
    let rules = Rules::default();

    let said = refused(&sandbox);
    let discarded = update(&sandbox, &rules).discard().unwrap();

    assert!(
        said.contains("linux is at 3-1, which it was neither before nor to be"),
        "{said}"
    );
    assert_eq!(discarded, Some(vec!["linux".to_owned()]));
    assert_eq!(sandbox.locks_left(), Vec::<std::path::PathBuf>::new());
    assert!(update(&sandbox, &rules).finish().is_none());
}
