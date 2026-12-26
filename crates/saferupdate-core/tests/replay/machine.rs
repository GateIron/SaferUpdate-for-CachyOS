// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! One machine updated every night from the corpus: the planner and the
//! rules decide, through the same traits as on a real machine, and the
//! machine installs what the plan says.
//!
//! Each night the package manager offers the newest build of each package
//! that had reached the repositories by then, and the tracker, CachyOS's
//! archive and Arch's history answer as they would have that night.
//!
//! What this does not cover: the package manager accepts whatever the
//! rules let through, because libalpm's resolution cannot run on a corpus
//! that leaves out the rest of the distribution, so the planner's loop of
//! attempts and missing dependencies is not exercised here; and the live
//! readers in `saferupdate_core::web` are replaced by the corpus.
//! `tests/planning.rs` and the tests in `web.rs` cover those.
//!
//! Everything else the machine has is one package, [`EVERYTHING_ELSE`],
//! with a new build every day. Arch's daily snapshots
//! (`archive.archlinux.org/repos/YYYY/MM/DD/`) bear that out: on every one
//! of the 419 days from 2025-10-01 to 2026-12-10 that has a snapshot, its
//! core.db or extra.db differs in size from the snapshot before it.

use crate::corpus::{Build, Corpus, Package};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use saferupdate_core::Error;
use saferupdate_core::plan::{
    ArchivedBuild, Change, HoldReason, Need, PendingUpgrade, Plan, Status,
};
use saferupdate_core::planner::{
    self, Attempt, InstalledBuild, Kept, Local, Offer, PackageManager, Pending, Relations,
    Replacement, Satisfiers,
};
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{
    Archive, Aur, AurPackage, Downloaded, Hardware, History, Issue, News, NewsItem, PciDevice,
    Published, Release, Releases, Sources, Tracker, Unavailable,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, SystemTime};

/// The stand-in for every package the corpus leaves out.
pub const EVERYTHING_ELSE: &str = "everything-else";

/// How many builds of each package CachyOS's archive keeps.
pub const ARCHIVED_BUILDS: usize = 3;

/// The plan made on one night, and what the machine had once it was done.
pub struct Night {
    pub at: Timestamp,
    pub plan: Plan,
    pub installed: BTreeMap<String, String>,
}

impl Night {
    /// The day the night falls on.
    pub fn date(&self) -> Date {
        TimeZone::UTC.to_datetime(self.at).date()
    }

    /// The name and version of each build that installed.
    pub fn installs(&self) -> impl Iterator<Item = (&str, &str)> {
        installs(&self.plan)
    }
}

/// Every night at 03:00 UTC from `first` to `last`.
pub fn nights(first: Date, last: Date) -> Vec<Timestamp> {
    let mut nights = Vec::new();
    let mut day = first;
    while day <= last {
        let night = TimeZone::UTC
            .to_timestamp(day.at(3, 0, 0, 0))
            .expect("a night in range");
        nights.push(night);
        day = day.tomorrow().expect("a day in range");
    }
    nights
}

/// The plans of a machine that updates on each of `nights` by `rules`, up to
/// date on the first.
pub fn replay(corpus: &Corpus, rules: &Rules, nights: &[Timestamp]) -> Vec<Night> {
    let everything_else = everything_else(nights);
    let packages: Vec<&Package> = corpus
        .packages
        .iter()
        .chain(std::iter::once(&everything_else))
        .collect();
    let mut installed: BTreeMap<&str, &Build> = packages
        .iter()
        .filter_map(|package| Some((package.name.as_str(), newest(package, nights[0])?)))
        .collect();
    nights
        .iter()
        .map(|&at| {
            let plan = plan(
                rules,
                pending(&packages, &installed, at),
                Recorded { corpus, at },
                &mut Nothing,
                at,
            );
            for (name, version) in installs(&plan) {
                let package = packages
                    .iter()
                    .find(|package| package.name == name)
                    .expect("what installs is in the corpus");
                let build = package
                    .builds
                    .iter()
                    .find(|build| build.version == version)
                    .expect("what installs is in the corpus");
                installed.insert(&package.name, build);
            }
            Night {
                at,
                plan,
                installed: installed
                    .iter()
                    .map(|(name, build)| ((*name).to_owned(), build.version.clone()))
                    .collect(),
            }
        })
        .collect()
}

/// The name and version of each build `plan` installs, from the
/// repositories or the archive.
fn installs(plan: &Plan) -> impl Iterator<Item = (&str, &str)> {
    plan.packages()
        .iter()
        .filter(|entry| entry.status == Status::Install)
        .map(|entry| (entry.package.name.as_str(), entry.package.version.as_str()))
        .chain(
            plan.archived()
                .iter()
                .map(|entry| (entry.build.name.as_str(), entry.build.version.as_str())),
        )
}

/// The plan at `at` for a machine with each of `packages` offered a new
/// build, with `news` the only source that knows anything.
pub fn plan_with_news(
    rules: &Rules,
    packages: &BTreeSet<String>,
    news: &mut dyn News,
    at: Timestamp,
) -> Plan {
    let build = |version: &str| InstalledBuild {
        version: version.to_owned(),
        depends: Vec::new(),
        provides: Vec::new(),
    };
    let pending = Pending {
        offers: packages
            .iter()
            .map(|name| Offer {
                package: PendingUpgrade {
                    name: name.clone(),
                    version: "2-1".to_owned(),
                    repository: "extra".to_owned(),
                    build_date: at.as_second(),
                    download_size: 0,
                    change: Change::Upgrade {
                        from: "1-1".to_owned(),
                    },
                    replaces: Vec::new(),
                },
                relations: Relations {
                    base: name.clone(),
                    ..Relations::default()
                },
                installed: Some(build("1-1")),
                kernel: false,
            })
            .collect(),
        kept: Vec::new(),
    };
    plan(rules, pending, Nothing, news, at)
}

/// The plan for `pending` at `at`, with `sources` answering for the
/// tracker, the archive and the history, and `news` for the news.
fn plan<S>(rules: &Rules, pending: Pending, sources: S, news: &mut dyn News, at: Timestamp) -> Plan
where
    S: Tracker + Archive + History + Copy,
{
    // Sources holds each source as its own `&mut`, so one Copy value is
    // copied into three.
    let (mut tracker, mut archive, mut history) = (sources, sources, sources);
    let sources = Sources {
        tracker: &mut tracker,
        archive: &mut archive,
        history: &mut history,
        aur: &mut Nothing,
        news,
        hardware: &mut Nothing,
        releases: &mut Nothing,
    };
    let created = SystemTime::UNIX_EPOCH
        + Duration::from_secs(at.as_second().try_into().expect("a moment after 1970"));
    planner::plan(
        &mut Offered { pending },
        rules,
        sources,
        &mut Local::default(),
        created,
    )
    .expect("every night plans")
}

/// The numbers of the tracker's issues that the rules read as reports that
/// `build` of `package` does not boot, whenever they were open: what the
/// plan says when the build is offered long after its wait, in place of the
/// one before it, with every issue open.
pub fn reports(rules: &Rules, corpus: &Corpus, package: &Package, build: &Build) -> Vec<u64> {
    let position = package
        .builds
        .iter()
        .position(|candidate| candidate.version == build.version)
        .expect("the build is the package's");
    let Some(before) = position
        .checked_sub(1)
        .map(|before| &package.builds[before])
    else {
        return Vec::new();
    };
    let pending = Pending {
        offers: vec![offer(package, build, before)],
        kept: Vec::new(),
    };
    let later = build
        .built
        .checked_add((365 * 24).hours())
        .expect("a moment in range");
    let plan = plan(rules, pending, EveryIssue(corpus), &mut Nothing, later);
    match &plan.packages()[0].status {
        Status::Hold {
            reason: HoldReason::ReportedBootBuild { reports },
        } => reports.clone(),
        _ => Vec::new(),
    }
}

/// The newest build of `package` in the repositories at `at`.
fn newest(package: &Package, at: Timestamp) -> Option<&Build> {
    package
        .builds
        .iter()
        .rev()
        .find(|build| build.offered <= at)
}

/// [`EVERYTHING_ELSE`]: a build at the start of every day, from the day
/// before the first night.
fn everything_else(nights: &[Timestamp]) -> Package {
    let first = TimeZone::UTC
        .to_datetime(nights[0])
        .date()
        .yesterday()
        .expect("a day in range");
    let last = TimeZone::UTC.to_datetime(nights[nights.len() - 1]).date();
    let mut builds = Vec::new();
    let mut day = first;
    while day <= last {
        let at = TimeZone::UTC
            .to_timestamp(day.at(0, 0, 0, 0))
            .expect("a day in range");
        builds.push(Build {
            version: format!("{}-1", day.strftime("%Y%m%d")),
            built: at,
            offered: at,
            base: EVERYTHING_ELSE.to_owned(),
            groups: Vec::new(),
            depends: Vec::new(),
            provides: Vec::new(),
        });
        day = day.tomorrow().expect("a day in range");
    }
    Package {
        name: EVERYTHING_ELSE.to_owned(),
        repository: "extra".to_owned(),
        kernel: false,
        uploaded: Vec::new(),
        builds,
    }
}

/// What the package manager offers on a night: the newest build of each
/// package installed.
fn pending(packages: &[&Package], installed: &BTreeMap<&str, &Build>, at: Timestamp) -> Pending {
    let mut pending = Pending::default();
    for package in packages {
        let Some(&current) = installed.get(package.name.as_str()) else {
            continue;
        };
        let offered = newest(package, at).expect("an installed package has a build");
        if offered.version == current.version {
            pending.kept.push(Kept {
                name: package.name.clone(),
                build: installed_build(current),
                foreign: false,
            });
        } else {
            pending.offers.push(offer(package, offered, current));
        }
    }
    pending
}

/// `offered` as an upgrade from `current`.
fn offer(package: &Package, offered: &Build, current: &Build) -> Offer {
    Offer {
        package: PendingUpgrade {
            name: package.name.clone(),
            version: offered.version.clone(),
            repository: package.repository.clone(),
            build_date: offered.built.as_second(),
            download_size: 0,
            change: Change::Upgrade {
                from: current.version.clone(),
            },
            replaces: Vec::new(),
        },
        relations: relations(offered),
        installed: Some(installed_build(current)),
        kernel: package.kernel,
    }
}

/// A package manager that accepts any upgrade of what it offers.
struct Offered {
    pending: Pending,
}

impl PackageManager for Offered {
    fn pending(&mut self) -> Result<Pending, Error> {
        Ok(self.pending.clone())
    }

    fn ignores(&self, _: &str) -> bool {
        false
    }

    fn attempt(
        &mut self,
        held: &BTreeSet<String>,
        _: &BTreeMap<String, Need>,
        _: &[Replacement],
        _: &BTreeSet<String>,
    ) -> Result<Attempt, Error> {
        Ok(Attempt::Accepted(
            self.pending
                .offers
                .iter()
                .filter(|offer| !held.contains(&offer.package.name))
                .map(|offer| offer.package.clone())
                .collect(),
        ))
    }

    fn satisfiers(&self, _: &str) -> Satisfiers {
        Satisfiers::default()
    }

    fn links(&self, _: &str) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn files(&self, _: &str) -> Vec<String> {
        Vec::new()
    }

    fn libraries(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn requires_signed_files(&self) -> bool {
        false
    }
}

/// The sources the corpus does not cover: no package is foreign, no news
/// asks for steps, and the machine has no NVIDIA card; and for the news
/// replay, no report, archived build or upload either.
#[derive(Clone, Copy)]
struct Nothing;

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

fn relations(build: &Build) -> Relations {
    Relations {
        base: build.base.clone(),
        groups: build.groups.clone(),
        depends: build.depends.clone(),
        provides: build.provides.clone(),
    }
}

fn installed_build(build: &Build) -> InstalledBuild {
    InstalledBuild {
        version: build.version.clone(),
        depends: build.depends.clone(),
        provides: build.provides.clone(),
    }
}

/// The tracker, CachyOS's archive and Arch's history as they were at `at`.
#[derive(Clone, Copy)]
struct Recorded<'c> {
    corpus: &'c Corpus,
    at: Timestamp,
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

/// A tracker with every issue open, and an archive and a history that know
/// of nothing.
#[derive(Clone, Copy)]
struct EveryIssue<'c>(&'c Corpus);

impl Tracker for EveryIssue<'_> {
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
        Ok(self
            .0
            .tracker
            .issues
            .iter()
            .map(|issue| Issue {
                number: issue.number,
                title: issue.title.clone(),
                opened: issue.opened.as_second(),
            })
            .collect())
    }
}

impl Archive for EveryIssue<'_> {
    fn builds(&mut self, _: &str, _: &str) -> Result<Vec<ArchivedBuild>, Unavailable> {
        Ok(Vec::new())
    }

    fn relations(&mut self, archived: &ArchivedBuild) -> Result<Relations, Unavailable> {
        Err(Unavailable::new(&archived.url, "not kept"))
    }
}

impl History for EveryIssue<'_> {
    fn published(&mut self, _: &str) -> Result<Vec<Published>, Unavailable> {
        Ok(Vec::new())
    }
}
