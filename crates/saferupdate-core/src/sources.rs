// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the rules learn beyond the package databases: CachyOS's kernel
//! tracker, CachyOS's archive of older builds, Arch's archive of every
//! release, the AUR, the news, and the machine's hardware. Each is a trait,
//! so that planning runs the same on recorded answers as on live ones, which
//! [`crate::web`] and [`crate::hardware`] read.

use crate::plan::ArchivedBuild;
use crate::planner::Relations;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as StdError;
use std::path::Path;
use std::sync::Arc;

/// An open issue in CachyOS's kernel tracker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// The issue's number.
    pub number: u64,
    /// Its title. Bodies are not read: every build is named in many of them.
    pub title: String,
    /// When it was opened, in seconds since the Unix epoch.
    pub opened: i64,
}

/// A version of a package as it was first published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The version.
    pub version: String,
    /// When it was published, in seconds since the Unix epoch.
    pub date: i64,
}

/// CachyOS's kernel tracker.
pub trait Tracker {
    /// The issues open now.
    ///
    /// # Errors
    ///
    /// When the tracker cannot be read.
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable>;
}

/// CachyOS's archive of the last few builds of its packages.
pub trait Archive {
    /// The builds of `package` that the archive keeps for `repository`.
    ///
    /// # Errors
    ///
    /// When the archive cannot be read.
    fn builds(
        &mut self,
        repository: &str,
        package: &str,
    ) -> Result<Vec<ArchivedBuild>, Unavailable>;

    /// How an archived build relates to other packages.
    ///
    /// # Errors
    ///
    /// When the build cannot be read.
    fn relations(&mut self, build: &ArchivedBuild) -> Result<Relations, Unavailable>;
}

/// Arch's archive of every version it has published.
pub trait History {
    /// Every version of `package` Arch has published, each with when it
    /// first was. None when Arch has never carried the package.
    ///
    /// # Errors
    ///
    /// When the archive cannot be read.
    fn published(&mut self, package: &str) -> Result<Vec<Published>, Unavailable>;
}

/// A package in the AUR, as its RPC interface describes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AurPackage {
    /// Its name.
    pub name: String,
    /// The source package it is built from.
    pub package_base: String,
    /// Its version now.
    pub version: String,
    /// What it depends on.
    #[serde(default)]
    pub depends: Vec<String>,
    /// What building it needs besides.
    #[serde(default)]
    pub make_depends: Vec<String>,
    /// What checking the build needs besides.
    #[serde(default)]
    pub check_depends: Vec<String>,
    /// Its maintainer's account, or none when it is orphaned.
    #[serde(default)]
    pub maintainer: Option<String>,
    /// Its co-maintainers' accounts.
    #[serde(default, rename = "CoMaintainers")]
    pub comaintainers: BTreeSet<String>,
    /// When it last changed, in seconds since the Unix epoch.
    #[serde(default)]
    pub last_modified: i64,
}

/// The AUR.
pub trait Aur {
    /// The packages of these names that the AUR has; a name it lacks is
    /// left out.
    ///
    /// # Errors
    ///
    /// When the AUR cannot be read.
    fn info(&mut self, names: &[String]) -> Result<Vec<AurPackage>, Unavailable>;
}

/// An item in a news feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NewsItem {
    /// What identifies it for good: its guid, or else its link.
    pub id: String,
    /// Its title.
    pub title: String,
    /// Where it is read.
    pub link: String,
    /// When it was published, in seconds since the Unix epoch.
    pub published: i64,
    /// Its text, which only planning reads.
    #[serde(skip)]
    pub body: String,
}

/// The news items a person has acknowledged, by their IDs, with when each
/// was published, kept between runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acknowledged {
    ids: BTreeMap<String, i64>,
}

impl Acknowledged {
    /// What is kept at `path`; nothing when it cannot be read, so that
    /// items count again rather than an update going ahead unread.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Keeps them at `path`.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::atomic::write(path, &json, 0o644)
    }

    /// Adds these items.
    pub fn add<'i>(&mut self, items: impl IntoIterator<Item = &'i NewsItem>) {
        self.ids.extend(
            items
                .into_iter()
                .map(|item| (item.id.clone(), item.published)),
        );
    }

    /// Forgets the items published before `time`, which the news rules no
    /// longer read.
    pub fn forget_before(&mut self, time: i64) {
        self.ids.retain(|_, published| *published >= time);
    }

    /// The IDs.
    #[must_use]
    pub fn ids(&self) -> BTreeSet<String> {
        self.ids.keys().cloned().collect()
    }
}

/// Who maintained each package from the AUR, as last seen with the version
/// then installed, kept between runs. The AUR keeps no history of its
/// maintainers, so a change is told from this record alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Maintainers {
    /// Each package, by name.
    pub packages: BTreeMap<String, Seen>,
}

/// A package's maintainer, as seen with one of its versions installed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// The maintainer's account, or none when it was orphaned.
    pub maintainer: Option<String>,
    /// The co-maintainers' accounts.
    #[serde(default)]
    pub comaintainers: BTreeSet<String>,
    /// The version installed.
    pub version: String,
    /// What SaferUpdate last built that version again to cure, as
    /// [`Rebuild::cause`](crate::plan::Rebuild::cause) gives it, so that a
    /// build that did not cure it is not tried again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuilt: Option<String>,
}

impl Seen {
    /// Who the AUR's `answer` says maintains a package, with `version`
    /// installed.
    #[must_use]
    pub fn of(answer: &AurPackage, version: &str) -> Self {
        Self {
            maintainer: answer.maintainer.clone(),
            comaintainers: answer.comaintainers.clone(),
            version: version.to_owned(),
            rebuilt: None,
        }
    }
}

impl Maintainers {
    /// What is kept at `path`; nothing when it cannot be read, so that each
    /// package's maintainer is seen afresh.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Keeps them at `path`.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::atomic::write(path, &json, 0o644)
    }
}

/// The news feeds.
pub trait News {
    /// The items in the feed at `url`.
    ///
    /// # Errors
    ///
    /// When the feed cannot be read.
    fn items(&mut self, url: &str) -> Result<Vec<NewsItem>, Unavailable>;
}

/// A device on the machine's PCI bus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciDevice {
    /// Its vendor's ID.
    pub vendor: u16,
    /// Its device ID.
    pub device: u16,
    /// Its class, subclass and programming interface.
    pub class: u32,
}

impl PciDevice {
    /// Whether it is a display controller: a graphics card.
    #[must_use]
    pub fn is_display(&self) -> bool {
        self.class >> 16 == 0x03
    }
}

/// The machine's hardware, and what its vendors' tools know of it.
pub trait Hardware {
    /// The devices on the PCI bus.
    fn pci_devices(&mut self) -> Vec<PciDevice>;

    /// The device IDs listed in the file at `path`, as chwd keeps them:
    /// hexadecimal, separated by white space. None when it cannot be read.
    fn device_list(&mut self, path: &Path) -> Option<BTreeSet<u16>>;
}

/// The sources the rules read.
pub struct Sources<'a> {
    /// CachyOS's kernel tracker.
    pub tracker: &'a mut dyn Tracker,
    /// CachyOS's archive.
    pub archive: &'a mut dyn Archive,
    /// Arch's archive.
    pub history: &'a mut dyn History,
    /// The AUR.
    pub aur: &'a mut dyn Aur,
    /// The news feeds.
    pub news: &'a mut dyn News,
    /// The machine's hardware.
    pub hardware: &'a mut dyn Hardware,
}

impl Sources<'_> {
    /// The same sources, for a while.
    pub fn reborrow(&mut self) -> Sources<'_> {
        Sources {
            tracker: &mut *self.tracker,
            archive: &mut *self.archive,
            history: &mut *self.history,
            aur: &mut *self.aur,
            news: &mut *self.news,
            hardware: &mut *self.hardware,
        }
    }
}

/// A source that could not answer.
#[derive(Clone, Debug, thiserror::Error)]
#[error("cannot read {location}")]
pub struct Unavailable {
    /// Where it was read from.
    pub location: String,
    /// Why it could not be.
    #[source]
    pub source: Arc<dyn StdError + Send + Sync>,
    /// When it may be read again, in seconds since the Unix epoch, when it
    /// limits how often it is read and said so.
    pub readable_from: Option<i64>,
}

impl Unavailable {
    /// A source at `location` that could not answer because of `source`.
    pub fn new(
        location: impl Into<String>,
        source: impl Into<Box<dyn StdError + Send + Sync>>,
    ) -> Self {
        Self {
            location: location.into(),
            source: Arc::from(source.into()),
            readable_from: None,
        }
    }

    /// The same, from a source that may be read again at `moment`, in
    /// seconds since the Unix epoch.
    #[must_use]
    pub fn readable_from(self, moment: i64) -> Self {
        Self {
            readable_from: Some(moment),
            ..self
        }
    }
}
