// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Temporary, with the rules' `[gateiron]`: updates to GateIron's own
//! packages from their newest releases, on small made-up machines through
//! the real libalpm, with GitHub's redirects as recorded and releases
//! signed by keys made for each test.

mod support;

use saferupdate_core::plan::{Built, HoldReason, Origin, Plan, Status, Unsigned};
use saferupdate_core::rules::Rules;
use support::{
    Machine, Pkg, Recorded, Signer, days_ago, foreign, holds, installs, pkg, program_linking,
    rules_with,
};

const LATEST: &str = "https://github.com/GateIron/Logout-Screen-Plus/releases/latest/download/logout-screen-plus.pkg.tar.zst";
const RELEASE: &str = "https://github.com/GateIron/Logout-Screen-Plus/releases/download/v0.8.0/logout-screen-plus.pkg.tar.zst";

fn machine() -> Machine {
    with_installed("0.7.0-1")
}

/// Logout Screen Plus `version` installed, beside a Qt whose new series
/// waits.
fn with_installed(version: &str) -> Machine {
    Machine::new()
        .installed([
            pkg("logout-screen-plus", version),
            pkg("qt6-base", "6.12.1-1"),
            pkg("plasma-workspace", "6.5.0-1"),
        ])
        .repo(
            "extra",
            [
                pkg("qt6-base", "6.13.0-1").built(days_ago(2)),
                pkg("plasma-workspace", "6.5.0-1"),
            ],
        )
}

/// `package` as its release 0.8.0, unsigned.
fn release(package: &Pkg) -> Recorded {
    Recorded::new()
        .redirect(LATEST, RELEASE)
        .release_file(RELEASE, package.build())
}

fn signed(package: &Pkg, signer: &Signer) -> Recorded {
    let built = package.build();
    release(package).release_file(&format!("{RELEASE}.sig"), signer.sign(&built))
}

fn lsp() -> Pkg {
    pkg("logout-screen-plus", "0.8.0-1").depends("plasma-workspace")
}

fn status(plan: &Plan) -> &Status {
    &foreign(plan, "logout-screen-plus").status
}

fn unsigned(problem: Unsigned) -> Status {
    Status::Hold {
        reason: HoldReason::UnsignedRelease { problem },
    }
}

#[test]
fn a_signed_release_installs_as_an_update_from_gateiron() {
    let signer = Signer::new();
    let mut recorded = signed(&lsp(), &signer);

    let plan = machine().plan_with(&signer.rules(), &mut recorded);

    let entry = foreign(&plan, "logout-screen-plus");
    assert_eq!(entry.status, Status::Install);
    assert_eq!(entry.update.origin, Origin::GateIron);
    assert_eq!(entry.update.built, Built::Prebuilt);
    assert_eq!(entry.update.version, "0.8.0-1");
    assert_eq!(entry.update.installed(), Some("0.7.0-1"));
    assert_eq!(entry.update.depends, ["plasma-workspace"]);
    let file = entry.update.file.as_deref().expect("the release's file");
    assert_eq!(std::fs::read(file).unwrap(), lsp().build());
    assert_eq!(plan.gateiron_installs().count(), 1);
    assert_eq!(plan.builds().count(), 0, "nothing is built");
}

#[test]
fn a_release_waits_when_it_depends_on_a_held_package() {
    let signer = Signer::new();
    let package = lsp().depends("qt6-base>=6.13");

    let plan = machine().plan_with(&signer.rules(), &mut signed(&package, &signer));

    assert_eq!(
        status(&plan),
        &Status::Hold {
            reason: HoldReason::DependsOnHeld {
                waits_for: "qt6-base".to_owned(),
                dependency: "qt6-base>=6.13".to_owned(),
            },
        }
    );
    assert_eq!(plan.gateiron_installs().count(), 0);
}

#[test]
fn a_release_the_installed_build_of_a_held_package_does_for_installs() {
    let signer = Signer::new();
    let package = lsp().depends("qt6-base");

    let plan = machine().plan_with(&signer.rules(), &mut signed(&package, &signer));

    assert_eq!(status(&plan), &Status::Install);
}

/// As pacman does to SaferUpdate, which links its library and does not say so.
/// A fix for a flaw under attack is no exception, though it installs without
/// `bar-app`, which the AUR does not have: of that fix, only what does not need
/// the library goes ahead.
#[test]
fn a_library_waits_for_a_release_of_what_links_it() {
    let (signer, stranger) = (Signer::new(), Signer::new());
    let library = |name: &str, version: u32| {
        let soname = format!("{name}.so={version}-64");
        pkg(name, &format!("{version}-1")).provides(&soname)
    };
    let tools = |version| pkg("foo-tools", version).base("libfoo");
    let user = pkg("user", "2-1")
        .depends("libfoo=2-1")
        .depends("libbar=2-1");
    let linking = |library| program_linking(&[library], 1).0;
    let installed = pkg("logout-screen-plus", "0.7.0-1").file("usr/bin/lsp", linking("foo"));
    let declared = installed.clone().depends("libfoo.so=1-64");
    let package = pkg("logout-screen-plus", "0.8.0-1");
    let needs_old = package.clone().depends("libfoo.so=1-64");
    let needs_more = package.clone().depends("gone");
    for (installed, recorded, releases, goes) in [
        (&installed, signed(&package, &signer), 1, true),
        (&declared, signed(&package, &signer), 1, true),
        (&installed, signed(&needs_old, &signer), 1, false),
        (&installed, signed(&needs_more, &signer), 0, false),
        (&installed, signed(&package, &stranger), 0, false),
        (&installed, release(&package), 0, false),
        (&installed, Recorded::new(), 0, false),
        (&declared, Recorded::new(), 0, false),
    ] {
        let machine = Machine::new()
            .installed([library("libfoo", 1), library("libbar", 1), tools("1-1")])
            .installed([pkg("user", "1-1"), pkg("apart", "1-1"), installed.clone()])
            .installed([
                pkg("foo-app", "1-1").depends("libfoo.so=1-64"),
                pkg("bar-app", "1-1").file("usr/bin/bar", linking("bar")),
            ])
            .repo("extra", [library("libfoo", 2), library("libbar", 2)])
            .repo("fixes", [tools("2-1"), user.clone(), pkg("apart", "2-1")]);
        let mut recorded = recorded.in_aur("foo-app", "1-1", &[], &[]);
        for is_attacked in [false, true] {
            if is_attacked {
                for fixed in ["libfoo", "user", "apart"] {
                    recorded = recorded.flaw("CVE-2026-1", true, fixed, "1-1", "2-1");
                }
            }

            let plan = machine.plan_with(&signer.rules(), &mut recorded);

            assert_eq!(plan.gateiron_installs().count(), releases);
            installs(&plan, "apart");
            if goes {
                installs(&plan, "libfoo");
                installs(&plan, "foo-tools");
            } else {
                let reason = HoldReason::NeededByHeld {
                    waits_for: "logout-screen-plus".to_owned(),
                    dependency: "libfoo.so=1-64".to_owned(),
                };
                assert_eq!(holds(&plan, "libfoo"), &reason);
                holds(&plan, "foo-tools");
            }
            for name in ["libbar", "user"] {
                if goes && is_attacked {
                    installs(&plan, name);
                } else {
                    holds(&plan, name);
                }
            }
        }
    }
}

#[test]
fn a_release_no_newer_than_the_package_is_not_downloaded() {
    let signer = Signer::new();
    let mut recorded = signed(&lsp(), &signer);

    let plan = with_installed("0.8.0-1").plan_with(&signer.rules(), &mut recorded);

    assert_eq!(plan.foreign(), []);
    assert_eq!(recorded.releases.downloads, 0);
}

/// As where the administrator takes the shipped key out.
#[test]
fn without_a_key_in_the_rules_every_release_waits_undownloaded() {
    let signer = Signer::new();
    let mut recorded = signed(&lsp(), &signer);

    let plan = machine().plan_with(&rules_with("[gateiron]\nkeys = \"\"\n"), &mut recorded);

    assert_eq!(status(&plan), &unsigned(Unsigned::NoKey));
    assert_eq!(recorded.releases.downloads, 0);
}

#[test]
fn with_the_shipped_key_a_release_signed_by_another_waits() {
    let signer = Signer::new();
    let mut recorded = signed(&lsp(), &signer);

    let plan = machine().plan_with(&Rules::default(), &mut recorded);

    assert_eq!(status(&plan), &unsigned(Unsigned::BadSignature));
}

/// pacman would refuse the file, which no key in its keyring signed.
#[test]
fn a_release_waits_undownloaded_where_pacman_requires_signed_files() {
    let signer = Signer::new();
    let mut recorded = signed(&lsp(), &signer);
    let machine = machine().local_file_sig_level(&["PackageRequired"]);

    let plan = machine.plan_with(&signer.rules(), &mut recorded);

    assert_eq!(status(&plan), &unsigned(Unsigned::KeyringRequired));
    assert_eq!(recorded.releases.downloads, 0);
}

#[test]
fn a_release_without_a_signature_waits() {
    let signer = Signer::new();

    let plan = machine().plan_with(&signer.rules(), &mut release(&lsp()));

    assert_eq!(status(&plan), &unsigned(Unsigned::NoSignature));
}

#[test]
fn a_release_signed_by_another_key_waits_and_is_not_kept() {
    let (signer, stranger) = (Signer::new(), Signer::new());
    let mut recorded = signed(&lsp(), &stranger);

    let plan = machine().plan_with(&signer.rules(), &mut recorded);

    assert_eq!(status(&plan), &unsigned(Unsigned::BadSignature));
    // A file replaced in the release then downloads afresh.
    assert_eq!(recorded.releases.kept(), Vec::<std::path::PathBuf>::new());
}

/// gpgv accepts a signature by an expired key, saying EXPKEYSIG.
#[test]
fn a_release_signed_by_an_expired_key_waits() {
    let signer = Signer::expired();

    let plan = machine().plan_with(&signer.rules(), &mut signed(&lsp(), &signer));

    assert_eq!(status(&plan), &unsigned(Unsigned::BadSignature));
}

#[test]
fn a_release_changed_after_it_was_signed_waits() {
    let signer = Signer::new();
    let signature = signer.sign(&lsp().build());
    let mut recorded = release(&lsp().depends("something-else"))
        .release_file(&format!("{RELEASE}.sig"), signature);

    let plan = machine().plan_with(&signer.rules(), &mut recorded);

    assert_eq!(status(&plan), &unsigned(Unsigned::BadSignature));
}

#[test]
fn a_release_holding_another_package_is_not_installed() {
    let signer = Signer::new();
    let other = pkg("logout-screen-plus", "0.9.0-1");

    let plan = machine().plan_with(&signer.rules(), &mut signed(&other, &signer));

    assert_eq!(plan.foreign(), []);
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("v0.8.0")),
        "{:?}",
        plan.warnings()
    );
}

#[test]
fn a_listed_package_never_updates_from_the_aur() {
    let signer = Signer::new();
    let mut recorded = Recorded::new().in_aur("logout-screen-plus", "9.0.0-1", &[], &[]);

    let plan = machine().plan_with(&signer.rules(), &mut recorded);

    assert_eq!(plan.foreign(), []);
    assert!(
        plan.warnings()
            .iter()
            .any(|warning| warning.contains("logout-screen-plus could not be read")),
        "{:?}",
        plan.warnings()
    );
}
