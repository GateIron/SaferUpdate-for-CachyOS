// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Temporary: GateIron's own packages, updated from their newest release on
//! GitHub until they are on the AUR, when this module goes, with the rules'
//! `[gateiron]` and what reads them.
//!
//! A release newer than the package installed is downloaded, and counts
//! only when it is signed by one of the keys the rules give, as gpgv finds
//! against those keys alone. Its package is then an update built
//! elsewhere: it waits with what it is built on, and installs with the rest
//! of the update, in the same transaction, checked against the plan.

use crate::plan::{Built, ForeignChange, ForeignUpdate, HoldReason, Origin, Unsigned};
use crate::planner::{Kept, PackageManager, Pending};
use crate::rules::Rules;
use crate::sources::{Release, Releases, Unavailable};
use crate::web::PkgInfo;
use alpm::vercmp;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

const GPGV: &str = "/usr/bin/gpgv";

/// SaferUpdate's own package.
pub(crate) const OWN: &str = "saferupdate";

/// The updates from GateIron's releases, and what could not be checked.
#[derive(Default)]
pub(crate) struct Found {
    pub updates: Vec<ForeignUpdate>,
    /// The updates that wait before anything is planned, by name: those
    /// whose release does not count as signed.
    pub barred: BTreeMap<String, HoldReason>,
    pub warnings: Vec<String>,
}

/// The updates to GateIron's packages that `pending` keeps, from their
/// newest releases.
pub(crate) fn updates(
    pending: &Pending,
    manager: &impl PackageManager,
    rules: &Rules,
    releases: &mut dyn Releases,
) -> Found {
    let mut found = Found::default();
    for (name, latest) in rules.gateiron_packages() {
        let Some(kept) = pending
            .kept
            .iter()
            .find(|kept| kept.foreign && kept.name == name)
        else {
            continue;
        };
        match update(kept, latest, manager, rules, releases) {
            Ok(None) => {}
            Ok(Some((update, unsigned))) => {
                if let Some(problem) = unsigned {
                    let reason = HoldReason::UnsignedRelease { problem };
                    found.barred.insert(name.to_owned(), reason);
                }
                found.updates.push(update);
            }
            Err(warning) => found.warnings.push(warning),
        }
    }
    found
}

/// The update to `kept` from its newest release, whose file is at the
/// address `latest` redirects to, when that is newer; with what keeps the
/// release from counting as signed, if anything. Nothing is downloaded
/// that could not count.
///
/// # Errors
///
/// What could not be checked, as a warning.
fn update(
    kept: &Kept,
    latest: &str,
    manager: &impl PackageManager,
    rules: &Rules,
    releases: &mut dyn Releases,
) -> Result<Option<(ForeignUpdate, Option<Unsigned>)>, String> {
    let (name, version) = (&kept.name, &kept.build.version);
    let Some(release) = newest(name, version, latest, releases)? else {
        return Ok(None);
    };
    let signed_files = manager.requires_signed_files();
    released(name, version, &release, signed_files, rules, releases).map(Some)
}

/// The newest release of the package `name`, when it is newer than the
/// `installed` version and the rules list the package.
///
/// # Errors
///
/// What could not be checked, for a person to read.
pub(crate) fn newer(
    name: &str,
    installed: &str,
    rules: &Rules,
    releases: &mut dyn Releases,
) -> Result<Option<Release>, String> {
    let mut listed = rules.gateiron_packages();
    match listed.find(|(listed, _)| *listed == name) {
        Some((_, latest)) => newest(name, installed, latest, releases),
        None => Ok(None),
    }
}

fn newest(
    name: &str,
    installed: &str,
    latest: &str,
    releases: &mut dyn Releases,
) -> Result<Option<Release>, String> {
    let release = releases
        .latest(latest)
        .map_err(|unavailable| unreadable(name, &unavailable))?;
    let newer = vercmp(release.version(), installed) == Ordering::Greater;
    Ok(newer.then_some(release))
}

fn unreadable(name: &str, unavailable: &Unavailable) -> String {
    format!(
        "GateIron's release of {name} could not be read, so it was not checked: \
         {unavailable}: {}",
        unavailable.source
    )
}

/// The update from the `installed` version of the package `name` to
/// `release`, downloaded, with what keeps the release from counting as
/// signed, if anything: `signed_files` when pacman refuses a file its own
/// keyring does not vouch for. Nothing is downloaded that could not count.
///
/// # Errors
///
/// What could not be checked, for a person to read.
pub(crate) fn released(
    name: &str,
    installed: &str,
    release: &Release,
    signed_files: bool,
    rules: &Rules,
    releases: &mut dyn Releases,
) -> Result<(ForeignUpdate, Option<Unsigned>), String> {
    let mut update = ForeignUpdate {
        name: name.to_owned(),
        base: name.to_owned(),
        version: release.version().to_owned(),
        change: ForeignChange::Upgrade {
            from: installed.to_owned(),
        },
        origin: Origin::GateIron,
        built: Built::Prebuilt,
        depends: Vec::new(),
        make_depends: Vec::new(),
        provides: Vec::new(),
        rebuild: None,
        maintainer: None,
        comaintainers: BTreeSet::new(),
        last_modified: 0,
        out_of_date: None,
        size: None,
        downloaded: false,
        file: None,
    };
    let keys = rules.gateiron_keys();
    if keys.is_empty() {
        return Ok((update, Some(Unsigned::NoKey)));
    }
    if signed_files {
        return Ok((update, Some(Unsigned::KeyringRequired)));
    }
    let downloaded = releases
        .download(release)
        .map_err(|unavailable| unreadable(name, &unavailable))?;
    let Some(signature) = &downloaded.signature else {
        return Ok((update, Some(Unsigned::NoSignature)));
    };
    let good = gpgv(keys, signature, &downloaded.file).map_err(|error| {
        format!(
            "the signature of GateIron's release {} of {name} could not be checked: {error}",
            release.tag
        )
    })?;
    if !good {
        // Kept, a file replaced in the release would never download again.
        let _ = fs::remove_file(&downloaded.file);
        return Ok((update, Some(Unsigned::BadSignature)));
    }
    let pkginfo = PkgInfo::read(&downloaded.file).map_err(|error| {
        format!(
            "GateIron's release {} of {name} is not a package: {error}",
            release.tag
        )
    })?;
    if pkginfo.name != name
        || vercmp(pkginfo.version.as_str(), release.version()) != Ordering::Equal
    {
        return Err(format!(
            "GateIron's release {} of {name} holds {} {}, so it was not installed",
            release.tag, pkginfo.name, pkginfo.version
        ));
    }
    update.version = pkginfo.version;
    update.depends = pkginfo.relations.depends;
    update.size = fs::metadata(&downloaded.file).ok().map(|file| file.len());
    update.downloaded = true;
    update.file = Some(downloaded.file);
    Ok((update, None))
}

/// Whether `signature` is a good signature of `file` by one of `keys`, as
/// gpgv, which trusts every key in the keyring it is given and no other,
/// finds it.
fn gpgv(keys: &[u8], signature: &Path, file: &Path) -> io::Result<bool> {
    let home = tempfile::tempdir()?;
    let keyring = home.path().join("keyring.gpg");
    fs::write(&keyring, keys)?;
    let output = Command::new(GPGV)
        .arg("--homedir")
        .arg(home.path())
        .arg("--keyring")
        .arg(&keyring)
        .args(["--status-fd", "1"])
        .arg(signature)
        .arg(file)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    // gpgv succeeds for a signature by an expired or revoked key too, which
    // GOODSIG leaves out. A key counts as revoked only once its revocation
    // is in the keys the rules give.
    let good = String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.starts_with("[GNUPG:] GOODSIG "));
    Ok(output.status.success() && good)
}
