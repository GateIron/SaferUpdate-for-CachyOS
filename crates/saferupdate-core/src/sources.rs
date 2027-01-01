// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the rules learn beyond the package databases. Each source is a trait,
//! so that planning runs the same on recorded answers as on live ones, which
//! [`crate::web`] and [`crate::hardware`] read.

use crate::failed_build::FailedBuild;
use crate::plan::{ArchivedBuild, Notice};
use crate::planner::Relations;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error as StdError;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// An open issue in CachyOS's kernel tracker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// The issue's number.
    pub number: u64,
    /// Its title. Bodies are not read: every build is named in many of them.
    pub title: String,
    /// When it was opened, in seconds since the Unix epoch.
    pub opened: i64,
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

/// A report of a problem with a package.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The project of the source package on Arch's GitLab it was filed with,
    /// or none in CachyOS's one list.
    pub project: Option<String>,
    /// Its number, in that project or that list.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// What its form's field for the versions of the package holds, by line.
    pub versions: Vec<String>,
    /// Its text, or the start of a long one.
    pub text: String,
    /// Where it is read.
    pub link: String,
    /// When it was opened, in seconds since the Unix epoch.
    pub opened: i64,
    /// When it was closed, if it was, in seconds since the Unix epoch.
    pub closed: Option<i64>,
}

/// A change made to how a package is built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageChange {
    /// Its title.
    pub title: String,
    /// When it was made, in seconds since the Unix epoch.
    pub made: i64,
}

/// The reports to Arch, open and closed, and those open to CachyOS, as far as
/// they could be read.
#[derive(Clone, Debug, Default)]
pub struct KnownReports {
    /// The reports: of a list that could not be read now, as last read.
    pub reports: Vec<Report>,
    /// The lists that could not be read now.
    pub missing: Vec<Unavailable>,
}

/// The serious problems reported to Arch, and the problems reported to
/// CachyOS.
pub trait Reports {
    /// The reports that may still count.
    fn known_reports(&mut self) -> KnownReports;

    /// What changed in the package `report` is about since it was opened.
    ///
    /// # Errors
    ///
    /// When it cannot be read.
    fn changes_since(&mut self, report: &Report) -> Result<Vec<PackageChange>, Unavailable>;
}

/// A serious security flaw a version of some packages fixes, as Arch's
/// security tracker has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flaw {
    /// Its CVE number, or the first of several.
    pub id: String,
    /// Whether it is under attack.
    pub exploited: bool,
    /// The packages that had it.
    pub packages: Vec<String>,
    /// The first version that had it, as far as is known.
    pub affected: String,
    /// The version that fixes it.
    pub fixed: String,
}

/// The kernels from the first version up to the one before the second, or to
/// the newest when it has none.
pub type KernelRange = (String, Option<String>);

/// A flaw of the kernel's that is under attack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KernelFlaw {
    /// Its CVE number.
    pub id: String,
    /// The kernels that do not have it.
    pub fixed: Vec<KernelRange>,
}

/// The flaws known, as far as they could be read.
#[derive(Clone, Debug, Default)]
pub struct KnownFlaws {
    /// Of any package, those Arch rates high or critical or that are under
    /// attack.
    pub flaws: Vec<Flaw>,
    /// The kernel's that are under attack.
    pub kernel: Vec<KernelFlaw>,
    /// What could not be read now, for which the last answer stands.
    pub missing: Vec<Unavailable>,
}

/// The security flaws known, from Arch's security tracker and CISA's catalog
/// of those under attack.
pub trait Flaws {
    /// The flaws known now.
    fn known_flaws(&mut self) -> KnownFlaws;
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

/// A package in the AUR, as its RPC interface describes it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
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
    /// What else it provides, besides its own name.
    #[serde(default)]
    pub provides: Vec<String>,
    /// Its maintainer's account, or none when it is orphaned.
    #[serde(default)]
    pub maintainer: Option<String>,
    /// Its co-maintainers' accounts.
    #[serde(default, rename = "CoMaintainers")]
    pub comaintainers: BTreeSet<String>,
    /// When it was first submitted, in seconds since the Unix epoch.
    #[serde(default)]
    pub first_submitted: i64,
    /// When it last changed, in seconds since the Unix epoch.
    #[serde(default)]
    pub last_modified: i64,
    /// Since when it is flagged out of date, in seconds since the Unix
    /// epoch, if it is.
    #[serde(default)]
    pub out_of_date: Option<i64>,
    /// How many accounts voted for it.
    #[serde(default)]
    pub num_votes: u64,
    /// Its votes, each weighed down by its age.
    #[serde(default)]
    pub popularity: f64,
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

    /// The packages the AUR has that provide `name`, as what else they
    /// provide says.
    ///
    /// # Errors
    ///
    /// When the AUR cannot be read.
    fn providers(&mut self, name: &str) -> Result<Vec<AurPackage>, Unavailable>;

    /// The `.SRCINFO` of the source package `base`, which describes its
    /// build, or none when the AUR has none.
    ///
    /// # Errors
    ///
    /// When the AUR cannot be read.
    fn srcinfo(&mut self, base: &str) -> Result<Option<String>, Unavailable>;

    /// What the account that maintains `package` has done with it: nothing
    /// when that cannot be told. Only an account known to the AUR since
    /// before `settled`, in seconds since the Unix epoch, can be told.
    fn upkeep(&mut self, package: &AurPackage, settled: i64) -> Upkeep;
}

/// What the account that maintains a package from the AUR has done with it, as
/// far as is known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upkeep {
    /// Since when it has made every change, in seconds since the Unix epoch.
    pub alone_since: Option<i64>,
    /// When it first made a change, in seconds since the Unix epoch.
    pub first: Option<i64>,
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

impl NewsItem {
    /// The day it was published, local, or none for a time that is no date.
    #[must_use]
    pub fn day(&self) -> Option<String> {
        let published = jiff::Timestamp::from_second(self.published).ok()?;
        let local = published.to_zoned_datetime(jiff::tz::TimeZone::system());
        Some(local.strftime("%Y-%m-%d").to_string())
    }

    /// What changes with its title, link or text.
    pub(crate) fn digest(&self) -> String {
        let mut sum = flate2::Crc::new();
        for part in [&self.title, &self.link, &self.body] {
            sum.update(part.as_bytes());
            sum.update(&[0]);
        }
        format!("{:08x}-{}", sum.sum(), sum.amount())
    }
}

/// The news items a person has acknowledged, by their IDs, with when each
/// was published and its digest as it was shown, kept between runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acknowledged {
    ids: BTreeMap<String, i64>,
    /// None for an item acknowledged by 0.9.3 or before, until it is read
    /// again.
    #[serde(default)]
    digests: BTreeMap<String, String>,
}

impl Acknowledged {
    /// What is kept at `path`; nothing when it cannot be read, so that items
    /// count again.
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

    /// Adds these, as they were shown.
    pub fn add<'n>(&mut self, notices: impl IntoIterator<Item = &'n Notice>) {
        for Notice { item, digest, .. } in notices {
            self.ids.insert(item.id.clone(), item.published);
            if digest.is_empty() {
                self.digests.remove(&item.id);
            } else {
                self.digests.insert(item.id.clone(), digest.clone());
            }
        }
    }

    /// Whether `item` is acknowledged as it is now. One with no digest is,
    /// and gets this one's.
    pub(crate) fn covers(&mut self, item: &NewsItem) -> bool {
        if !self.ids.contains_key(&item.id) {
            return false;
        }
        let digest = item.digest();
        *self
            .digests
            .entry(item.id.clone())
            .or_insert_with(|| digest.clone())
            == digest
    }

    /// Forgets the items published before `time`, which the news rules no
    /// longer read.
    pub fn forget_before(&mut self, time: i64) {
        self.ids.retain(|_, published| *published >= time);
        self.digests.retain(|id, _| self.ids.contains_key(id));
    }

    /// The IDs.
    #[must_use]
    pub fn ids(&self) -> BTreeSet<String> {
        self.ids.keys().cloned().collect()
    }
}

/// Who maintained each package from the AUR, as last seen with the version
/// then installed, and since when each change and each package new to the
/// machine has waited. Kept between runs: the AUR keeps no history of its
/// maintainers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Maintainers {
    /// Whether each probation here says why it began, or that it is not known:
    /// a version before 0.12 said nothing.
    #[serde(default)]
    pub told: bool,
    /// Each package installed, by name.
    pub packages: BTreeMap<String, Seen>,
    /// Each package new to the machine that an update needs, by name, as
    /// first seen needed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub new: BTreeMap<String, Waiting>,
    /// Whether the record kept could not be read, so that who maintained
    /// each package, and since when each waited, is lost.
    #[serde(skip)]
    pub lost: bool,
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
    /// The last build of it, if that failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<FailedBuild>,
    /// Who maintains it since they changed from these, and since when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<Waiting>,
    /// Since when, in seconds since the Unix epoch, those who maintain it
    /// have been on probation: since they took it over, or since it was
    /// first needed, new to the machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probation: Option<i64>,
    /// Whether that probation is since they took it over, and not since it was
    /// first seen. Not known, it counts as a change of hands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_hands: Option<bool>,
    /// When the record of who maintained it was found lost, in seconds
    /// since the Unix epoch: it waits from then as after a change of hands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_lost: Option<i64>,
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
            failed: None,
            changed: None,
            probation: None,
            changed_hands: None,
            record_lost: None,
        }
    }
}

/// Who maintains a package that waits, as first seen, and since when it
/// waits: a change of hands starts the wait afresh.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// The maintainer's account, or none when it is orphaned.
    pub maintainer: Option<String>,
    /// The co-maintainers' accounts.
    #[serde(default)]
    pub comaintainers: BTreeSet<String>,
    /// When it was first seen so, in seconds since the Unix epoch.
    pub since: i64,
    /// Whether it was seen to wait with others to maintain it before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub changed_hands: bool,
}

impl Waiting {
    /// The wait of the package the AUR's `answer` describes, as found
    /// `now`: the one `kept` while the same accounts maintain it, or else
    /// one starting now. A kept one said to start later starts now: a clock
    /// set wrong once must not stretch every wait it saw.
    #[must_use]
    pub fn of(answer: &AurPackage, kept: Option<&Self>, now: i64) -> Self {
        match kept {
            Some(kept)
                if kept.maintainer == answer.maintainer
                    && kept.comaintainers == answer.comaintainers =>
            {
                Self {
                    since: kept.since.min(now),
                    ..kept.clone()
                }
            }
            _ => Self {
                maintainer: answer.maintainer.clone(),
                comaintainers: answer.comaintainers.clone(),
                since: now,
                changed_hands: kept.is_some(),
            },
        }
    }
}

impl Maintainers {
    /// What is kept at `path`: nothing when there is no file, as before the
    /// first plan, and a record marked lost, with why on standard error, when
    /// it cannot be read or is cut short. Lost, every package waits afresh.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let read = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.to_string()),
        };
        let mut record = read.unwrap_or_else(|error| {
            eprintln!("{}: {error}", path.display());
            Self {
                lost: true,
                ..Self::default()
            }
        });
        record.tell_first_seen();
        record
    }

    /// Says why each probation began that a version before 0.12 recorded
    /// without. The first check saw every package at one moment, before any
    /// could change hands: only those that share the earliest are surely first
    /// seen.
    fn tell_first_seen(&mut self) {
        if std::mem::replace(&mut self.told, true) {
            return;
        }
        let began: Vec<i64> = self.packages.values().filter_map(|s| s.probation).collect();
        let first = began.iter().min().copied();
        let is_shared = began.iter().filter(|&&at| Some(at) == first).count() > 1;
        for seen in self.packages.values_mut() {
            if seen.probation.is_some() && seen.changed_hands.is_none() {
                seen.changed_hands = (is_shared && seen.probation == first).then_some(false);
            }
        }
    }

    /// Keeps them at `path`, unless the record there is still lost: one
    /// written over it would hold only what was seen since, and each package
    /// it misses would pass for one seen for the first time, which waits less.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if self.lost {
            return Ok(());
        }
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

    /// The text of the page at `url`, its tags left out.
    ///
    /// # Errors
    ///
    /// When the page cannot be read.
    fn page(&mut self, url: &str) -> Result<String, Unavailable>;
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

    /// Whether a driver may load one of `files`, as paths under
    /// `/usr/lib/firmware`, for a device in the machine or one that may be
    /// plugged into it. It may where that cannot be told.
    fn may_load(&mut self, files: &[String]) -> bool;
}

/// A release on GitHub of a file that `releases/latest/download/` serves:
/// temporary, with [`Releases`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Its tag, such as `v0.8.0`.
    pub tag: String,
    /// Where that release serves the file.
    pub url: String,
}

impl Release {
    /// The release that `latest`, an address of the form
    /// `https://github.com/OWNER/NAME/releases/latest/download/FILE`, leads
    /// to when GitHub redirects it to `location`: the same file under
    /// `releases/download/TAG/`. None for anywhere else.
    #[must_use]
    pub fn from_redirect(latest: &str, location: &str) -> Option<Self> {
        let (repository, file) = latest.split_once("/releases/latest/download/")?;
        let tag = location
            .strip_prefix(repository)?
            .strip_prefix("/releases/download/")?
            .strip_suffix(file)?
            .strip_suffix('/')?;
        crate::foreign::is_component(tag).then(|| Self {
            tag: tag.to_owned(),
            url: location.to_owned(),
        })
    }

    /// The file that the same release has for computers whose pacman still has
    /// the library of `libalpm`'s version, such as `16.0.1`:
    /// `NAME-libalpm16.pkg.tar.zst` beside `NAME.pkg.tar.zst`.
    #[must_use]
    pub fn for_libalpm(&self, libalpm: &str) -> Self {
        let soname = libalpm.split('.').next().unwrap_or(libalpm);
        let name = self.url.trim_end_matches(".pkg.tar.zst");
        Self {
            tag: self.tag.clone(),
            url: format!("{name}-libalpm{soname}.pkg.tar.zst"),
        }
    }

    /// Whether it is newer than the build `installed`. Its own build for an
    /// older libalpm, released below the first `pkgrel`, is older than it.
    #[must_use]
    pub fn is_newer_than(&self, installed: &str) -> bool {
        let first = format!("{}-1", self.version());
        alpm::vercmp(first.as_str(), installed) == std::cmp::Ordering::Greater
    }

    /// The version its tag names: the tag less a leading `v`.
    #[must_use]
    pub fn version(&self) -> &str {
        self.tag.strip_prefix('v').unwrap_or(&self.tag)
    }
}

/// A release's file, downloaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Downloaded {
    /// The file.
    pub file: PathBuf,
    /// Its detached signature, `FILE.sig` beside it in the release, when
    /// the release has one; kept under another name.
    pub signature: Option<PathBuf>,
}

/// GitHub's releases of GateIron's own packages, read through the
/// `releases/latest` redirect, since GitHub's API limits how often it is
/// asked. Temporary, until those packages are on the AUR.
pub trait Releases {
    /// The newest release of the file at `latest`, an address under
    /// `releases/latest/download/`.
    ///
    /// # Errors
    ///
    /// When GitHub cannot be asked, or leads somewhere that is not a
    /// release of the file.
    fn latest(&mut self, latest: &str) -> Result<Release, Unavailable>;

    /// The file `release` serves, with its signature when it has one.
    ///
    /// # Errors
    ///
    /// When the file cannot be downloaded.
    fn download(&mut self, release: &Release) -> Result<Downloaded, Unavailable>;

    /// Whether the file `release` serves is kept from an earlier download.
    fn keeps(&self, release: &Release) -> bool;
}

/// The sources the rules read.
pub struct Sources<'a> {
    /// CachyOS's kernel tracker.
    pub tracker: &'a mut dyn Tracker,
    /// The problems reported to Arch and to CachyOS.
    pub reports: &'a mut dyn Reports,
    /// The security flaws known.
    pub flaws: &'a mut dyn Flaws,
    /// CachyOS's archive.
    pub archive: &'a mut dyn Archive,
    /// The AUR.
    pub aur: &'a mut dyn Aur,
    /// The news feeds.
    pub news: &'a mut dyn News,
    /// The machine's hardware.
    pub hardware: &'a mut dyn Hardware,
    /// GateIron's releases: temporary.
    pub releases: &'a mut dyn Releases,
}

impl Sources<'_> {
    /// The same sources, for a while.
    pub fn reborrow(&mut self) -> Sources<'_> {
        Sources {
            tracker: &mut *self.tracker,
            reports: &mut *self.reports,
            flaws: &mut *self.flaws,
            archive: &mut *self.archive,
            aur: &mut *self.aur,
            news: &mut *self.news,
            hardware: &mut *self.hardware,
            releases: &mut *self.releases,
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

#[cfg(test)]
mod tests {
    use super::{Maintainers, Release};

    #[test]
    fn no_record_is_an_empty_one_and_a_record_that_is_not_one_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aur-maintainers.json");

        let absent = Maintainers::load(&path);
        std::fs::write(&path, b"{\"packages\": {\"tool\": {\"maint").unwrap();
        let cut_short = Maintainers::load(&path);

        assert!(!absent.lost);
        assert!(cut_short.lost);
        assert!(cut_short.packages.is_empty());
    }

    #[test]
    fn an_old_record_is_of_a_package_first_seen_only_if_it_began_with_others_at_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aur-maintainers.json");
        let load = |began: &[(&str, i64)]| {
            let packages: serde_json::Map<_, _> = began
                .iter()
                .map(|(name, at)| {
                    let seen = serde_json::json!({
                        "maintainer": "keeper", "version": "1-1", "probation": at,
                    });
                    ((*name).to_owned(), seen)
                })
                .collect();
            let record = serde_json::json!({ "packages": packages });
            std::fs::write(&path, record.to_string()).unwrap();
            let loaded = Maintainers::load(&path).packages;
            loaded
                .into_values()
                .map(|seen| seen.changed_hands)
                .collect::<Vec<_>>()
        };

        assert_eq!(
            load(&[("a", 100), ("b", 100), ("taken", 90_000)]),
            [Some(false), Some(false), None]
        );
        assert_eq!(load(&[("alone", 100)]), [None]);

        load(&[("a", 100), ("b", 100), ("taken", 90_000), ("too", 90_000)]);
        let mut kept = Maintainers::load(&path);
        kept.packages.retain(|_, seen| seen.changed_hands.is_none());
        kept.save(&path).unwrap();
        let later = Maintainers::load(&path).packages;
        assert!(later.values().all(|seen| seen.changed_hands.is_none()));
        assert_eq!(later.len(), 2);
    }

    #[test]
    fn a_lost_record_is_not_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aur-maintainers.json");
        std::fs::write(&path, b"not a record").unwrap();

        Maintainers::load(&path).save(&path).unwrap();

        assert_eq!(std::fs::read(&path).unwrap(), b"not a record");
    }

    const LATEST: &str = "https://github.com/GateIron/Logout-Screen-Plus/releases/latest/download/logout-screen-plus.pkg.tar.zst";

    #[test]
    fn a_release_is_read_from_where_github_sends_its_latest_download() {
        // Recorded from GitHub.
        let location = "https://github.com/GateIron/Logout-Screen-Plus/releases/download/v0.8.0/logout-screen-plus.pkg.tar.zst";

        let release = Release::from_redirect(LATEST, location).unwrap();

        assert_eq!(release.tag, "v0.8.0");
        assert_eq!(release.version(), "0.8.0");
        assert_eq!(release.url, location);
    }

    #[test]
    fn a_redirect_anywhere_else_is_no_release() {
        for location in [
            // GitHub's page for a repository with no release.
            "https://github.com/GateIron/Logout-Screen-Plus/releases",
            "https://github.com/Someone/Logout-Screen-Plus/releases/download/v0.8.0/logout-screen-plus.pkg.tar.zst",
            "https://github.com/GateIron/Logout-Screen-Plus/releases/download/v0.8.0/other.pkg.tar.zst",
            "https://github.com/GateIron/Logout-Screen-Plus/releases/download/a/b/logout-screen-plus.pkg.tar.zst",
            "https://github.com/GateIron/Logout-Screen-Plus/releases/download/../logout-screen-plus.pkg.tar.zst",
        ] {
            assert_eq!(Release::from_redirect(LATEST, location), None, "{location}");
        }
    }
}
