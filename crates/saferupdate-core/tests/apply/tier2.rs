// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What is very unlikely to break, tested every week.

use super::*;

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
        let faults = record.faults.as_deref().unwrap();
        assert_eq!(faults, record.errors);
        if outcome == Outcome::Installed {
            continue;
        }
        assert_eq!(faults.len(), 1);

        let path = sandbox.target.maintainers();
        let mut seen = Maintainers::load(&path);
        let failed = seen.packages.get_mut("r8168").unwrap();
        failed.failed.as_mut().unwrap().at -= 86_400;
        seen.save(&path).unwrap();

        // Told of once.
        let record = update(&sandbox, &rules).run(recorded.sources());

        assert_eq!(record.outcome, Outcome::NothingToInstall, "{record:#?}");
        assert_eq!(record.errors, [""; 0]);
        // No restart is offered over it until the module installs.
        let kept = fs::read(sandbox.target.last_run()).unwrap();
        let kept: LastRun = serde_json::from_slice(&kept).unwrap();
        assert_eq!(kept.earlier.len(), 1);
        assert!(kept.earlier[0].errors[0].starts_with("r8168: "));
        let held = record.held.iter().find(|held| held.name == "r8168");
        let HoldReason::BuildFailed { again, .. } = held.unwrap().reason else {
            panic!("{held:?}");
        };
        let until_that_night = 7 * 86_400 - 18 * 3_600;
        assert!((again - until_that_night).abs_diff(record.finished.try_into().unwrap()) < 60);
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
    assert_eq!(refused.faults, Some(refused.errors[..1].to_vec()));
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
