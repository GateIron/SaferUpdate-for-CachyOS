// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The planner's sources as a corpus answers for them, for the replays here
//! and in `examples/replay-years.rs`.

use crate::corpus::{Build, Corpus, Package};
use jiff::Timestamp;
use saferupdate_core::plan::ArchivedBuild;
use saferupdate_core::planner::Relations;
use saferupdate_core::sources::{
    Archive, Aur, AurPackage, Downloaded, Hardware, History, Issue, News, NewsItem, PciDevice,
    Published, Release, Releases, Tracker, Unavailable,
};
use std::collections::BTreeSet;
use std::path::Path;

/// How many builds of each package CachyOS's archive keeps.
pub const ARCHIVED_BUILDS: usize = 3;

/// The newest build of `package` in the repositories at `at`.
pub fn newest(package: &Package, at: Timestamp) -> Option<&Build> {
    package
        .builds
        .iter()
        .rev()
        .find(|build| build.offered <= at)
}

/// How `build` relates to other packages.
pub fn relations(build: &Build) -> Relations {
    Relations {
        base: build.base.clone(),
        groups: build.groups.clone(),
        depends: build.depends.clone(),
        provides: build.provides.clone(),
    }
}

/// The tracker, CachyOS's archive and Arch's history as they were at `at`.
#[derive(Clone, Copy)]
pub struct Recorded<'c> {
    pub corpus: &'c Corpus,
    pub at: Timestamp,
}

impl Tracker for Recorded<'_> {
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
        Ok(self
            .corpus
            .tracker
            .issues
            .iter()
            .filter(|issue| {
                issue.opened <= self.at && issue.closed.is_none_or(|closed| closed > self.at)
            })
            .map(|issue| Issue {
                number: issue.number,
                title: issue.title.clone(),
                opened: issue.opened.as_second(),
            })
            .collect())
    }
}

impl Archive for Recorded<'_> {
    /// The last builds replaced in the repository by `at`, which is what
    /// CachyOS's archive keeps.
    fn builds(
        &mut self,
        repository: &str,
        package: &str,
    ) -> Result<Vec<ArchivedBuild>, Unavailable> {
        let Some(package) = self
            .corpus
            .packages
            .iter()
            .find(|candidate| candidate.name == package && candidate.repository == repository)
        else {
            return Ok(Vec::new());
        };
        let replaced: Vec<&Build> = package
            .builds
            .windows(2)
            .filter(|pair| pair[1].offered <= self.at)
            .map(|pair| &pair[0])
            .collect();
        Ok(replaced[replaced.len().saturating_sub(ARCHIVED_BUILDS)..]
            .iter()
            .map(|build| ArchivedBuild {
                name: package.name.clone(),
                version: build.version.clone(),
                repository: repository.to_owned(),
                url: format!(
                    "https://archive.cachyos.org/archive/{repository}/{}-{}-x86_64_v3.pkg.tar.zst",
                    package.name, build.version
                ),
                published: build.offered.as_second(),
            })
            .collect())
    }

    fn relations(&mut self, archived: &ArchivedBuild) -> Result<Relations, Unavailable> {
        self.corpus
            .packages
            .iter()
            .filter(|package| package.name == archived.name)
            .flat_map(|package| &package.builds)
            .find(|build| build.version == archived.version)
            .map(relations)
            .ok_or_else(|| Unavailable::new(&archived.url, "not in the corpus"))
    }
}

impl History for Recorded<'_> {
    fn published(&mut self, package: &str) -> Result<Vec<Published>, Unavailable> {
        Ok(self
            .corpus
            .packages
            .iter()
            .filter(|candidate| candidate.name == package)
            .flat_map(|candidate| &candidate.uploaded)
            .filter(|uploaded| uploaded.at <= self.at)
            .map(|uploaded| Published {
                version: uploaded.version.clone(),
                date: uploaded.at.as_second(),
            })
            .collect())
    }
}

/// The sources the corpus does not cover: no package is foreign, no news
/// asks for steps, and the machine has no NVIDIA card; and for the news
/// replay, no report, archived build or upload either.
#[derive(Clone, Copy)]
pub struct Nothing;

impl Tracker for Nothing {
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
        Ok(Vec::new())
    }
}

impl Archive for Nothing {
    fn builds(&mut self, _: &str, _: &str) -> Result<Vec<ArchivedBuild>, Unavailable> {
        Ok(Vec::new())
    }

    fn relations(&mut self, archived: &ArchivedBuild) -> Result<Relations, Unavailable> {
        Err(Unavailable::new(&archived.url, "not replayed"))
    }
}

impl History for Nothing {
    fn published(&mut self, _: &str) -> Result<Vec<Published>, Unavailable> {
        Ok(Vec::new())
    }
}

impl Aur for Nothing {
    fn info(&mut self, _: &[String]) -> Result<Vec<AurPackage>, Unavailable> {
        Ok(Vec::new())
    }

    fn providers(&mut self, _: &str) -> Result<Vec<AurPackage>, Unavailable> {
        Ok(Vec::new())
    }
}

impl News for Nothing {
    fn items(&mut self, _: &str) -> Result<Vec<NewsItem>, Unavailable> {
        Ok(Vec::new())
    }

    fn page(&mut self, url: &str) -> Result<String, Unavailable> {
        Err(Unavailable::new(url, "not replayed"))
    }
}

impl Releases for Nothing {
    fn latest(&mut self, latest: &str) -> Result<Release, Unavailable> {
        Err(Unavailable::new(latest, "not replayed"))
    }

    fn download(&mut self, release: &Release) -> Result<Downloaded, Unavailable> {
        Err(Unavailable::new(&release.url, "not replayed"))
    }
}

impl Hardware for Nothing {
    fn pci_devices(&mut self) -> Vec<PciDevice> {
        Vec::new()
    }

    fn device_list(&mut self, _: &Path) -> Option<BTreeSet<u16>> {
        None
    }
}
