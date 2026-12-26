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
use crate::sources::{Releases, Unavailable};
use crate::web::PkgInfo;
use alpm::vercmp;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

const GPGV: &str = "/usr/bin/gpgv";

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
    let name = &kept.name;
    let unreadable = |unavailable: Unavailable| {
        format!(
            "GateIron's release of {name} could not be read, so it was not checked: \
             {unavailable}: {}",
            unavailable.source
        )
    };
    let release = releases.latest(latest).map_err(unreadable)?;
    if vercmp(release.version(), kept.build.version.as_str()) != Ordering::Greater {
        return Ok(None);
    }
    let mut update = ForeignUpdate {
        name: name.clone(),
        base: name.clone(),
        version: release.version().to_owned(),
        change: ForeignChange::Upgrade {
            from: kept.build.version.clone(),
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
        file: None,
    };
    let keys = rules.gateiron_keys();
    if keys.is_empty() {
        return Ok(Some((update, Some(Unsigned::NoKey))));
    }
    if manager.requires_signed_files() {
        return Ok(Some((update, Some(Unsigned::KeyringRequired))));
    }
    let downloaded = releases.download(&release).map_err(unreadable)?;
    let Some(signature) = &downloaded.signature else {
        return Ok(Some((update, Some(Unsigned::NoSignature))));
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
        return Ok(Some((update, Some(Unsigned::BadSignature))));
    }
    let pkginfo = PkgInfo::read(&downloaded.file).map_err(|error| {
        format!(
            "GateIron's release {} of {name} is not a package: {error}",
            release.tag
        )
    })?;
    if pkginfo.name != *name
        || vercmp(pkginfo.version.as_str(), release.version()) != Ordering::Equal
    {
        return Err(format!(
            "GateIron's release {} of {name} holds {} {}, so it was not installed",
            release.tag, pkginfo.name, pkginfo.version
        ));
    }
    update.version = pkginfo.version;
    update.depends = pkginfo.relations.depends;
    update.file = Some(downloaded.file);
    Ok(Some((update, None)))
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
