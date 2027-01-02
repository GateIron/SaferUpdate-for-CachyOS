// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What an update from the AUR that waits changes in its build besides its
//! version, for a person to see before it installs: where it downloads from,
//! and its build script. Both are how a package taken over usually turns bad.
//!
//! The AUR's own git has each build there was. None of it is run. The answers
//! are kept, so each update is asked about once.

use super::{Builder, GIT, Place, Srcinfo};
use crate::atomic;
use crate::foreign::is_component;
use crate::plan::{BuildChange, ForeignUpdate};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long one package's history may take to fetch and read.
const READING: Duration = Duration::from_secs(20);

/// How far back the build installed is looked for, in commits.
const MOST_COMMITS: &str = "500";

/// How long what could not be told is not asked again, in seconds.
const UNKNOWN_FOR: u64 = 24 * 3600;

/// The files of a build that are not part of it: how it is described, and what
/// others may do with it.
const NOT_BUILT: &[&str] = &[
    ":(exclude).SRCINFO",
    ":(exclude).gitignore",
    ":(exclude).nvchecker.toml",
    ":(exclude)LICENSE",
    ":(exclude)LICENSES",
    ":(exclude)REUSE.toml",
];

/// What each update changes, by its source package's name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(in crate::apply) struct Scripts(BTreeMap<String, Compared>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Compared {
    /// The version installed then.
    from: String,
    /// When the build last changed in the AUR, in seconds since the Unix
    /// epoch.
    last_modified: i64,
    /// None when it could not be told.
    changes: Option<Vec<BuildChange>>,
    /// When it was asked, in seconds since the Unix epoch.
    at: u64,
}

impl Scripts {
    /// Empty when it cannot be read: each build is asked about again.
    pub(in crate::apply) fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(in crate::apply) fn save(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        atomic::write(path, &json, 0o644)
    }

    /// What `update` changes, as far as is known.
    pub(in crate::apply) fn of(&self, update: &ForeignUpdate) -> Vec<BuildChange> {
        let known = self.known(update).and_then(|known| known.changes.clone());
        known.unwrap_or_default()
    }

    fn known(&self, update: &ForeignUpdate) -> Option<&Compared> {
        self.0.get(&update.base).filter(|known| {
            known.last_modified == update.last_modified
                && Some(known.from.as_str()) == update.installed()
        })
    }

    /// Finds what each of `updates` changes, unless it is known, and forgets
    /// every other build. Once `compare` fails or no time `is_left`, the rest
    /// are left to the next check.
    pub(in crate::apply) fn learn(
        &mut self,
        updates: &[&ForeignUpdate],
        now: u64,
        is_left: impl Fn() -> bool,
        compare: &mut dyn FnMut(&ForeignUpdate) -> Option<Vec<BuildChange>>,
    ) {
        let mut next = BTreeMap::new();
        let mut readable = true;
        for update in updates {
            let Some(from) = update.installed() else {
                continue;
            };
            if next.contains_key(&update.base) {
                continue;
            }
            let known = self
                .known(update)
                .filter(|known| known.changes.is_some() || now.abs_diff(known.at) < UNKNOWN_FOR);
            if let Some(known) = known {
                next.insert(update.base.clone(), known.clone());
            } else if readable && is_left() {
                let changes = compare(update);
                readable = changes.is_some();
                next.insert(
                    update.base.clone(),
                    Compared {
                        from: from.to_owned(),
                        last_modified: update.last_modified,
                        changes,
                        at: now,
                    },
                );
            }
        }
        self.0 = next;
    }
}

impl Builder {
    /// What `update` changes since the build installed: that of the commit
    /// `built`, if SaferUpdate built it, or else the first of its version.
    pub(in crate::apply) fn compare(
        &self,
        update: &ForeignUpdate,
        built: Option<&str>,
    ) -> io::Result<Vec<BuildChange>> {
        if !is_component(&update.base) {
            return Err(io::Error::other(format!("{} is no name", update.base)));
        }
        // No package's directory: a name does not start with a dot.
        let place = Place {
            deadline: Instant::now() + READING,
            ..self.prepare(".script")?
        };
        let url = format!("{}/{}.git", self.git, update.base);
        let clone = ["clone", "--quiet", "--no-checkout", "--", &url, "repo"];
        self.run(&place, &place.dir, GIT, &clone, &tempfile::tempfile()?)?;
        let version = |commit: &str, said: &str| {
            let of = format!("{commit}:.SRCINFO:");
            let lines = said.lines().filter_map(|line| line.strip_prefix(&of));
            Srcinfo::parse(&lines.collect::<Vec<_>>().join("\n")).version()
        };
        let log = ["log", "--format=%H", "-n", MOST_COMMITS];
        let commits = self.capture(&place, GIT, &log)?;
        let commits: Vec<&str> = commits.lines().collect();
        let mut grep = vec!["grep", "-E", "^\\s*(epoch|pkgver|pkgrel) = "];
        grep.extend(&commits);
        grep.extend(["--", ".SRCINFO"]);
        let versions = self.capture(&place, GIT, &grep)?;
        let is = |commit: &&&str, wanted: &str| version(commit, &versions) == wanted;
        let new = commits.first().filter(|new| is(new, &update.version));
        let new = new.ok_or_else(|| io::Error::other("it changed since the plan"))?;
        // Whoever took the package over could push another build of the version
        // installed before the new one, so the first is the one compared.
        let installed = update.installed().unwrap_or_default();
        let first = || commits.iter().rfind(|old| is(old, installed)).copied();
        let old = built
            .filter(|built| commits.contains(built) && is(&built, installed))
            .or_else(first)
            .ok_or_else(|| io::Error::other(format!("it has no build of {installed}")))?;

        let show = |commit: &str, file: &str| {
            self.capture(&place, GIT, &["show", &format!("{commit}:{file}")])
        };
        let read = |commit: &str| -> io::Result<Script> {
            Ok(Script {
                info: Srcinfo::parse(&show(commit, ".SRCINFO")?),
                pkgbuild: show(commit, "PKGBUILD")?,
            })
        };
        let mut diff = vec![
            "diff",
            "--name-only",
            old,
            new,
            "--",
            ".",
            ":(exclude)PKGBUILD",
        ];
        diff.extend(NOT_BUILT);
        let others = self.capture(&place, GIT, &diff)?;
        Ok(changes(&read(old)?, &read(new)?, !others.trim().is_empty()))
    }
}

/// A build, as the AUR has it.
struct Script {
    info: Srcinfo,
    pkgbuild: String,
}

/// What the build `new` changes of `old`, with `others` when files besides the
/// PKGBUILD changed.
fn changes(old: &Script, new: &Script, others: bool) -> Vec<BuildChange> {
    let mut changes = Vec::new();
    let before = places(&old.info);
    if places(&new.info)
        .iter()
        .any(|place| !before.contains(place))
    {
        changes.push(BuildChange::DownloadAddress);
    }
    if others || rest(&old.pkgbuild) != rest(&new.pkgbuild) {
        changes.push(BuildChange::Script);
    }
    changes
}

/// Where a build's sources are downloaded from: each address without the name
/// of the file, and without what changes from one version to the next.
fn places(info: &Srcinfo) -> BTreeSet<String> {
    let sources = info.sources.iter().filter_map(|source| {
        let address = source.split_once("::").map_or(&**source, |(_, url)| url);
        let (scheme, rest) = address.split_once("://")?;
        let rest = rest.split(['#', '?']).next().unwrap_or(rest);
        let mut parts: Vec<&str> = rest.split('/').collect();
        // A repository's last part is its own name, not a file's.
        if !scheme.contains('+') && parts.len() > 1 {
            parts.pop();
        }
        let host = parts.remove(0).to_lowercase();
        let parts = parts.iter().enumerate();
        let path = parts.map(|(at, part)| without_version(at, part, &info.pkgver));
        Some(format!(
            "{scheme}://{host}/{}",
            path.collect::<Vec<_>>().join("/")
        ))
    });
    sources.collect()
}

/// The part `at` of an address's path, with a star for what names a version.
/// The first two often name whose the file is, as on GitHub, so a number in
/// them counts only if it is all there is or is the version built.
fn without_version(at: usize, part: &str, version: &str) -> String {
    let numeric = |c: char| c.is_ascii_digit() || "._-".contains(c);
    let is_number = part.strip_prefix('v').unwrap_or(part).chars().all(numeric);
    let is_hash = part.len() >= 12 && part.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if is_number || is_hash {
        return "*".to_owned();
    }
    let part = if version.is_empty() {
        part.to_owned()
    } else {
        part.replace(version, "*")
    };
    if at < 2 {
        return part;
    }
    let mut masked = String::new();
    for c in part.chars() {
        if !c.is_ascii_digit() {
            masked.push(c);
        } else if !masked.ends_with('*') {
            masked.push('*');
        }
    }
    masked.replace("*.*", "*")
}

/// The lines of a PKGBUILD besides its version, its release and its checksums.
/// What is anything more than one of those stays.
fn rest(pkgbuild: &str) -> Vec<&str> {
    let mut rest = Vec::new();
    let mut lines = pkgbuild.lines().map(str::trim_end);
    while let Some(line) = lines.next() {
        if is_version(line) {
            continue;
        }
        let Some(mut sums) = after_sums(line) else {
            rest.push(line);
            continue;
        };
        let mut array = vec![line];
        loop {
            let (inside, ended) = match sums.split_once(')') {
                Some((inside, after)) if after.trim().is_empty() => (inside, true),
                _ => (sums, false),
            };
            if !are_sums(inside) {
                rest.extend(array);
                break;
            }
            if ended {
                break;
            }
            let Some(line) = lines.next() else {
                rest.extend(array);
                break;
            };
            array.push(line);
            sums = line;
        }
    }
    rest
}

/// Whether `line` sets only the version or the release, to plain text.
fn is_version(line: &str) -> bool {
    let value = ["pkgver=", "pkgrel="]
        .iter()
        .find_map(|name| line.strip_prefix(name));
    value.is_some_and(|value| {
        let plain = |c: char| c.is_ascii_alphanumeric() || "._+:~'\"".contains(c);
        value.chars().all(plain)
    })
}

/// What follows the opening of an array of checksums, if `line` opens one.
fn after_sums(line: &str) -> Option<&str> {
    let (name, rest) = line.trim_start().split_once('=')?;
    let name = name.strip_suffix('+').unwrap_or(name);
    let (kind, arch) = name.split_once("sums").unwrap_or_default();
    let is_kind = [
        "ck", "md5", "sha1", "sha224", "sha256", "sha384", "sha512", "b2",
    ];
    let is_arch = arch.is_empty()
        || arch.starts_with('_') && arch.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (is_kind.contains(&kind) && is_arch).then(|| rest.strip_prefix('('))?
}

fn are_sums(text: &str) -> bool {
    text.split_whitespace().all(|word| {
        let word = word.trim_matches(['\'', '"']);
        word == "SKIP" || word.chars().all(|c| c.is_ascii_hexdigit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "\
# Maintainer: A Person
pkgname=app
pkgver=1.2.3
pkgrel=1
source=(\"https://example.com/app-$pkgver.tar.gz\" app.desktop)
sha256sums=('0a1b'
            'SKIP')
package() {
  install app
}
";

    fn script(version: &str, sources: &[&str], pkgbuild: &str) -> Script {
        let mut info = vec![format!("pkgver = {version}"), "pkgrel = 1".to_owned()];
        info.extend(sources.iter().map(|source| format!("source = {source}")));
        Script {
            info: Srcinfo::parse(&info.join("\n")),
            pkgbuild: pkgbuild.to_owned(),
        }
    }

    #[test]
    fn a_new_address_is_told_from_a_new_version_at_the_old_one() {
        let moved = [BuildChange::DownloadAddress];
        for (old, new, expected) in [
            (
                "app-1.2.3.tar.gz::https://github.com/a/app/archive/v1.2.3.tar.gz",
                "app-1.3.0.tar.gz::https://github.com/a/app/archive/v1.3.0.tar.gz",
                &[][..],
            ),
            (
                "https://github.com/a/app/releases/download/v1.2.3/app.tar.gz",
                "https://github.com/a/app/releases/download/v1.3.0/app.tar.gz",
                &[],
            ),
            (
                "https://example.com/stable/1.2/20261101/app.tar.gz",
                "https://example.com/stable/1.3/20261201/app.tar.gz",
                &[],
            ),
            (
                "https://example.com/production/0123456789abcdef/app.deb",
                "https://example.com/production/fedcba9876543210/app.deb",
                &[],
            ),
            (
                "git+https://github.com/a/app.git#tag=v1.2.3",
                "git+https://github.com/a/app.git#commit=0123456789abcdef",
                &[],
            ),
            ("https://example.com/app", "app.patch", &[]),
            (
                "https://github.com/a/app/archive/v1.2.3.tar.gz",
                "https://github.com/a1/app/archive/v1.3.0.tar.gz",
                &moved,
            ),
            (
                "https://github.com/team1/app/archive/v1.2.3.tar.gz",
                "https://github.com/team2/app/archive/v1.3.0.tar.gz",
                &moved,
            ),
            (
                "git+https://github.com/a/app.git",
                "git+https://github.com/a/app2.git",
                &moved,
            ),
            (
                "https://example.com/app.tar.gz",
                "https://example.net/app.tar.gz",
                &moved,
            ),
            (
                "https://example.com/app.tar.gz",
                "http://example.com/app.tar.gz",
                &moved,
            ),
            ("app.patch", "https://example.com/app.patch", &moved),
        ] {
            let old = script("1.2.3", &[old], OLD);
            let new_script = script("1.3.0", &[new], OLD);
            assert_eq!(changes(&old, &new_script, false), expected, "{new}");
        }
    }

    #[test]
    fn a_script_changes_by_more_than_its_version_and_checksums() {
        let replace = |from: &str, to: &str| {
            assert!(OLD.contains(from), "{from}");
            OLD.replace(from, to)
        };
        for (new, others, changes_it) in [
            (replace("1.2.3\npkgrel=1", "1.3.0\npkgrel=2"), false, false),
            (replace("0a1b", "ffff"), false, false),
            (
                replace("('0a1b'\n            'SKIP')", "('ffff' 'SKIP' 'eeee')"),
                false,
                false,
            ),
            (OLD.to_owned(), true, true),
            (replace("install app", "install app; curl x"), false, true),
            (replace("pkgver=1.2.3", "pkgver=1.3; curl x"), false, true),
            (replace("pkgver=1.2.3", "pkgver=$(curl x)"), false, true),
            (replace("'SKIP')", "'SKIP'); curl x"), false, true),
            (replace("'SKIP')", "$(curl x))"), false, true),
            (replace("'SKIP')", "'SKIP'"), false, true),
        ] {
            let expected = if changes_it {
                vec![BuildChange::Script]
            } else {
                Vec::new()
            };
            let (old, new_script) = (script("1", &[], OLD), script("2", &[], &new));
            assert_eq!(changes(&old, &new_script, others), expected, "{new}");
        }
    }
}
