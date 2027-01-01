// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! A run cut short while it installed, by a power cut or the service killed.
//!
//! libalpm writes each package's files in place and its database entry after,
//! syncs nothing, and runs the hooks that rebuild the boot images only once
//! every package has installed. So a cut leaves packages half written, or
//! missing from the database, and hooks that nothing will run again.
//!
//! Before each commit a run therefore keeps what the prepared transaction is
//! to do, in [`Installing`], and removes it once libalpm returns and what it
//! wrote is on disk. Found at the next start, it says what may be half done,
//! and how to do it again.

use crate::Error;
use crate::plan::InTheWay;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// What a commit is to do, kept while it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Installing {
    /// When the commit started, in seconds since the Unix epoch.
    pub(super) started: u64,
    pub(super) boot: String,
    pub(super) process: Process,
    /// pacman's lock, as the transaction took it.
    pub(super) lock: FileId,
    pub(super) adds: Vec<Add>,
    /// What it removes: packages replaced, or in conflict with one added.
    pub(super) removes: Vec<Removal>,
    /// The sonames it takes as installed, as the plan did.
    pub(super) assumed: Vec<String>,
    /// The packages the run added only to build the updates from the AUR.
    #[serde(default)]
    pub(super) build_only: BTreeSet<String>,
    /// Set when the commit finished and this record could not be removed.
    #[serde(default)]
    pub(super) done: bool,
    /// Set once a try at finishing it clears `leftovers`, which may have been
    /// all that showed a change.
    #[serde(default)]
    pub(super) cleared: bool,
}

/// A process, by its ID and when it started, as an ID is used again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Process {
    pub(super) id: u32,
    /// When it started, in clock ticks since the boot.
    pub(super) start: u64,
}

/// A file, by its device and inode, and when it last changed: a freed inode is
/// used again, for another file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FileId {
    pub(super) device: u64,
    pub(super) inode: u64,
    /// In nanoseconds since the Unix epoch.
    pub(super) changed: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Add {
    pub(super) name: String,
    pub(super) version: String,
    /// The version installed before, if any.
    pub(super) from: Option<String>,
    pub(super) source: Source,
    /// Whether it is to be marked as installed as a dependency.
    pub(super) dependency: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Source {
    /// A repository, from its file in pacman's cache.
    Repository { name: String },
    /// A file of its own.
    File { path: PathBuf, checked: Checked },
}

/// Which of pacman's levels a package's file was checked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Checked {
    /// `RemoteFileSigLevel`: a file downloaded.
    Remote,
    /// `LocalFileSigLevel`: a file from this machine.
    Local,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Removal {
    pub(super) name: String,
    pub(super) version: String,
    /// How it was in the way: none when a package added replaces it.
    #[serde(default)]
    pub(super) because: Option<InTheWay>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Boot {
    pub(super) id: String,
    /// When it started, in seconds since the Unix epoch.
    pub(super) at: u64,
}

impl Boot {
    pub(super) fn current() -> io::Result<Self> {
        let id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?
            .trim()
            .to_owned();
        let at = fs::read_to_string("/proc/stat")?
            .lines()
            .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
            .ok_or_else(|| io::Error::other("/proc/stat gives no btime"))?;
        Ok(Self { id, at })
    }
}

impl Process {
    pub(super) fn current() -> io::Result<Self> {
        let id = std::process::id();
        let start = started(id).ok_or_else(|| io::Error::other("/proc/self/stat is unreadable"))?;
        Ok(Self { id, start })
    }

    fn alive(&self) -> bool {
        started(self.id) == Some(self.start)
    }
}

/// When process `id` started, in clock ticks since the boot: the 22nd
/// field of its stat, counted after its name, which may hold spaces.
fn started(id: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{id}/stat")).ok()?;
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(19)?.parse().ok()
}

impl FileId {
    /// The file at `path`, if there is one, and when it last changed, in
    /// seconds since the Unix epoch.
    pub(super) fn of(path: &Path) -> Option<(Self, i64)> {
        let metadata = fs::symlink_metadata(path).ok()?;
        let id = Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            changed: metadata
                .mtime()
                .saturating_mul(1_000_000_000)
                .saturating_add(metadata.mtime_nsec()),
        };
        Some((id, metadata.mtime()))
    }
}

/// pacman's lock, as a run cut short left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lock {
    /// Gone: someone removed it since, and pacman may have run.
    Gone,
    /// Left by the run, and nothing holds it.
    Stale,
    /// Held, or for all that can be told: another package manager took it,
    /// or the run still goes.
    Held,
}

/// What the packages a commit was to change show of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// Nothing changed: it was cut short before any package was, or the
    /// system was put back since.
    Untouched,
    /// Some changed: it was cut short partway. `leftovers` are database
    /// entries it began and libalpm cannot read, which keep it from
    /// beginning them again.
    Changed { leftovers: Vec<PathBuf> },
    /// A package is neither as it was nor as it was to be, so something
    /// other than the run changed it, and nothing can be told for sure.
    Unreadable(String),
}

impl Installing {
    pub(super) fn path(state_dir: &Path) -> PathBuf {
        state_dir.join("installing.json")
    }

    /// Keeps it at `path`, synced. Called before anything changes, so that a
    /// cut at any moment after finds it.
    pub(super) fn keep(&self, path: &Path) -> Result<(), Error> {
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other);
        json.and_then(|json| crate::atomic::write(path, &json, 0o644))
            .map_err(|source| Error::State {
                path: path.to_owned(),
                source,
            })
    }

    /// What is kept at `path`: none when there is nothing, as after every run
    /// that ended.
    pub(super) fn load(path: &Path) -> Result<Option<Self>, String> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| {
                format!("{} is not what SaferUpdate wrote: {error}", path.display())
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }

    /// Makes it a replay of `original`, which was cut short: begun when
    /// `original` began, from the versions installed before that, and removing
    /// what that did, which may be gone already. A replay cut before it
    /// changed anything then still reads as a change.
    pub(super) fn carry(&mut self, original: &Self) {
        self.started = original.started;
        self.removes.clone_from(&original.removes);
        self.build_only.clone_from(&original.build_only);
        self.cleared = original.cleared;
        for add in &mut self.adds {
            if let Some(first) = original.adds.iter().find(|first| first.name == add.name) {
                add.from.clone_from(&first.from);
            }
        }
    }

    /// Keeps at `path` that the commit finished, when what is there could not
    /// be removed: the next start then has nothing to do again.
    pub(super) fn keep_done(mut self, path: &Path) -> Result<(), Error> {
        self.done = true;
        self.keep(path)
    }

    /// Removes the database entries `leftovers`, found with what is kept at
    /// `path`.
    pub(super) fn clear(&mut self, leftovers: &[PathBuf], path: &Path) -> Result<(), Error> {
        if leftovers.is_empty() {
            return Ok(());
        }
        self.cleared = true;
        self.keep(path)?;
        for leftover in leftovers {
            fs::remove_dir_all(leftover).map_err(|source| Error::State {
                path: leftover.clone(),
                source,
            })?;
        }
        Ok(())
    }

    /// Removes what is kept at `path`. What the commit wrote must be on disk
    /// first.
    pub(super) fn forget(path: &Path) -> io::Result<()> {
        match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        File::open(path.parent().unwrap_or(Path::new("/")))?.sync_all()
    }

    /// pacman's lock, `found` at its path with when it last changed, as seen
    /// in `boot`. libalpm's lock is an empty file, so one that outlived its
    /// holder looks like one held: only one from before this boot, or the
    /// run's own with its process gone, is known to be left.
    pub(super) fn lock(&self, found: Option<(FileId, i64)>, boot: &Boot) -> Lock {
        let Some((id, changed)) = found else {
            return Lock::Gone;
        };
        let before_boot = u64::try_from(changed).is_ok_and(|changed| changed < boot.at);
        let left = if self.boot == boot.id {
            id == self.lock && !self.process.alive()
        } else {
            before_boot
        };
        if left { Lock::Stale } else { Lock::Held }
    }

    /// The names of the packages it had changed, given the version `installed`
    /// of each: those it installs again at the same version too, as nothing
    /// tells whether it had.
    pub(super) fn changed(&self, installed: impl Fn(&str) -> Option<String>) -> Vec<String> {
        if self.done {
            return Vec::new();
        }
        let adds = self.adds.iter().filter(|add| {
            let now = installed(&add.name);
            now != add.from || now.as_ref() == Some(&add.version)
        });
        let removes = self.removes.iter();
        let removes = removes.filter(|removal| installed(&removal.name).is_none());
        adds.map(|add| &add.name)
            .chain(removes.map(|removal| &removal.name))
            .cloned()
            .collect()
    }

    /// What its packages show, given the version `installed` of each name, as
    /// libalpm reads pacman's local database in `local`.
    ///
    /// libalpm reads a version from the name of an entry's directory, so an
    /// entry it was making or removing when cut short still reads as
    /// installed: one that is not whole counts as not there, and is left over.
    pub(super) fn found(&self, installed: impl Fn(&str) -> Option<String>, local: &Path) -> Found {
        let whole = |name: &str| {
            installed(name)
                .filter(|version| whole(&local.join(format!("{name}-{version}")), name, version))
        };
        let mut changed = self.cleared;
        let mut leftovers = Vec::new();
        for add in &self.adds {
            let now = whole(&add.name);
            if now.is_some() && now != add.from && now.as_ref() != Some(&add.version) {
                return Found::Unreadable(format!(
                    "{} is at {}, which it was neither before nor to be",
                    add.name,
                    now.unwrap_or_default()
                ));
            }
            changed |= now != add.from;
            let versions: BTreeSet<&String> = add.from.iter().chain([&add.version]).collect();
            for version in versions {
                let entry = local.join(format!("{}-{version}", add.name));
                if now.as_ref() != Some(version) && entry.exists() {
                    leftovers.push(entry);
                }
            }
        }
        for removal in &self.removes {
            if let Some(version) =
                installed(&removal.name).filter(|_| whole(&removal.name).is_none())
            {
                leftovers.push(local.join(format!("{}-{version}", removal.name)));
            }
            match whole(&removal.name) {
                None => changed = true,
                Some(version) if version == removal.version => {}
                Some(version) => {
                    return Found::Unreadable(format!(
                        "{} is at {version}, where it was at {} and to be removed",
                        removal.name, removal.version
                    ));
                }
            }
        }
        if changed || !leftovers.is_empty() {
            Found::Changed { leftovers }
        } else {
            Found::Untouched
        }
    }
}

/// Whether the database entry in `entry` is whole: libalpm writes `desc`,
/// naming the package, and then `files`, and removes them before the
/// directory.
fn whole(entry: &Path, name: &str, version: &str) -> bool {
    let names = |desc: &str| {
        desc.contains(&format!("%NAME%\n{name}\n"))
            && desc.contains(&format!("%VERSION%\n{version}\n"))
    };
    fs::read_to_string(entry.join("desc")).is_ok_and(|desc| names(&desc))
        && entry.join("files").is_file()
}

#[cfg(test)]
mod tests {
    use super::{Add, Boot, FileId, Found, Installing, Lock, Process, Removal, Source};
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    const LOCK: FileId = FileId {
        device: 1,
        inode: 2,
        changed: 1_500_000_000_000,
    };

    fn installing() -> Installing {
        let add = |name: &str, from: Option<&str>, version: &str| Add {
            name: name.to_owned(),
            version: version.to_owned(),
            from: from.map(str::to_owned),
            source: Source::Repository {
                name: "core".to_owned(),
            },
            dependency: false,
        };
        Installing {
            started: 1_000,
            boot: "this-boot".to_owned(),
            process: Process::current().unwrap(),
            lock: LOCK,
            adds: vec![
                add("linux", Some("1-1"), "2-1"),
                add("editor", Some("1-1"), "2-1"),
                add("helper", None, "1-1"),
            ],
            removes: vec![Removal {
                name: "old-editor".to_owned(),
                version: "1-1".to_owned(),
                because: None,
            }],
            assumed: Vec::new(),
            build_only: BTreeSet::new(),
            done: false,
            cleared: false,
        }
    }

    fn boot(id: &str) -> Boot {
        Boot {
            id: id.to_owned(),
            at: 2_000,
        }
    }

    #[test]
    fn a_lock_from_before_this_boot_is_left() {
        let installing = installing();

        assert_eq!(
            installing.lock(Some((LOCK, 1_999)), &boot("next-boot")),
            Lock::Stale
        );
        assert_eq!(
            installing.lock(Some((LOCK, 2_000)), &boot("next-boot")),
            Lock::Held,
            "taken in this boot, by whatever runs now"
        );
        assert_eq!(installing.lock(None, &boot("next-boot")), Lock::Gone);
    }

    #[test]
    fn in_the_same_boot_only_the_run_s_own_lock_with_the_run_gone_is_left() {
        let mut installing = installing();
        let other = FileId { inode: 3, ..LOCK };
        let reused = FileId {
            changed: LOCK.changed + 1,
            ..LOCK
        };

        assert_eq!(
            installing.lock(Some((LOCK, 2_500)), &boot("this-boot")),
            Lock::Held,
            "this process still runs"
        );
        installing.process.start += 1;
        assert_eq!(
            installing.lock(Some((LOCK, 2_500)), &boot("this-boot")),
            Lock::Stale
        );
        assert_eq!(
            installing.lock(Some((other, 2_500)), &boot("this-boot")),
            Lock::Held,
            "another lock, taken since"
        );
        assert_eq!(
            installing.lock(Some((reused, 2_500)), &boot("this-boot")),
            Lock::Held,
            "another lock, taken since on the inode the run's had"
        );
    }

    #[test]
    fn a_replay_carries_where_the_run_cut_short_began() {
        let original = installing();
        let mut replay = installing();
        replay.started = 1_100;
        replay.adds[0].from = Some("2-1".to_owned());

        replay.carry(&original);

        assert_eq!(replay.started, 1_000);
        assert_eq!(replay.adds[0].from.as_deref(), Some("1-1"));
        let partway = &[("linux", "2-1"), ("editor", "1-1"), ("old-editor", "1-1")];
        assert!(matches!(
            found_by(&replay, partway, &[]),
            Found::Changed { .. }
        ));
    }

    fn found(installed: &[(&str, &str)], begun: &[&str]) -> Found {
        found_by(&installing(), installed, begun)
    }

    /// What `installing` finds with the packages `installed`, whose entries
    /// are whole but for those named `begun`.
    fn found_by(installing: &Installing, installed: &[(&str, &str)], begun: &[&str]) -> Found {
        let local = tempfile::tempdir().unwrap();
        for (name, version) in installed {
            let entry = local.path().join(format!("{name}-{version}"));
            fs::create_dir(&entry).unwrap();
            if !begun.contains(&entry.file_name().unwrap().to_str().unwrap()) {
                let desc = format!("%NAME%\n{name}\n\n%VERSION%\n{version}\n\n");
                fs::write(entry.join("desc"), desc).unwrap();
                fs::write(entry.join("files"), "").unwrap();
            }
        }
        let found = installing.found(
            |name| {
                installed
                    .iter()
                    .find(|(installed, _)| *installed == name)
                    .map(|(_, version)| (*version).to_owned())
            },
            local.path(),
        );
        match found {
            Found::Changed { leftovers } => Found::Changed {
                leftovers: leftovers
                    .iter()
                    .map(|path| Path::new(path.file_name().unwrap()).to_owned())
                    .collect(),
            },
            other => other,
        }
    }

    const BEFORE: &[(&str, &str)] = &[("linux", "1-1"), ("editor", "1-1"), ("old-editor", "1-1")];

    #[test]
    fn packages_as_they_were_were_untouched() {
        assert_eq!(found(BEFORE, &[]), Found::Untouched);
    }

    #[test]
    fn a_package_upgraded_or_removed_is_a_change() {
        let upgraded = &[("linux", "2-1"), ("editor", "1-1"), ("old-editor", "1-1")];
        let removed = &[("linux", "1-1"), ("editor", "1-1")];

        assert!(matches!(found(upgraded, &[]), Found::Changed { .. }));
        assert!(matches!(found(removed, &[]), Found::Changed { .. }));
    }

    #[test]
    fn an_entry_cut_short_while_it_was_written_is_left_over() {
        let partway = &[("linux", "1-1"), ("editor", "2-1"), ("old-editor", "1-1")];

        assert_eq!(
            found(partway, &["editor-2-1"]),
            Found::Changed {
                leftovers: vec![Path::new("editor-2-1").to_owned()]
            }
        );
    }

    #[test]
    fn an_entry_cut_short_while_it_was_removed_is_left_over() {
        let partway = &[("linux", "1-1"), ("editor", "1-1"), ("old-editor", "1-1")];

        assert_eq!(
            found(partway, &["editor-1-1", "old-editor-1-1"]),
            Found::Changed {
                leftovers: vec![
                    Path::new("editor-1-1").to_owned(),
                    Path::new("old-editor-1-1").to_owned()
                ]
            }
        );
    }

    #[test]
    fn a_new_package_begun_is_a_change_by_its_entry_alone() {
        let begun = &[
            ("linux", "1-1"),
            ("editor", "1-1"),
            ("old-editor", "1-1"),
            ("helper", "1-1"),
        ];

        assert_eq!(
            found(begun, &["helper-1-1"]),
            Found::Changed {
                leftovers: vec![Path::new("helper-1-1").to_owned()]
            }
        );
    }

    #[test]
    fn a_package_at_a_third_version_cannot_be_read() {
        let elsewhere = &[("linux", "3-1"), ("editor", "1-1"), ("old-editor", "1-1")];

        assert!(
            matches!(found(elsewhere, &[]), Found::Unreadable(why) if why.contains("linux is at 3-1"))
        );
    }

    #[test]
    fn what_is_kept_reads_back_and_nothing_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = Installing::path(dir.path());

        assert_eq!(Installing::load(&path), Ok(None));
        installing().keep(&path).unwrap();
        assert_eq!(Installing::load(&path), Ok(Some(installing())));
        fs::write(&path, "{\"started\":").unwrap();
        assert!(Installing::load(&path).is_err());
        Installing::forget(&path).unwrap();
        assert_eq!(Installing::load(&path), Ok(None));
    }
}
