// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! One machine updated every night from the corpus: each night the package
//! manager offers the newest build of each package that had reached the
//! repositories by then, and the tracker and CachyOS's archive answer as they
//! would have that night.
//!
//! The package manager accepts whatever the rules let through: libalpm cannot
//! resolve a corpus that leaves out the rest of the distribution.
//!
//! [`EVERYTHING_ELSE`], one package with a new build every day, stands in for
//! the packages the corpus leaves out, as Arch's repositories change every
//! day.

use crate::corpus::{Build, Corpus, Package};
use crate::recorded::{Nothing, Recorded, newest, relations};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use saferupdate_core::Error;
use saferupdate_core::kept;
use saferupdate_core::offered::FirstOffered;
use saferupdate_core::plan::{
    ArchivedBuild, Change, HoldReason, Need, PendingUpgrade, Plan, Status,
};
use saferupdate_core::planner::{
    self, Attempt, InstalledBuild, Kept, KernelFiles, Local, Offer, PackageManager, Pending, Pick,
    Relations, Replacement, Satisfiers, Standing,
};
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{Archive, Issue, News, Sources, Tracker, Unavailable};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

pub const EVERYTHING_ELSE: &str = "everything-else";

pub struct Night {
    pub at: Timestamp,
    pub plan: Plan,
    pub installed: BTreeMap<String, String>,
    pub first_offered: FirstOffered,
    /// The builds kept as the night began.
    pub kept: kept::Kept,
}

impl Night {
    pub fn date(&self) -> Date {
        TimeZone::UTC.to_datetime(self.at).date()
    }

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

/// A machine up to date on the first night, updated by `rules` on each of
/// `nights`.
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
    let mut local = Local::default();
    nights
        .iter()
        .map(|&at| {
            let plan = plan(
                rules,
                pending(&packages, &installed, at),
                Recorded { corpus, at },
                &mut Nothing,
                &mut local,
                at,
            );
            let kept = local.kept.clone();
            for mut waiting in std::mem::take(&mut local.worth_keeping) {
                let build = &mut waiting.build;
                if !local.kept.has(&build.name, &build.version) {
                    build.url = format!("{}-{}.pkg.tar.zst", build.name, build.version);
                    local.kept.add(waiting);
                }
            }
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
            local.kept.prune(
                |name| {
                    let package = packages.iter().find(|package| package.name == name)?;
                    Some(kept::Standing {
                        installed: installed.get(name)?.version.clone(),
                        offered: newest(package, at)?.version.clone(),
                    })
                },
                |build| rules.boot_wait_is_over(build, &local.first_offered, at.as_second()),
                &[],
            );
            Night {
                at,
                plan,
                first_offered: local.first_offered.clone(),
                kept,
                installed: installed
                    .iter()
                    .map(|(name, build)| ((*name).to_owned(), build.version.clone()))
                    .collect(),
            }
        })
        .collect()
}

/// The plan on night `at` of `year` when a person picks `picks`.
pub fn picked(corpus: &Corpus, rules: &Rules, year: &[Night], at: usize, picks: Vec<Pick>) -> Plan {
    let everything_else = everything_else(&year.iter().map(|night| night.at).collect::<Vec<_>>());
    let packages: Vec<&Package> = corpus
        .packages
        .iter()
        .chain(std::iter::once(&everything_else))
        .collect();
    let night = &year[at];
    let before: BTreeMap<&str, &Build> = packages
        .iter()
        .filter_map(|package| {
            let version = match at.checked_sub(1) {
                Some(before) => year[before].installed.get(&package.name)?,
                None => &newest(package, night.at)?.version,
            };
            let build = package.builds.iter().find(|b| b.version == *version)?;
            Some((package.name.as_str(), build))
        })
        .collect();
    let mut local = Local {
        picks: Some(picks),
        first_offered: night.first_offered.clone(),
        kept: night.kept.clone(),
        ..Local::default()
    };
    plan(
        rules,
        pending(&packages, &before, night.at),
        Recorded {
            corpus,
            at: night.at,
        },
        &mut Nothing,
        &mut local,
        night.at,
    )
}

/// From the repositories or the archive, by name and version.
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

/// The plan at `at` with a new build offered of each of `packages`, where
/// only `news` knows anything.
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
        conflicts: Vec::new(),
        kernels: KernelFiles::default(),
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
                    size: 0,
                    change: Change::Upgrade {
                        from: "1-1".to_owned(),
                    },
                    replaces: Vec::new(),
                },
                published: Some(at.as_second()),
                relations: Relations {
                    base: name.clone(),
                    ..Relations::default()
                },
                installed: Some(build("1-1")),
                kernel: false,
                modules: false,
                firmware: Vec::new(),
            })
            .collect(),
        kept: Vec::new(),
    };
    plan(rules, pending, Nothing, news, &mut Local::default(), at)
}

fn plan<S>(
    rules: &Rules,
    pending: Pending,
    sources: S,
    news: &mut dyn News,
    local: &mut Local,
    at: Timestamp,
) -> Plan
where
    S: Tracker + Archive + Copy,
{
    // Sources holds each source as its own `&mut`, so one Copy value is
    // copied into both.
    let (mut tracker, mut archive) = (sources, sources);
    let sources = Sources {
        tracker: &mut tracker,
        reports: &mut Nothing,
        flaws: &mut Nothing,
        archive: &mut archive,
        aur: &mut Nothing,
        news,
        hardware: &mut Nothing,
        releases: &mut Nothing,
    };
    let created = SystemTime::UNIX_EPOCH
        + Duration::from_secs(at.as_second().try_into().expect("a moment after 1970"));
    planner::plan(&mut Offered { pending }, rules, sources, local, created)
        .expect("every night plans")
}

/// The tracker's issues that the rules read as reports that `build` does not
/// boot, whenever they were open.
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
    let plan = plan(
        rules,
        pending,
        EveryIssue(corpus),
        &mut Nothing,
        &mut Local::default(),
        later,
    );
    match &plan.packages()[0].status {
        Status::Hold {
            reason: HoldReason::ReportedBootBuild { reports },
        } => reports.clone(),
        _ => Vec::new(),
    }
}

/// A build at the start of every day, from the day before the first night.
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
                modules: BTreeSet::new(),
            });
        } else {
            pending.offers.push(offer(package, offered, current));
        }
    }
    pending
}

fn offer(package: &Package, offered: &Build, current: &Build) -> Offer {
    Offer {
        package: PendingUpgrade {
            name: package.name.clone(),
            version: offered.version.clone(),
            repository: package.repository.clone(),
            build_date: offered.built.as_second(),
            download_size: 0,
            size: 0,
            change: Change::Upgrade {
                from: current.version.clone(),
            },
            replaces: Vec::new(),
        },
        published: Some(offered.offered.as_second()),
        relations: relations(offered),
        installed: Some(installed_build(current)),
        kernel: package.kernel,
        modules: false,
        firmware: Vec::new(),
    }
}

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

    fn unlock(&mut self, _: &BTreeSet<String>) -> Result<(), Error> {
        Ok(())
    }

    fn attempt(
        &mut self,
        held: &BTreeSet<String>,
        _: &BTreeMap<String, Need>,
        _: &[Replacement],
        _: &BTreeSet<String>,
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

    fn standing(&self, _: &str) -> Option<Standing> {
        None
    }

    fn relies_on(&self, _: &str) -> bool {
        false
    }

    fn asks_first(&self, _: &str) -> bool {
        false
    }

    fn linking(&self, _: &str) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn satisfiers(&self, _: &str) -> Satisfiers {
        Satisfiers::default()
    }

    fn description(&self, _: &str) -> Option<String> {
        None
    }

    fn relations(&self, _: &str) -> Option<(String, Relations)> {
        None
    }

    fn links(&self, _: &str) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn files(&self, _: &str) -> Vec<String> {
        Vec::new()
    }

    fn kernels(&self) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn libraries(&self) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn requires_signed_files(&self) -> bool {
        false
    }
}

fn installed_build(build: &Build) -> InstalledBuild {
    InstalledBuild {
        version: build.version.clone(),
        depends: build.depends.clone(),
        provides: build.provides.clone(),
        conflicts: Vec::new(),
        kernels: KernelFiles::default(),
    }
}

/// A tracker with every issue open, and an archive that knows of nothing.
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
