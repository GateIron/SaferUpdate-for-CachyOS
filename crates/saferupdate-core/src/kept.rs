// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The builds that wait of what starts the machine, and of the modules made for
//! its kernels, kept from when the repositories offer them, so that each can
//! install as its own wait ends: a repository offers only its newest build, and
//! CachyOS's archive has only the last three.

use crate::atomic;
use crate::offered::replaces;
use crate::plan::ArchivedBuild;
use crate::planner::{KernelFiles, Relations};
use alpm::vercmp;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{fs, io};

const INDEX: &str = "index.json";

/// How many of a package's builds whose waits are over are kept, the newest:
/// each waits for something else, such as a driver that fits it.
const PAST_THEIR_WAIT: usize = 2;

/// A build that waits, with how it relates to other packages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptBuild {
    /// The build, at the address it was downloaded from.
    #[serde(flatten)]
    pub build: ArchivedBuild,
    /// The source package it is built from.
    pub base: String,
    /// What it depends on.
    pub depends: Vec<String>,
    /// What it provides.
    pub provides: Vec<String>,
    /// What it has of kernels, read from its file: nothing until it is
    /// downloaded.
    #[serde(default, skip_serializing_if = "KernelFiles::is_empty")]
    pub kernels: KernelFiles,
}

/// The builds kept, and where.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept {
    dir: PathBuf,
    builds: Vec<KeptBuild>,
}

/// What the repositories and the machine have of a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The version installed.
    pub installed: String,
    /// The version offered.
    pub offered: String,
}

impl KeptBuild {
    /// The name of its file.
    #[must_use]
    pub fn file(&self) -> &str {
        file_of(&self.build.url)
    }
}

/// Those of `depends` that need one exact version of a package that is not
/// one of `own`.
pub(crate) fn exact_needs(
    depends: impl Iterator<Item = String>,
    own: &[&str],
) -> impl Iterator<Item = String> {
    depends.filter(|dependency| {
        dependency
            .split_once('=')
            .is_some_and(|(name, _)| !name.ends_with(['<', '>']) && !own.contains(&name))
    })
}

pub(crate) fn file_of(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

impl Kept {
    /// The builds kept in `dir` whose files are there whole.
    #[must_use]
    pub fn load(dir: &Path) -> Self {
        let mut kept = Self::listed(dir);
        kept.builds.retain(|build| {
            fs::metadata(dir.join(build.file()))
                .is_ok_and(|file| Some(file.len()) == build.build.size)
        });
        kept
    }

    /// The builds that the list in `dir` has.
    fn listed(dir: &Path) -> Self {
        let read = match fs::read(dir.join(INDEX)) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        };
        let builds = read.unwrap_or_else(|error| {
            eprintln!("{}: {error}", dir.join(INDEX).display());
            Vec::new()
        });
        Self {
            dir: dir.to_owned(),
            builds,
        }
    }

    /// The builds listed in `dir` but for those for which `is_whole`, asked
    /// with the file of each, says no, if there are any: libalpm deletes a
    /// file it refuses, so one may be gone.
    pub(crate) fn without_damaged(
        dir: &Path,
        mut is_whole: impl FnMut(&KeptBuild, &Path) -> bool,
    ) -> Option<Self> {
        let mut kept = Self::listed(dir);
        let before = kept.builds.len();
        kept.builds
            .retain(|build| is_whole(build, &dir.join(build.file())));
        (kept.builds.len() < before).then_some(kept)
    }

    /// The builds kept of `package` as `repository` offered it.
    pub fn of<'k>(
        &'k self,
        repository: &'k str,
        package: &'k str,
    ) -> impl Iterator<Item = &'k KeptBuild> {
        self.builds
            .iter()
            .filter(move |kept| kept.build.name == package && kept.build.repository == repository)
    }

    /// Whether `version` of `package` is kept.
    #[must_use]
    pub fn has(&self, package: &str, version: &str) -> bool {
        self.builds
            .iter()
            .any(|kept| kept.build.name == package && kept.build.version == version)
    }

    /// How `build` relates to other packages, if it is kept.
    #[must_use]
    pub fn relations(&self, build: &ArchivedBuild) -> Option<Relations> {
        let kept = self.builds.iter().find(|kept| kept.build == *build)?;
        Some(Relations {
            base: kept.base.clone(),
            groups: Vec::new(),
            depends: kept.depends.clone(),
            provides: kept.provides.clone(),
            conflicts: Vec::new(),
        })
    }

    /// What `version` of `package` has of kernels, if it is kept as
    /// `repository` offered it.
    #[must_use]
    pub fn kernels(&self, repository: &str, package: &str, version: &str) -> Option<&KernelFiles> {
        let is_it = |build: &ArchivedBuild| {
            build.name == package && build.version == version && build.repository == repository
        };
        let kept = self.builds.iter().find(|kept| is_it(&kept.build))?;
        Some(&kept.kernels)
    }

    /// Adds `build`, whose file is in the directory.
    pub fn add(&mut self, build: KeptBuild) {
        self.builds.push(build);
    }

    /// Drops the builds that can install no more: of a package `standing`
    /// knows nothing of, no newer than the one installed, newer than the one
    /// offered, which was withdrawn, or built again since for the same exact
    /// versions of what it needs and the same kernels. Of the versions of a
    /// source whose waits `is_over` says are over for all that is built from
    /// it, the newest [`PAST_THEIR_WAIT`] stay, and so does each with modules
    /// for a kernel that stays, or for one of the kernels `installed`.
    pub fn prune(
        &mut self,
        standing: impl Fn(&str) -> Option<Standing>,
        is_over: impl Fn(&ArchivedBuild) -> bool,
        installed: &[KernelFiles],
    ) {
        let sources = self.sources();
        self.builds.retain(|KeptBuild { build, base, .. }| {
            standing(&build.name).is_some_and(|standing| {
                let is = |version: &str| vercmp(build.version.as_str(), version);
                is(&standing.installed) == Ordering::Greater
                    && is(&standing.offered) != Ordering::Greater
            }) && !sources[base].iter().any(|(version, needs)| {
                replaces(version, &build.version) && *needs == sources[base][&build.version]
            })
        });
        self.builds
            .sort_by(|a, b| vercmp(b.build.version.as_str(), a.build.version.as_str()));
        let mut waits: BTreeMap<(&str, &str), bool> = BTreeMap::new();
        for kept in &self.builds {
            *waits.entry((&kept.base, &kept.build.version)).or_default() |= !is_over(&kept.build);
        }
        let mut over: Vec<(String, String)> = Vec::new();
        for kept in &self.builds {
            let version = (kept.base.clone(), kept.build.version.clone());
            if !waits[&(kept.base.as_str(), kept.build.version.as_str())]
                && !over.contains(&version)
            {
                over.push(version);
            }
        }
        let is_among_newest = |kept: &KeptBuild| {
            over.iter()
                .filter(|(base, _)| *base == kept.base)
                .skip(PAST_THEIR_WAIT)
                .all(|(_, version)| *version != kept.build.version)
        };
        let stays = self.builds.iter().filter(|kept| is_among_newest(kept));
        let stays = stays.map(|kept| &kept.kernels);
        let kernels: Vec<KernelFiles> = stays.chain(installed).cloned().collect();
        self.builds.retain(|kept| {
            is_among_newest(kept) || kernels.iter().any(|kernel| kept.kernels.fit(kernel))
        });
    }

    /// The exact versions each version kept of each source needs of what is
    /// not built from it, and the releases of the kernels it has modules for,
    /// unless a kernel is built from it.
    fn sources(&self) -> BTreeMap<String, BTreeMap<String, BTreeSet<String>>> {
        let mut sources: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
        for kept in &self.builds {
            let own: Vec<&str> = self
                .builds
                .iter()
                .filter(|other| other.base == kept.base)
                .map(|other| other.build.name.as_str())
                .collect();
            let has_kernel = self
                .builds
                .iter()
                .any(|other| other.base == kept.base && other.kernels.kernel.is_some());
            let releases = kept.kernels.modules.iter().filter(|_| !has_kernel);
            sources
                .entry(kept.base.clone())
                .or_default()
                .entry(kept.build.version.clone())
                .or_default()
                .extend(exact_needs(kept.depends.iter().cloned(), &own).chain(releases.cloned()));
        }
        sources
    }

    /// Writes the list of what is kept, and removes every file that is not
    /// on it.
    ///
    /// # Errors
    ///
    /// When the list cannot be written, or the directory not read.
    pub fn save(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let json = serde_json::to_vec_pretty(&self.builds).map_err(io::Error::other)?;
        atomic::write(&self.dir.join(INDEX), &json, 0o644)?;
        let listed: BTreeSet<String> = self
            .builds
            .iter()
            .flat_map(|kept| [kept.file().to_owned(), format!("{}.sig", kept.file())])
            .chain([INDEX.to_owned()])
            .collect();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let is_listed = entry
                .file_name()
                .to_str()
                .is_some_and(|name| listed.contains(name));
            if is_listed {
                continue;
            }
            // What libalpm leaves of a download cut short is a directory.
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Kept, KeptBuild, Standing};
    use crate::plan::ArchivedBuild;
    use crate::planner::KernelFiles;
    use std::fs;
    use std::path::Path;

    fn build(version: &str) -> KeptBuild {
        KeptBuild {
            build: ArchivedBuild {
                name: "linux-a".to_owned(),
                version: version.to_owned(),
                repository: "cachyos".to_owned(),
                url: format!("https://mirror.example/linux-a-{version}-any.pkg.tar.zst"),
                published: 1,
                size: Some(4),
            },
            base: "linux-a".to_owned(),
            depends: vec!["coreutils".to_owned()],
            provides: Vec::new(),
            kernels: KernelFiles::default(),
        }
    }

    fn keeping(dir: &Path, versions: &[&str]) -> Kept {
        let mut kept = Kept::load(dir);
        for version in versions {
            let build = build(version);
            fs::write(dir.join(build.file()), b"file").unwrap();
            fs::write(dir.join(format!("{}.sig", build.file())), b"sig").unwrap();
            kept.add(build);
        }
        kept.save().unwrap();
        kept
    }

    /// The versions left when the waits of those in `over` are over.
    fn left(versions: &[&str], installed: &str, latest: &str, over: &[&str]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let mut kept = keeping(dir.path(), versions);
        kept.prune(
            |name| {
                (name == "linux-a").then(|| Standing {
                    installed: installed.to_owned(),
                    offered: latest.to_owned(),
                })
            },
            |build| over.contains(&build.version.as_str()),
            &[],
        );
        kept.of("cachyos", "linux-a")
            .map(|kept| kept.build.version.clone())
            .collect()
    }

    #[test]
    fn what_is_kept_reads_back_and_what_is_dropped_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let kept = keeping(dir.path(), &["7.4.0-1", "7.4.1-1"]);
        assert_eq!(Kept::load(dir.path()), kept);
        fs::create_dir(dir.path().join("download-x")).unwrap();

        let mut fewer = kept.clone();
        fewer.builds.remove(0);
        fewer.save().unwrap();

        let mut left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "index.json",
                "linux-a-7.4.1-1-any.pkg.tar.zst",
                "linux-a-7.4.1-1-any.pkg.tar.zst.sig"
            ]
        );
    }

    #[test]
    fn a_build_whose_file_is_gone_or_cut_short_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        keeping(dir.path(), &["7.4.0-1", "7.4.1-1", "7.4.2-1"]);
        fs::remove_file(dir.path().join(build("7.4.0-1").file())).unwrap();
        fs::write(dir.path().join(build("7.4.1-1").file()), b"fi").unwrap();

        let kept = Kept::load(dir.path());

        assert!(!kept.has("linux-a", "7.4.0-1"));
        assert!(!kept.has("linux-a", "7.4.1-1"));
        assert!(kept.has("linux-a", "7.4.2-1"));
    }

    #[test]
    fn once_a_build_installs_only_newer_ones_are_kept() {
        assert_eq!(
            left(
                &["7.4.0-1", "7.4.1-1", "7.4.2-1"],
                "7.4.1-1",
                "7.4.2-1",
                &[]
            ),
            ["7.4.2-1"]
        );
    }

    #[test]
    fn a_build_made_again_or_withdrawn_is_dropped() {
        assert_eq!(
            left(
                &["7.4.0-1", "7.4.1-1", "7.4.1-2", "7.4.3-1"],
                "7.3.0-1",
                "7.4.2-1",
                &[]
            ),
            ["7.4.1-2", "7.4.0-1"]
        );
    }

    /// Whether 7.4.0-1 stays once 7.4.0-2 is kept too, with a module that
    /// needs `driver` where the first one's needs 620.
    fn stays_beside_one_for(driver: &str) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let versions = ["7.4.0-1", "7.4.0-2"];
        let mut kept = keeping(dir.path(), &versions);
        for (version, driver) in [("7.4.0-1", "620"), ("7.4.0-2", driver)] {
            let mut module = build(version);
            module.build.name = "linux-a-nvidia".to_owned();
            module.depends = vec![format!("linux-a={version}"), format!("nvidia={driver}")];
            kept.add(module);
        }
        let standing = |_: &str| {
            Some(Standing {
                installed: "7.3.0-1".to_owned(),
                offered: "7.4.0-2".to_owned(),
            })
        };
        kept.prune(standing, |_| false, &[]);
        assert!(kept.has("linux-a", "7.4.0-2") && kept.has("linux-a-nvidia", "7.4.0-2"));
        assert_eq!(
            kept.has("linux-a", "7.4.0-1"),
            kept.has("linux-a-nvidia", "7.4.0-1")
        );
        kept.has("linux-a", "7.4.0-1")
    }

    #[test]
    fn a_build_made_again_for_another_driver_leaves_the_one_before() {
        assert!(!stays_beside_one_for("620"));
        assert!(stays_beside_one_for("625"));
    }

    #[test]
    fn of_builds_past_their_wait_the_newest_two_are_kept() {
        let versions = ["7.4.0-1", "7.4.1-1", "7.4.2-1", "7.4.3-1"];

        assert_eq!(
            left(&versions, "7.3.0-1", "7.4.3-1", &versions[..3]),
            ["7.4.3-1", "7.4.2-1", "7.4.1-1"]
        );
    }

    #[test]
    fn a_package_no_longer_installed_keeps_no_builds() {
        let dir = tempfile::tempdir().unwrap();
        let mut kept = keeping(dir.path(), &["7.4.0-1"]);

        kept.prune(|_| None, |_| false, &[]);

        assert_eq!(kept.builds, []);
    }

    /// The modules of three builds whose waits are over, each for a kernel of
    /// its own, with only the first of those kept.
    #[test]
    fn a_module_stays_as_long_as_the_kernel_it_is_for() {
        let dir = tempfile::tempdir().unwrap();
        let release = |version: &str| format!("{version}-arch1");
        let mut kept = keeping(dir.path(), &[]);
        let mut kernel = build("7.4.0-1");
        kernel.kernels.kernel = Some(release("7.4.0"));
        kept.add(kernel);
        let installed = KernelFiles {
            kernel: Some(release("7.3.0")),
            ..KernelFiles::default()
        };
        for (version, kernel) in [
            ("620-0", "7.3.0"),
            ("620-1", "7.3.9"),
            ("620-2", "7.4.0"),
            ("620-3", "7.4.1"),
            ("620-4", "7.4.2"),
        ] {
            let mut module = build(version);
            module.build.name = "nvidia-open".to_owned();
            module.base = "nvidia-open".to_owned();
            module.kernels.modules.insert(release(kernel));
            kept.add(module);
        }

        kept.prune(
            |name| {
                let [installed, offered] = match name {
                    "linux-a" => ["7.3.0-1", "7.4.2-1"],
                    _ => ["610-1", "620-5"],
                };
                Some(Standing {
                    installed: installed.to_owned(),
                    offered: offered.to_owned(),
                })
            },
            |_| true,
            &[installed],
        );

        let left = kept.of("cachyos", "nvidia-open");
        let left: Vec<&str> = left.map(|kept| kept.build.version.as_str()).collect();
        assert_eq!(left, ["620-4", "620-3", "620-2", "620-0"]);
    }
}
