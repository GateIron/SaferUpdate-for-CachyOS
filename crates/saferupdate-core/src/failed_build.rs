// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The builds of packages from the AUR that failed, and when each is worth
//! trying again.

use std::collections::BTreeMap;

use alpm::Depend;
use serde::{Deserialize, Serialize};

use crate::foreign::Found;
use crate::plan::{ForeignUpdate, HoldReason, Rebuild};
use crate::planner::{PackageManager, Pending};
use crate::sources::Maintainers;

/// A build that failed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedBuild {
    /// The version the AUR had.
    pub version: String,
    /// When that last changed in the AUR, in seconds since the Unix epoch.
    #[serde(default)]
    pub last_modified: i64,
    /// What it was built again for, or a program that needs it was, as
    /// [`Rebuild::cause`] gives it: empty when it was only for its new version.
    pub cause: String,
    /// What it was built against, as [`ForeignUpdate::against`] gives it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub against: BTreeMap<String, String>,
    /// When the update in which it last did started, in seconds since the Unix
    /// epoch.
    pub at: i64,
    /// How many days in a row it has been tried.
    pub times: u32,
}

/// How long before a failed build's day or week is up it is tried again:
/// early enough for that night's update when the one before ran by evening.
const AHEAD_OF_THE_DAY: i64 = 18 * 3_600;

/// Whether `at` is another day's try than `before`, which may have run late.
pub(crate) const fn is_another_day(before: i64, at: i64) -> bool {
    at.saturating_sub(before) >= AHEAD_OF_THE_DAY
}

impl FailedBuild {
    /// What to remember of the build of `update` for `rebuild` that failed in
    /// the update started `at`, when `before` is the last that did. Gives with
    /// it why the update waits now, if that was the same build.
    pub(crate) fn after(
        before: Option<&Self>,
        update: &ForeignUpdate,
        rebuild: Option<&Rebuild>,
        at: i64,
    ) -> (Self, Option<HoldReason>) {
        let mut failed = Self {
            version: update.version.clone(),
            last_modified: update.last_modified,
            cause: rebuild.map(Rebuild::cause).unwrap_or_default(),
            against: update.against.clone(),
            at,
            times: 1,
        };
        let Some(before) =
            before.filter(|before| before.is_of(update) && before.cause == failed.cause)
        else {
            return (failed, None);
        };
        failed.times = before.times_by(at);
        let reason = failed.reason(rebuild, at);
        (failed, Some(reason))
    }

    /// When it is tried again, as of `now`: the next night, as what it could
    /// not download may be there by then, and after that each week.
    fn again(&self, now: i64) -> i64 {
        let days = if self.times < 2 { 1 } else { 7 };
        self.at
            .min(now)
            .saturating_add(days * 86_400 - AHEAD_OF_THE_DAY)
    }

    /// Its `times` once it has failed again `at`: a person's own update the
    /// day after a night's does not bring the week on.
    fn times_by(&self, at: i64) -> u32 {
        let another_day = is_another_day(self.at, at);
        self.times.saturating_add(u32::from(another_day)).max(1)
    }

    /// Whether it was a build of what the AUR has for `update`.
    fn is_of(&self, update: &ForeignUpdate) -> bool {
        self.version == update.version && self.last_modified == update.last_modified
    }

    /// Whether what it was built against has a version since that may cure it.
    fn may_be_cured(&self, update: &ForeignUpdate) -> bool {
        self.against.iter().any(|(name, version)| {
            let now = update.against.get(name);
            now.is_some_and(|now| now != version)
        })
    }

    fn reason(&self, rebuild: Option<&Rebuild>, now: i64) -> HoldReason {
        let again = self.again(now);
        rebuild.map_or(HoldReason::UpdateBuildFailed { again }, |rebuild| {
            rebuild.failed(again)
        })
    }

    /// Why `update`, one of the `updates`, is not built `now`, if it would be
    /// the same build again.
    fn holds(
        &self,
        update: &ForeignUpdate,
        updates: &[ForeignUpdate],
        now: i64,
    ) -> Option<HoldReason> {
        if !self.is_of(update) || self.may_be_cured(update) || now >= self.again(now) {
            return None;
        }
        let is_same = |rebuild: &&Rebuild| rebuild.cause() == self.cause;
        let rebuild = match &update.rebuild {
            Some(rebuild) => Some(Some(rebuild).filter(is_same)?),
            None if self.cause.is_empty() => {
                let mut again = updates.iter().filter(|other| other.rebuild.is_some());
                if again.any(|other| needs(other, update)) {
                    return None;
                }
                None
            }
            None => {
                let mut rebuilds = updates.iter().filter_map(|other| other.rebuild.as_ref());
                Some(rebuilds.find(is_same)?)
            }
        };
        Some(self.reason(rebuild, now))
    }
}

fn needs(program: &ForeignUpdate, update: &ForeignUpdate) -> bool {
    program.base == update.base
        || program
            .needs()
            .any(|need| update.answers(&Depend::new(need.as_str())))
}

/// Has each update `found` wait whose build failed, as the `maintainers` record
/// has it, with what the same build makes, until it is worth trying again:
/// once the AUR or a package it is built against has changed, or else for a
/// while.
pub(crate) fn hold(
    found: &mut Found,
    pending: &Pending,
    manager: &impl PackageManager,
    maintainers: &Maintainers,
    now: i64,
) {
    let versions = Versions::new(&found.updates, pending, manager);
    let against: Vec<_> = found
        .updates
        .iter()
        .map(|update| versions.against(update))
        .collect();
    for (update, against) in found.updates.iter_mut().zip(against) {
        update.against = against;
    }
    let failing: Vec<(String, HoldReason)> = found
        .updates
        .iter()
        .filter_map(|update| {
            let failed = maintainers.packages.get(&update.name)?.failed.as_ref()?;
            let reason = failed.holds(update, &found.updates, now)?;
            Some((update.base.clone(), reason))
        })
        .collect();
    for (base, reason) in &failing {
        for update in found.updates.iter().filter(|update| update.base == *base) {
            let barred = found.barred.entry(update.name.clone());
            barred.or_insert_with(|| reason.clone());
        }
    }
    if !failing.is_empty() {
        hold_needed(found);
    }
}

/// Has each package new to the machine wait that only what failed needs: it
/// would be built, or installed, for nothing.
fn hold_needed(found: &mut Found) {
    while let Some((name, reason)) = needed_for_nothing(found) {
        found.barred.insert(name, reason);
    }
}

fn needed_for_nothing(found: &Found) -> Option<(String, HoldReason)> {
    let goes_unbuilt = |update: &ForeignUpdate| {
        matches!(
            found.barred.get(&update.name),
            Some(
                HoldReason::BuildFailed { .. }
                    | HoldReason::UpdateBuildFailed { .. }
                    | HoldReason::NeededByHeld { .. }
            )
        )
    };
    let mut new = found
        .updates
        .iter()
        .filter(|update| update.installed().is_none() && !found.barred.contains_key(&update.name));
    new.find_map(|new| {
        let mut needing = found.updates.iter().filter(|other| {
            let mut needs = other.needs().map(|need| Depend::new(need.as_str()));
            needs.any(|need| new.goes_by(need.name()))
        });
        let first = needing.next()?;
        let reason = HoldReason::NeededByHeld {
            waits_for: first.name.clone(),
            dependency: new.name.clone(),
        };
        (goes_unbuilt(first) && needing.all(goes_unbuilt)).then(|| (new.name.clone(), reason))
    })
}

/// The versions of what a build may be against.
struct Versions<'p, M> {
    manager: &'p M,
    pending: &'p Pending,
    /// The package installed for each name one goes by, and its version.
    installed: BTreeMap<String, (String, String)>,
    /// The packages from the AUR that are new to the machine.
    new: Vec<&'p ForeignUpdate>,
}

impl<'p, M: PackageManager> Versions<'p, M> {
    fn new(updates: &'p [ForeignUpdate], pending: &'p Pending, manager: &'p M) -> Self {
        let kept = pending.kept.iter().map(|kept| (&kept.name, &kept.build));
        let replaced = pending
            .offers
            .iter()
            .filter_map(|offer| Some((&offer.package.name, offer.installed.as_ref()?)));
        let builds: Vec<_> = kept.chain(replaced).collect();
        let mut installed = BTreeMap::new();
        for (name, build) in &builds {
            let package = ((*name).clone(), pkgver(&build.version).to_owned());
            for provide in &build.provides {
                let provided = Depend::new(provide.as_str()).name().to_owned();
                installed.insert(provided, package.clone());
            }
        }
        installed.extend(builds.iter().map(|(name, build)| {
            let package = ((*name).clone(), pkgver(&build.version).to_owned());
            ((*name).clone(), package)
        }));
        let new = updates
            .iter()
            .filter(|update| update.installed().is_none())
            .collect();
        Self {
            manager,
            pending,
            installed,
            new,
        }
    }

    /// See [`ForeignUpdate::against`].
    fn against(&self, update: &ForeignUpdate) -> BTreeMap<String, String> {
        let needed = update.needs().filter_map(|need| {
            let need = Depend::new(need.as_str());
            let name = need.name();
            if let Some(installed) = self.installed.get(name) {
                return Some(installed.clone());
            }
            if let Some(new) = self.new.iter().find(|new| new.goes_by(name)) {
                let build = format!("{} {}", new.version, new.last_modified);
                return Some((new.name.clone(), build));
            }
            let (version, _) = self.manager.relations(name)?;
            Some((name.to_owned(), pkgver(&version).to_owned()))
        });
        let built_for = update
            .rebuilds()
            .filter_map(Rebuild::built_for)
            .filter_map(|name| {
                let mut offers = self.pending.offers.iter();
                let offer = offers.find(|offer| offer.package.name == name)?;
                Some((name.to_owned(), pkgver(&offer.package.version).to_owned()))
            });
        needed.chain(built_for).collect()
    }
}

/// `version` without its pkgrel: a package only built again is seldom a cure,
/// and there is one most nights among what a large program needs.
fn pkgver(version: &str) -> &str {
    version
        .rsplit_once('-')
        .map_or(version, |(pkgver, _)| pkgver)
}

#[cfg(test)]
mod tests {
    use super::FailedBuild;

    #[test]
    fn a_build_that_fails_twice_in_a_day_is_still_tried_the_next_night() {
        const HOUR: i64 = 3_600;
        let fails = |before: &FailedBuild, at| FailedBuild {
            at,
            times: before.times_by(at),
            ..before.clone()
        };
        let night = FailedBuild {
            version: "1-1".to_owned(),
            cause: "linux 2-1".to_owned(),
            at: 0,
            times: 1,
            ..FailedBuild::default()
        };

        let noon = fails(&night, 9 * HOUR);
        assert!(noon.again(noon.at) <= 24 * HOUR);

        let next_night = fails(&noon, 27 * HOUR + 1);
        assert!(next_night.again(next_night.at) > 6 * 24 * HOUR);
    }
}
