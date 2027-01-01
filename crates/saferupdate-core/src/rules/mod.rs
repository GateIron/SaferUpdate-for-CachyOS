// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The rules that hold an update back, as data: SaferUpdate's own in
//! `data/rules.toml`, and the administrator's changes to them in
//! `/etc/saferupdate.conf`.
//!
//! An unread news item that asks for manual steps and does not say with which
//! packages holds everything. Otherwise the NVIDIA, boot, release and report
//! rules name, in that order, the packages that wait on their own account, and
//! unread news holds those it is about. The first reason given for a package stands,
//! but of two waits for time the later does, a security fix can end or shorten
//! one, and a report counts over one. If one of those packages holds everything, the rules are done. If
//! not, what waits with them is added until nothing more does, and the boot
//! packages that wait take together the newest builds that qualify and fit, as
//! `walkback` says. Foreign packages are judged last, on what waits once the
//! package manager has settled the upgrade. The rules decide only from what
//! they are given, with the clock passed in.

mod boot;
mod flaws;
mod foreign;
mod graph;
mod needs;
mod news;
mod nvidia;
mod release;
mod reports;
mod values;
mod waits;
mod walkback;

pub(crate) use flaws::FlawRules;
pub(crate) use foreign::foreign;
pub(crate) use graph::{Graph, Ties};
pub(crate) use needs::{Needs, built_on, needing, needs, sets};
pub(crate) use reports::ArchReports;
pub use waits::{Wait, WaitFor, set_waits};

use crate::Error;
use crate::kept::{Kept, KeptBuild};
use crate::offered::FirstOffered;
use crate::plan::{ArchivedBuild, HoldReason, Notice, Upcoming};
use crate::planner::Replacement;
use crate::sources::{Acknowledged, News, Sources, Unavailable};
use boot::BootRules;
use flaws::Fixes;
use graph::Keeps;
use jiff::Timestamp;
use jiff::tz::TimeZone;
use news::{Asking, NewsRules};
use nvidia::NvidiaRules;
use release::ReleaseRules;
use reports::ReportRules;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use std::{fs, io};
use walkback::Known;

/// The rules as shipped. The copy the package installs is only to read: the
/// service still runs when it replaces its own package, and plans again at
/// once, by rules that must be the ones it was built with.
const BUILT_IN: &str = include_str!("../../../../data/rules.toml");

/// The rules that hold an update back.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    boot: BootRules,
    releases: ReleaseRules,
    essential: Essential,
    reports: ReportRules,
    flaws: FlawRules,
    nvidia: NvidiaRules,
    news: NewsRules,
    aur: Aur,
    gateiron: GateIron,
    checks: Checks,
    install: Install,
    schedule: Schedule,
    /// The settings in the overrides that the rules do not know, each by its
    /// place in the file.
    #[serde(skip)]
    unrecognized: Vec<String>,
    /// Where the days begin that waits end with, or none to count to the
    /// second.
    #[serde(skip)]
    zone: Option<TimeZone>,
}

/// What a person is never offered to remove.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Essential {
    packages: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Aur {
    /// The AUR's RPC interface, version 5, asked for package information at
    /// `<rpc>/info` and for providers at `<rpc>/search/<name>`.
    rpc: values::HttpsUrl,
    /// Each package's build is cloned from `<git>/<base>.git`.
    git: values::HttpsUrl,
    /// For one package's build.
    build_timeout_minutes: u64,
    /// For all of a run's builds together.
    builds_timeout_minutes: u64,
    build_memory_mib: u64,
    /// Processes and threads together.
    build_tasks: u32,
    /// The endings of names of packages built elsewhere.
    prebuilt_suffixes: Vec<String>,
    /// Days a package waits after its maintainers change, or as one new to the
    /// machine.
    wait_days: u32,
    /// Days after that change, or after it was first needed, during which each
    /// new build waits `wait_days` from when it was pushed.
    probation_days: u32,
}

/// GateIron's own packages, which update from their newest release on GitHub
/// until they are on the AUR. Temporary: this goes with [`crate::gateiron`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct GateIron {
    keys: values::PublicKeys,
    packages: Vec<Listed>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Listed {
    name: values::PackageName,
    url: values::LatestDownload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BuildLimits {
    /// One package's, all its steps together.
    pub build: std::time::Duration,
    /// All of a run's builds together.
    pub run: std::time::Duration,
    pub memory_mib: u64,
    pub tasks: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checks {
    /// The least charge an update starts with on batteries, in percent.
    min_battery: u8,
    /// Room the root keeps beyond what an update adds, in MiB.
    spare_root_mib: u64,
    /// Room `/boot` needs when kernels install, as a share of their boot
    /// images there now, in percent.
    boot_room_percent: u16,
    /// On btrfs, the least space left to allocate, in MiB.
    btrfs_unallocated_mib: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Install {
    /// The packages of pacman's signing keys, which install first.
    keyrings: Vec<values::PackageName>,
    /// What a person is told is the usual choice, of several packages that
    /// provide the same.
    usual: Vec<values::PackageName>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Schedule {
    /// Seconds a signed-in person has to postpone a scheduled update.
    countdown_seconds: u32,
    /// Days since the last update before a night missed is made up.
    catch_up_days: u32,
}

/// What a person is told of a build that installs before its wait is over.
fn early_fix(name: &str, version: &str, flaw: &str) -> String {
    format!(
        "{name} {version} installs without waiting, as it fixes a security flaw known to be used \
         in attacks: {flaw}."
    )
}

#[derive(Clone, Copy)]
pub(crate) enum Deciding<'p> {
    Rules,
    /// A person, who picked it. What holds everything back holds only itself
    /// then, and what needs it.
    Person {
        /// The archived builds they picked, by name and version.
        archived: &'p BTreeSet<(String, String)>,
        /// What installs when nobody picks.
        ready: &'p BTreeSet<String>,
    },
}

impl Deciding<'_> {
    pub(crate) fn ties(self) -> Ties {
        match self {
            Self::Rules => Ties::BuiltOn,
            Self::Person { .. } => Ties::Needing,
        }
    }

    /// Whether `package` installs without `other`, which is released with it,
    /// as it does when nobody picks.
    fn leaves(self, package: &str, other: &str) -> bool {
        matches!(self, Self::Person { ready, .. }
            if ready.contains(package) && !ready.contains(other))
    }
}

pub(crate) struct Decisions {
    pub holds: BTreeMap<String, HoldReason>,
    /// The archived builds that install in place of boot packages that wait.
    pub archived: Vec<Replacement>,
    /// The archived builds that would install as more waits end.
    pub upcoming: Vec<Upcoming>,
    pub warnings: Vec<String>,
}

impl Decisions {
    /// What waits, with no older build to install.
    fn none_older(holds: BTreeMap<String, HoldReason>, warnings: Vec<String>) -> Self {
        Self {
            holds,
            archived: Vec::new(),
            upcoming: Vec::new(),
            warnings,
        }
    }
}

impl Rules {
    /// Where the administrator changes the shipped rules.
    pub const OVERRIDES: &str = "/etc/saferupdate.conf";

    /// The shipped rules, with `overrides` over them when it exists. A key
    /// there replaces the shipped one, and a list the whole list.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, or holds a value the rules refuse. A key
    /// they do not have is left out, and each plan warns of it.
    pub fn with_overrides(overrides: &Path) -> Result<Self, Error> {
        Self::layered(BUILT_IN, overrides)
    }

    /// The rules in `defaults`, with `overrides` over them as
    /// [`Self::with_overrides`] puts them.
    ///
    /// # Errors
    ///
    /// As for [`Self::with_overrides`], and when `defaults` does not
    /// describe the rules.
    pub fn layered(defaults: &str, overrides: &Path) -> Result<Self, Error> {
        let text = read(overrides)?.unwrap_or_default();
        Self::reading(defaults, overrides, &text)
    }

    /// As [`Self::layered`], with `text` as what is in `overrides`.
    fn reading(defaults: &str, overrides: &Path, text: &str) -> Result<Self, Error> {
        let shipped = Path::new("rules.toml");
        let defaults_table = parse(shipped, defaults)?;
        Self::deserialize(defaults_table.clone()).map_err(|error| Error::RulesInvalid {
            path: shipped.to_owned(),
            why: error.message().to_owned(),
        })?;
        let mut overriding = parse(overrides, text)?;
        let mut unrecognized = Vec::new();
        loop {
            let mut table = defaults_table.clone();
            merge(&mut table, overriding.clone());
            let error = match Self::deserialize(table) {
                Ok(rules) => {
                    return Ok(Self {
                        unrecognized,
                        ..rules
                    });
                }
                Err(error) => error,
            };
            let why = match wrong_key(&defaults_table, &overriding) {
                Some(wrong) if wrong.unknown => {
                    remove(&mut overriding, &wrong.path);
                    if !unrecognized.contains(&wrong.place) {
                        unrecognized.push(wrong.place);
                    }
                    continue;
                }
                Some(wrong) => format!("{}: {}", wrong.place, wrong.why),
                None => error.message().to_owned(),
            };
            return Err(Error::RulesInvalid {
                path: overrides.to_owned(),
                why,
            });
        }
    }

    /// These rules with each wait ending as the day it ends on begins in
    /// `zone`, so that a person can be told the day alone.
    #[must_use]
    pub fn counting_days_in(self, zone: TimeZone) -> Self {
        Self {
            zone: Some(zone),
            ..self
        }
    }

    /// The moment waits are counted to at `now`: the last of its day when
    /// waits end with days, so that what ends later that day has ended.
    pub(crate) fn counted_to(&self, now: i64) -> i64 {
        let Some(zone) = &self.zone else {
            return now;
        };
        Timestamp::from_second(now)
            .and_then(|now| now.to_zoned_datetime(zone.clone()).end_of_day())
            .map_or(now, |end| end.timestamp().as_second())
    }

    /// These rules with every wait for time lifted. A build reported not to
    /// boot still waits, and so does one the tracker could not be read to
    /// check. So does a package from the AUR waiting after its maintainers
    /// changed, or as new to the machine: that wait guards against what a build
    /// may do, and is lifted only package by package, with an administrator's
    /// password.
    #[must_use]
    pub fn without_time_waits(&self) -> Self {
        let mut rules = self.clone();
        rules.boot.wait_days = 0;
        rules.boot.replacement_wait_days = 0;
        rules.boot.urgent_wait_days = 0;
        rules.releases.series_wait_days = 0;
        rules.releases.foundation_wait_days = None;
        rules.releases.build_wait_days = 0;
        rules.reports.later_version_days = 0;
        rules
    }

    /// These rules as they bind a person who picks what installs: no wait for
    /// time, nor for a problem reported, which the window says. A build
    /// reported not to boot still waits.
    pub(crate) fn for_a_person(&self) -> Self {
        let mut rules = self.without_time_waits();
        rules.reports.days = 0;
        rules
    }

    /// Days a boot package's build is out before it may install.
    #[must_use]
    pub fn boot_wait_days(&self) -> u32 {
        self.boot.wait_days
    }

    /// Days a package from the AUR waits after its maintainers change, or as
    /// one new to the machine.
    #[must_use]
    pub fn aur_wait_days(&self) -> u32 {
        self.aur.wait_days
    }

    /// Days after a package from the AUR changed hands, or was first
    /// needed, during which each new build of it waits.
    #[must_use]
    pub fn aur_probation_days(&self) -> u32 {
        self.aur.probation_days
    }

    /// What starts the machine besides the kernels.
    #[must_use]
    pub fn boot_packages(&self) -> &[String] {
        &self.boot.packages
    }

    /// Whether the computer runs on `package`, besides its kernels.
    pub(crate) fn is_essential(&self, package: &str) -> bool {
        self.essential.packages.contains(package)
            || self.boot.packages.iter().any(|name| name == package)
            || self.releases.is_foundation(package)
    }

    pub(crate) fn min_battery(&self) -> u8 {
        self.checks.min_battery
    }

    /// Bytes the root keeps free beyond what an update adds.
    pub(crate) fn spare_root(&self) -> u64 {
        self.checks.spare_root_mib.saturating_mul(1024 * 1024)
    }

    pub(crate) fn boot_room_percent(&self) -> u16 {
        self.checks.boot_room_percent
    }

    /// In bytes.
    pub(crate) fn btrfs_unallocated(&self) -> u64 {
        self.checks
            .btrfs_unallocated_mib
            .saturating_mul(1024 * 1024)
    }

    pub(crate) fn is_keyring(&self, name: &str) -> bool {
        self.install
            .keyrings
            .iter()
            .any(|keyring| &**keyring == name)
    }

    pub(crate) fn is_usual(&self, name: &str) -> bool {
        self.install.usual.iter().any(|usual| &**usual == name)
    }

    /// How long a signed-in person has to postpone a scheduled update.
    #[must_use]
    pub fn countdown(&self) -> Duration {
        Duration::from_secs(self.schedule.countdown_seconds.into())
    }

    /// How long since the last update before a night missed is made up.
    #[must_use]
    pub fn catch_up_after(&self) -> Duration {
        Duration::from_secs(u64::from(self.schedule.catch_up_days) * 86_400)
    }

    /// On GitHub, as `owner/name`.
    pub(crate) fn tracker_repository(&self) -> &str {
        &self.boot.tracker.repository
    }

    pub(crate) fn tracker_fresh_for(&self) -> Duration {
        Duration::from_secs(u64::from(self.boot.tracker.fresh_minutes.get()) * 60)
    }

    pub(crate) fn arch_reports(&self) -> &ArchReports {
        &self.reports.arch
    }

    pub(crate) fn flaw_lists(&self) -> &FlawRules {
        &self.flaws
    }

    /// CachyOS's reports on GitHub, as `owner/name`, and the label of a problem
    /// among them; none when no title makes one serious.
    pub(crate) fn cachyos_reports(&self) -> Option<(&str, &str)> {
        let reports = &self.reports.cachyos;
        (!reports.phrases.is_empty()).then_some((&reports.repository, &reports.label))
    }

    pub(crate) fn reports_fresh_for(&self) -> Duration {
        Duration::from_secs(u64::from(self.reports.fresh_minutes.get()) * 60)
    }

    /// How long a report counts, from when it was opened.
    pub(crate) fn reports_count_for(&self) -> Duration {
        Duration::from_secs(u64::from(self.reports.days) * 86_400)
    }

    pub(crate) fn archive_url(&self) -> &str {
        &self.boot.archive.url
    }

    pub(crate) fn aur_rpc_url(&self) -> &str {
        self.aur.rpc.trim_end_matches('/')
    }

    pub(crate) fn aur_git(&self) -> &str {
        &self.aur.git
    }

    pub(crate) fn build_limits(&self) -> BuildLimits {
        let minutes = |count: u64| std::time::Duration::from_secs(count.saturating_mul(60));
        BuildLimits {
            build: minutes(self.aur.build_timeout_minutes),
            run: minutes(self.aur.builds_timeout_minutes),
            memory_mib: self.aur.build_memory_mib,
            tasks: self.aur.build_tasks,
        }
    }

    /// How long a news item counts after it is published, in seconds.
    #[must_use]
    pub fn news_window(&self) -> i64 {
        self.news.window()
    }

    /// Whether a foreign package of this name is built elsewhere, by its
    /// name alone.
    pub(crate) fn is_prebuilt(&self, name: &str) -> bool {
        self.aur
            .prebuilt_suffixes
            .iter()
            .any(|suffix| name.ends_with(suffix.as_str()))
    }

    /// Each by name, with the address its newest release serves it at.
    pub(crate) fn gateiron_packages(&self) -> impl Iterator<Item = (&str, &str)> {
        self.gateiron
            .packages
            .iter()
            .map(|listed| (&*listed.name, &*listed.url))
    }

    /// Whether a package is one of GateIron's own, which update only from their
    /// releases.
    pub(crate) fn is_gateiron(&self, name: &str) -> bool {
        self.gateiron_packages().any(|(listed, _)| listed == name)
    }

    /// As gpgv reads a keyring.
    pub(crate) fn gateiron_keys(&self) -> &[u8] {
        self.gateiron.keys.packets()
    }

    /// The recent news items that ask for manual steps and are not in
    /// `acknowledged`, with a warning for each feed or page that cannot be
    /// read. An item counts only when its title names one of `packages`, unless
    /// its feed is read on its pages.
    pub(crate) fn unread_news(
        &self,
        news: &mut dyn News,
        now: i64,
        acknowledged: &mut Acknowledged,
        packages: &BTreeSet<&str>,
    ) -> (Vec<Asking>, Vec<String>) {
        self.news.unread(news, now, acknowledged, packages)
    }

    /// Notes in `offered` the releases `graph` offers `now` that may have to
    /// wait.
    pub(crate) fn note_offers(&self, graph: &Graph<'_>, offered: &mut FirstOffered, now: i64) {
        let releases = self.releases.offered(graph).chain(self.boot.offered(graph));
        offered.update(releases, now);
    }

    /// Decides which of the packages in `graph` wait as of `now`, in seconds
    /// since the Unix epoch, besides those `held` already. `offered` says since
    /// when each release has been out, and `kept` has the builds that waited.
    /// No archived build in `lacking`, by name and version, installs.
    /// What an unread item of `news` is about waits, or everything when that
    /// is not known.
    #[expect(clippy::too_many_arguments, reason = "each is read from elsewhere")]
    pub(crate) fn decide(
        &self,
        graph: &Graph<'_>,
        sources: &mut Sources<'_>,
        offered: &FirstOffered,
        kept: &Kept,
        lacking: &BTreeSet<(String, String)>,
        now: i64,
        held: &BTreeMap<String, HoldReason>,
        news: &[Notice],
        deciding: Deciding<'_>,
    ) -> Decisions {
        let now = self.counted_to(now);
        // What is ignored still has the rest wait for it while it is new, so
        // it is judged as the others are before its own reason stands.
        let (ignored, mut holds): (BTreeMap<_, _>, BTreeMap<_, _>) = held
            .clone()
            .into_iter()
            .partition(|(_, reason)| *reason == HoldReason::Ignored);
        let mut warnings: Vec<String> = self
            .unrecognized
            .iter()
            .map(|place| {
                format!(
                    "An unrecognized setting in {} is ignored: {place}",
                    Self::OVERRIDES
                )
            })
            .collect();
        if let Some(notice) = news.iter().find(|notice| notice.holds_everything) {
            graph.hold_all(&mut holds, |_| notice.reason());
            return Decisions::none_older(holds, warnings);
        }
        let issues = self.boot.read_tracker(graph, sources.tracker);
        self.nvidia
            .nominate(graph, sources.hardware, &mut holds, &mut warnings);
        self.boot
            .nominate(graph, issues.as_ref(), offered, now, &mut holds);
        self.releases.nominate(graph, offered, now, &mut holds);
        let fixes = if holds.values().any(|hold| hold.waited_out().is_some()) {
            Fixes::read(sources.flaws, &mut warnings)
        } else {
            Fixes::none()
        };
        let (given, mut own) = holds
            .into_iter()
            .partition(|(name, _)| held.contains_key(name));
        holds = given;
        let unread = issues.as_ref().and_then(|issues| issues.as_ref().err());
        self.hurry(graph, &fixes, unread, offered, now, &mut own, &mut warnings);
        holds.append(&mut own);
        let problems =
            self.reports
                .read(graph, sources.reports, sources.hardware, now, &mut warnings);
        problems.nominate(graph, &mut holds);
        for node in graph.nodes() {
            let notice = news.iter().find(|notice| notice.holds(node.name()));
            // A wait that ends by itself would hide what is asked of a person.
            let ends = holds
                .get(node.name())
                .is_none_or(|reason| !matches!(reason, HoldReason::UnsupportedGpu { .. }));
            if let Some(notice) = notice.filter(|_| ends && !held.contains_key(node.name())) {
                holds.insert(node.name().to_owned(), notice.reason());
            }
        }
        let foundation = holds
            .keys()
            .find(|name| self.releases.holds_everything(name))
            .cloned();
        if let (Deciding::Rules, Some(foundation)) = (deciding, foundation) {
            graph.hold_all(&mut holds, |_| HoldReason::EverythingWaits {
                waits_for: foundation.clone(),
            });
            return Decisions::none_older(holds, warnings);
        }
        holds.extend(ignored);
        let expand = |holds: &mut BTreeMap<String, HoldReason>, keeps: &Keeps<'_>| {
            self.expand(graph, holds, keeps, deciding);
        };
        let Some(Ok(issues)) = &issues else {
            // Without the tracker, no build can be shown to have no report.
            expand(&mut holds, &Keeps::new());
            return Decisions::none_older(holds, warnings);
        };
        let decisions = self.boot.walk_back(
            graph,
            &holds,
            expand,
            sources.archive,
            &Known {
                issues,
                problems: &problems,
                fixes: &fixes,
                releases: &self.releases,
                offered,
                kept,
                lacking,
                now,
                picked: match deciding {
                    Deciding::Rules => None,
                    Deciding::Person { archived, .. } => Some(archived),
                },
            },
        );
        warnings.extend(decisions.warnings);
        Decisions {
            warnings,
            ..decisions
        }
    }

    /// Ends in `holds` the waits for time of what fixes a flaw under attack,
    /// and shortens those of what starts the machine and fixes a serious one.
    /// What starts the machine and fixes one under attack waits on: the
    /// walkback finds the build that fixes it and fits. Nothing that starts the
    /// machine installs while the tracker is `unread`.
    #[expect(clippy::too_many_arguments, reason = "each is read from elsewhere")]
    fn hurry(
        &self,
        graph: &Graph<'_>,
        fixes: &Fixes,
        unread: Option<&Unavailable>,
        offered: &FirstOffered,
        now: i64,
        holds: &mut BTreeMap<String, HoldReason>,
        warnings: &mut Vec<String>,
    ) {
        for node in graph.nodes() {
            let name = node.name();
            let version = &node.offer().package.version;
            let Some(reason) = holds.get_mut(name) else {
                continue;
            };
            if reason.waited_out().is_none() {
                continue;
            }
            if self.boot.starts_machine(node) {
                if !matches!(reason, HoldReason::NewBootBuild { .. }) {
                    continue;
                }
                let since = offered.since(name, version).unwrap_or(now);
                let qualifies = self.boot.ready(node, version, since, offered, fixes);
                *reason = self
                    .releases
                    .wait(node, version, offered, now)
                    .filter(|wait| wait.waited_out() > Some(qualifies))
                    .unwrap_or(HoldReason::NewBootBuild { qualifies });
                if reason.waited_out() > Some(now) {
                    continue;
                }
                match unread {
                    None => {
                        holds.remove(name);
                    }
                    Some(unavailable) => {
                        *reason = HoldReason::UncheckedBootBuild {
                            readable_from: unavailable.readable_from,
                        };
                    }
                }
            } else if let Some(flaw) = fixes.under_attack(node, version) {
                holds.remove(name);
                warnings.push(early_fix(name, version, flaw));
            }
        }
    }

    fn expand(
        &self,
        graph: &Graph<'_>,
        holds: &mut BTreeMap<String, HoldReason>,
        keeps: &Keeps<'_>,
        deciding: Deciding<'_>,
    ) {
        graph.expand(holds, keeps, deciding, |group| self.is_release_group(group));
    }

    pub(crate) fn is_release_group(&self, group: &str) -> bool {
        self.releases.is_release_group(group)
    }

    /// The builds `graph` offers that are worth keeping while they wait: of
    /// what starts the machine, and of what installs only with one of its
    /// builds.
    pub(crate) fn worth_keeping(
        &self,
        graph: &Graph<'_>,
        holds: &BTreeMap<String, HoldReason>,
    ) -> Vec<KeptBuild> {
        self.boot.worth_keeping(graph, holds)
    }

    /// Whether the wait of `build`, of what starts the machine, is over by
    /// `now`, whatever else holds it.
    #[must_use]
    pub fn boot_wait_is_over(
        &self,
        build: &ArchivedBuild,
        offered: &FirstOffered,
        now: i64,
    ) -> bool {
        let ArchivedBuild { name, version, .. } = build;
        let since = offered.since(name, version).unwrap_or(build.published);
        self.boot.qualifies(name, version, since, offered) <= self.counted_to(now)
    }

    /// Every reason each package in `graph` waits on its own account as of
    /// `now`, a map for each rule.
    pub(crate) fn reasons(
        &self,
        graph: &Graph<'_>,
        sources: &mut Sources<'_>,
        offered: &FirstOffered,
        now: i64,
    ) -> Vec<BTreeMap<String, HoldReason>> {
        let now = self.counted_to(now);
        let issues = self.boot.read_tracker(graph, sources.tracker);
        let mut by_rule = vec![BTreeMap::new(); 4];
        self.nvidia
            .nominate(graph, sources.hardware, &mut by_rule[0], &mut Vec::new());
        self.boot
            .nominate(graph, issues.as_ref(), offered, now, &mut by_rule[1]);
        self.releases.nominate(graph, offered, now, &mut by_rule[2]);
        self.reports
            .read(
                graph,
                sources.reports,
                sources.hardware,
                now,
                &mut Vec::new(),
            )
            .nominate(graph, &mut by_rule[3]);
        by_rule
    }

    /// Why `package` would wait with one of `others`, which wait on their own
    /// account.
    pub(crate) fn follows(
        &self,
        graph: &Graph<'_>,
        others: &BTreeMap<String, HoldReason>,
        package: &str,
    ) -> Option<HoldReason> {
        let mut holds = others.clone();
        self.expand(graph, &mut holds, &Keeps::new(), Deciding::Rules);
        holds.remove(package)
    }
}

impl Default for Rules {
    fn default() -> Self {
        toml::from_str(BUILT_IN).expect("the built-in rules are valid")
    }
}

/// None when it does not exist.
fn read(path: &Path) -> Result<Option<String>, Error> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::RulesUnreadable {
            path: path.to_owned(),
            source,
        }),
    }
}

fn parse(path: &Path, text: &str) -> Result<toml::Table, Error> {
    text.parse().map_err(|error: toml::de::Error| {
        let message = error.message().trim_end().to_owned();
        Error::RulesInvalid {
            path: path.to_owned(),
            why: match error.span() {
                Some(span) => {
                    let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
                    format!("line {line}: {message}")
                }
                None => message,
            },
        }
    })
}

struct WrongKey {
    path: Vec<String>,
    /// Where a person finds it in the file: `[boot] wait_days`, or the
    /// section alone when the rules have no such section.
    place: String,
    why: String,
    /// Whether the rules have no such key, rather than a value they refuse.
    unknown: bool,
}

/// The first key of `overrides` that the rules refuse on its own over
/// `defaults`: a whole table deserialized at once tells what is wrong but
/// not where.
fn wrong_key(defaults: &toml::Table, overrides: &toml::Table) -> Option<WrongKey> {
    let mut keys = Vec::new();
    leaves(overrides, &mut Vec::new(), &mut keys);
    keys.into_iter().find_map(|(path, value)| {
        let mut table = defaults.clone();
        merge(&mut table, single(&path, value));
        let error = Rules::deserialize(table).err()?;
        let why = error.message().to_owned();
        let section = unknown_section(defaults, &path);
        let unknown = section.is_some() || why.starts_with("unknown field");
        let (key, sections) = path.split_last()?;
        let place = match section {
            Some(section) => format!("[{section}]"),
            None if value.is_table() => format!("[{}]", path.join(".")),
            None if sections.is_empty() => (*key).to_owned(),
            None => format!("[{}] {key}", sections.join(".")),
        };
        Some(WrongKey {
            path: path.iter().map(ToString::to_string).collect(),
            place,
            why,
            unknown,
        })
    })
}

fn remove(table: &mut toml::Table, path: &[String]) {
    match path {
        [] => {}
        [key] => {
            table.remove(key);
        }
        [section, rest @ ..] => {
            if let Some(toml::Value::Table(inner)) = table.get_mut(section) {
                remove(inner, rest);
            }
        }
    }
}

/// The first table on the way to the key at `path` that `defaults` lacks,
/// such as `bootx`: every section the rules know is in the defaults.
fn unknown_section(defaults: &toml::Table, path: &[&str]) -> Option<String> {
    let (_, sections) = path.split_last()?;
    let mut table = defaults;
    for (depth, section) in sections.iter().enumerate() {
        match table.get(*section) {
            Some(toml::Value::Table(inner)) => table = inner,
            _ => return Some(sections[..=depth].join(".")),
        }
    }
    None
}

/// Each key of `table` that holds a value, or an empty table, by its path.
fn leaves<'t>(
    table: &'t toml::Table,
    path: &mut Vec<&'t str>,
    found: &mut Vec<(Vec<&'t str>, &'t toml::Value)>,
) {
    for (key, value) in table {
        path.push(key);
        match value {
            toml::Value::Table(inner) if !inner.is_empty() => leaves(inner, path, found),
            value => found.push((path.clone(), value)),
        }
        path.pop();
    }
}

/// A table holding `value` alone, at `path`.
fn single(path: &[&str], value: &toml::Value) -> toml::Table {
    path.iter()
        .rev()
        .fold(None, |inner: Option<toml::Table>, key| {
            let value = inner.map_or_else(|| value.clone(), toml::Value::Table);
            Some(toml::Table::from_iter([((*key).to_owned(), value)]))
        })
        .unwrap_or_default()
}

/// Puts each key of `overrides` in `table`, merging a table into a table
/// key by key and replacing anything else whole.
fn merge(table: &mut toml::Table, overrides: toml::Table) {
    for (key, value) in overrides {
        match (table.get_mut(&key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(value)) => {
                merge(existing, value);
            }
            (_, value) => {
                table.insert(key, value);
            }
        }
    }
}

/// In seconds.
fn days(count: u32) -> i64 {
    i64::from(count) * 86_400
}

/// A version's pkgver and pkgrel, its epoch left out: `26.3.3` and `1` of
/// `3:26.3.3-1`.
fn pkgver(version: &str) -> (&str, Option<&str>) {
    let version = version
        .split_once(':')
        .map_or(version, |(_, version)| version);
    match version.rsplit_once('-') {
        Some((pkgver, pkgrel)) => (pkgver, Some(pkgrel)),
        None => (version, None),
    }
}

#[cfg(test)]
mod tests {
    use super::{BUILT_IN, Rules};
    use crate::Error;
    use std::fs;
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    fn rules_from(overrides: Option<&str>) -> Result<Rules, Error> {
        layered(BUILT_IN, overrides)
    }

    fn layered(defaults: &str, overrides: Option<&str>) -> Result<Rules, Error> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saferupdate.conf");
        if let Some(text) = overrides {
            fs::write(&path, text).unwrap();
        }
        Rules::layered(defaults, &path)
    }

    fn rejected_why(result: Result<Rules, Error>) -> String {
        match result {
            Err(Error::RulesInvalid { why, .. }) => why,
            other => panic!("the rules should be rejected, but loading gave {other:?}"),
        }
    }

    fn rejected_path(result: Result<Rules, Error>) -> String {
        match result {
            Err(Error::RulesInvalid { path, .. }) => {
                path.file_name().unwrap().to_string_lossy().into_owned()
            }
            other => panic!("the rules should be rejected, but loading gave {other:?}"),
        }
    }

    #[test]
    fn without_a_file_the_shipped_rules_stand() {
        assert_eq!(rules_from(None).unwrap(), Rules::default());
    }

    #[test]
    fn an_override_replaces_only_the_keys_it_sets() {
        let rules = rules_from(Some(
            "[boot]\nwait_days = 21\n[releases.packages]\nfirefox = { series = 1 }\n",
        ))
        .unwrap();

        assert_eq!(rules.boot.wait_days, 21);
        assert_eq!(rules.boot.packages, ["nvidia-utils"]);
        let watched = &rules.releases.packages;
        assert!(watched.contains_key("firefox"));
        assert!(watched.contains_key("qt6-base"));
        assert!(rules.releases.holds_everything("glibc"));
    }

    #[test]
    fn an_override_replaces_a_list_whole() {
        let rules = rules_from(Some("[releases]\ngroups = [\"gnome\"]\n")).unwrap();

        assert!(rules.releases.is_release_group("gnome"));
        assert!(!rules.releases.is_release_group("kf6"));
    }

    #[test]
    fn a_setting_the_rules_do_not_know_is_ignored_and_named() {
        let rules = rules_from(Some(
            "[boot]\nwait_dayz = 21\nwait_days = 30\n[boot.tracker]\n\
                 clearing_phrases = [\"works\"]\n[kernels]\nwait = 1\nnever = 2\n[empty]\n",
        ))
        .unwrap();

        assert_eq!(
            rules.unrecognized,
            [
                "[boot.tracker] clearing_phrases",
                "[boot] wait_dayz",
                "[empty]",
                "[kernels]",
            ]
        );
        let known = rules_from(Some("[boot]\nwait_days = 30\n")).unwrap();
        assert_eq!(rules.boot, known.boot, "the settings beside it still count");
    }

    #[test]
    fn a_wait_ends_as_its_day_begins_where_the_machine_is() {
        let west = jiff::tz::TimeZone::fixed(jiff::tz::offset(-8));
        let days = Rules::default().counting_days_in(west);
        let seconds = |moment: &str| moment.parse::<jiff::Timestamp>().unwrap().as_second();

        let end = seconds("2027-01-04T07:59:59Z");
        assert_eq!(days.counted_to(seconds("2027-01-03T08:00:00Z")), end);
        assert_eq!(days.counted_to(seconds("2027-01-04T07:00:00Z")), end);
        assert_eq!(Rules::default().counted_to(5), 5);
    }

    #[test]
    fn what_is_rejected_names_the_key_or_the_line() {
        let wrong = rules_from(Some("[boot]\nwait_dayz = 21\nwait_days = -1\n"));
        let broken = rules_from(Some("[boot]\nwait_days 21\n"));
        let twice = rules_from(Some("[boot]\nwait_days = 21\nwait_days = 30\n"));

        let wrong = rejected_why(wrong);
        assert!(wrong.starts_with("[boot] wait_days: "), "{wrong}");
        let broken = rejected_why(broken);
        assert!(broken.starts_with("line 2: "), "{broken}");
        let twice = rejected_why(twice);
        assert!(twice.starts_with("line 3: "), "{twice}");
    }

    #[test]
    fn a_value_of_the_wrong_kind_is_rejected() {
        assert_eq!(
            rejected_path(rules_from(Some("[boot]\nwait_days = \"two weeks\"\n"))),
            "saferupdate.conf"
        );
        assert_eq!(
            rejected_path(rules_from(Some("[boot]\nwait_days = -1\n"))),
            "saferupdate.conf"
        );
        assert_eq!(
            rejected_path(rules_from(Some(
                "[releases.packages]\nmesa = { series = 0 }\n"
            ))),
            "saferupdate.conf"
        );
        assert_eq!(
            rejected_path(rules_from(Some(
                "[releases.packages]\nmesa = { series = 2, holds = \"some\" }\n"
            ))),
            "saferupdate.conf"
        );
    }

    #[test]
    fn a_value_its_type_allows_but_the_rules_cannot_use_is_rejected() {
        for overrides in [
            "[boot.tracker]\nphrases = [\"boot\", \"\"]\n",
            "[boot.tracker]\nexcluded_phrases = [\" \"]\n",
            "[boot.tracker]\nphrases = [\"boot \"]\n",
            "[boot.tracker]\nrepository = \"linux-cachyos\"\n",
            "[boot.tracker]\nfresh_minutes = 1441\n",
            "[boot.tracker]\nrepository = \"CachyOS/linux cachyos\"\n",
            "[boot.archive]\nurl = \"http://archive.cachyos.org/archive/\"\n",
            "[boot.archive]\nurl = \"https:///archive/\"\n",
            "[releases]\ngroups = [\"*\"]\n",
            "[releases]\ngroups = [\"kde*apps\"]\n",
        ] {
            assert_eq!(
                rejected_path(rules_from(Some(overrides))),
                "saferupdate.conf",
                "{overrides}"
            );
        }
    }

    #[test]
    fn a_directory_address_gets_its_trailing_slash() {
        let rules = rules_from(Some(
            "[boot.archive]\nurl = \"https://archive.example/archive\"\n\
             [flaws]\nrecords = \"https://example.org/cve\"\n",
        ))
        .unwrap();

        assert_eq!(rules.archive_url(), "https://archive.example/archive/");
        assert_eq!(&*rules.flaw_lists().records, "https://example.org/cve/");
    }

    #[test]
    fn phrases_are_matched_in_any_case() {
        let rules = rules_from(Some("[boot.tracker]\nphrases = [\"Black Screen\"]\n")).unwrap();

        assert_eq!(&*rules.boot.tracker.phrases[0], "black screen");
    }

    #[test]
    fn broken_toml_is_rejected() {
        assert_eq!(
            rejected_path(rules_from(Some("[boot\n"))),
            "saferupdate.conf"
        );
    }

    #[test]
    fn defaults_missing_a_rule_are_rejected_there() {
        let defaults = BUILT_IN.replace("build_wait_days = 1\n", "");

        assert_eq!(rejected_path(layered(&defaults, None)), "rules.toml");
    }

    #[test]
    fn a_keyring_that_is_no_package_name_is_rejected() {
        let overrides = "[install]\nkeyrings = [\"archlinux-keyring\", \"Bad Keyring\"]\n";

        assert_eq!(
            rejected_path(rules_from(Some(overrides))),
            "saferupdate.conf"
        );
        let rules = rules_from(Some("[install]\nkeyrings = [\"my-keyring\"]\n")).unwrap();
        assert!(rules.is_keyring("my-keyring"));
        assert!(!rules.is_keyring("archlinux-keyring"));
        assert!(!Rules::default().is_keyring("gnome-keyring"));
    }

    #[test]
    fn gateiron_s_list_ships_with_its_packages_and_its_release_key() {
        let rules = Rules::default();

        let listed: Vec<&str> = rules.gateiron_packages().map(|(name, _)| name).collect();
        assert_eq!(listed, ["saferupdate", "logout-screen-plus"]);
        assert_eq!(
            fingerprint(rules.gateiron_keys()),
            "a4af4b183171151dcacecd64abad5de9e09e9d42"
        );
    }

    /// The fingerprint of the first key in `packets`, as RFC 4880 defines
    /// a version 4 key's: the SHA-1 of its public-key packet's body, behind
    /// 0x99 and the body's length in two bytes.
    fn fingerprint(packets: &[u8]) -> String {
        let (length, start) = match packets {
            [0x98, length, ..] => (usize::from(*length), 2),
            [0x99, high, low, ..] => (usize::from(u16::from_be_bytes([*high, *low])), 3),
            _ => panic!("the keys do not start with a public-key packet"),
        };
        let mut hashed = vec![0x99];
        hashed.extend(u16::try_from(length).unwrap().to_be_bytes());
        hashed.extend(&packets[start..start + length]);
        let mut sha1sum = Command::new("sha1sum")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        sha1sum.stdin.take().unwrap().write_all(&hashed).unwrap();
        let output = sha1sum.wait_with_output().unwrap();
        String::from_utf8(output.stdout).unwrap()[..40].to_owned()
    }

    #[test]
    fn a_gateiron_package_must_come_from_a_latest_release_on_github() {
        let listed =
            |url: &str| format!("[gateiron]\npackages = [{{ name = \"lsp\", url = \"{url}\" }}]\n");
        for url in [
            "https://example.com/GateIron/lsp/releases/latest/download/lsp.pkg.tar.zst",
            "https://github.com/GateIron/lsp/releases/download/v1.0/lsp.pkg.tar.zst",
            "https://github.com/GateIron/lsp/releases/latest/download/",
            "https://github.com/GateIron/lsp/releases/latest/download/a/lsp.pkg.tar.zst",
            "http://github.com/GateIron/lsp/releases/latest/download/lsp.pkg.tar.zst",
        ] {
            assert_eq!(
                rejected_path(rules_from(Some(&listed(url)))),
                "saferupdate.conf",
                "{url}"
            );
        }
        let url = "https://github.com/GateIron/lsp/releases/latest/download/lsp.pkg.tar.zst";
        let rules = rules_from(Some(&listed(url))).unwrap();
        assert_eq!(
            rules.gateiron_packages().collect::<Vec<_>>(),
            [("lsp", url)]
        );
    }

    #[test]
    fn gateiron_s_keys_are_read_as_the_packets_they_armor() {
        // A public key packet's first bytes, without the rest of a key.
        let block = |body: &str| {
            format!(
                "-----BEGIN PGP PUBLIC KEY BLOCK-----\nComment: a test\n\n{body}\n=AAAA\n\
                 -----END PGP PUBLIC KEY BLOCK-----\n"
            )
        };
        let keys =
            |text: &str| rules_from(Some(&format!("[gateiron]\nkeys = \"\"\"\n{text}\"\"\"\n")));

        let rules = keys(&(block("mQABBA==") + &block("xgABBA=="))).unwrap();

        assert_eq!(rules.gateiron_keys(), [0x99, 0, 1, 4, 0xc6, 0, 1, 4]);
        // A private key, base64 that is not, and text that is no key block.
        for text in [block("lQABBA=="), block("mQABBA"), "mQABBA==\n".to_owned()] {
            assert_eq!(rejected_path(keys(&text)), "saferupdate.conf", "{text}");
        }
    }

    #[test]
    fn an_unreadable_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();

        let result = Rules::with_overrides(dir.path());

        assert!(matches!(result, Err(Error::RulesUnreadable { .. })));
    }
}
