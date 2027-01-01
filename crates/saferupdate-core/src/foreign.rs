// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The updates from the AUR to installed packages that no repository has: a
//! newer version there, or a build again. A package is built again when a
//! library that installs drops the soname it needs, when a library it links is
//! gone already, when it installs into a directory of a language's version
//! no longer installed, when it has modules for a kernel that is replaced, or
//! when it had them for one replaced before.
//! What is gone already is found afresh at every check,
//! so a rebuild that failed or was cancelled is tried again. What they need
//! that no repository has comes from the AUR too, and in turn what that needs.
//!
//! A package whose maintainers changed since the version installed, that no
//! one maintains, or that is new to the machine waits the rules' days, unless
//! a person installs it sooner.

use crate::language::{self, LANGUAGES, Language};
use crate::learned::Learned;
use crate::modules::{Kernels, lacking, served};
use crate::plan::{
    Built, DroppedSoname, ForeignChange, ForeignUpdate, HoldReason, Need, Origin, PendingUpgrade,
    Rebuild,
};
use crate::planner::{Kept, Local, Offer, PackageManager, Pending};
use crate::rules::Rules;
use crate::sources::{Aur, AurPackage, Maintainers, Seen, Unavailable, Upkeep, Waiting};
use alpm::{Dep, Depend, Version, vercmp};
use alpm_utils::depends::{satisfies_dep, satisfies_provide};
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet};

/// A soname a library's installed build provides and its new build does
/// not.
struct Dropped<'o> {
    library: &'o Offer,
    /// As the build provides it: `libicuuc.so=76-64`.
    soname: String,
    /// As a program names it: `libicuuc.so.76`.
    file: String,
}

/// How long a package from the AUR waits after it changes hands, or as new to
/// the machine, and how long after that each new build of it waits too.
struct Trust {
    /// The moment waits are counted to, in seconds since the Unix epoch.
    now: i64,
    /// In seconds.
    wait: i64,
    /// In seconds.
    probation: i64,
}

impl Trust {
    fn new(rules: &Rules, now: i64) -> Self {
        Self {
            now,
            wait: i64::from(rules.aur_wait_days()) * 86_400,
            probation: i64::from(rules.aur_probation_days()) * 86_400,
        }
    }

    /// When the AUR's `answer`, waiting `since`, may install: once it has
    /// waited, and its build has too, or one pushed partway through the wait
    /// would install with the wait that came before it.
    fn qualifies(&self, since: i64, answer: &AurPackage) -> i64 {
        since.max(answer.last_modified).saturating_add(self.wait)
    }

    fn on_probation(&self, since: i64) -> bool {
        self.now < since.saturating_add(self.probation)
    }

    /// Whether who maintains the AUR's `answer` has alone made every change to
    /// it for as long as probation lasts. Which of several accounts pushed
    /// cannot be told, nor since when each may.
    fn is_long_kept(&self, answer: &AurPackage, aur: &mut dyn Aur) -> bool {
        answer.comaintainers.is_empty()
            && self
                .upkeep(answer, aur)
                .alone_since
                .is_some_and(|since| !self.on_probation(since))
    }

    fn upkeep(&self, answer: &AurPackage, aur: &mut dyn Aur) -> Upkeep {
        aur.upkeep(answer, self.now.saturating_sub(self.probation))
    }

    /// Why the AUR's `answer`, which waits for `reason` until `qualifies`,
    /// waits now, if it does: until then, and after while it is flagged.
    fn waits(&self, reason: HoldReason, qualifies: i64, answer: &AurPackage) -> Option<HoldReason> {
        if self.now < qualifies {
            return Some(reason);
        }
        answer
            .out_of_date
            .map(|since| HoldReason::Flagged { since })
    }
}

#[derive(Default)]
pub(crate) struct Found {
    pub updates: Vec<ForeignUpdate>,
    /// The updates that wait before anything is planned, by name, and why:
    /// for a builder, until they can be trusted, or as pacman ignores them.
    pub barred: BTreeMap<String, HoldReason>,
    /// The libraries, languages and kernels that wait, unless a person picks
    /// them, for a foreign package that is not built again for them now, by
    /// name, and why.
    pub held: BTreeMap<String, HoldReason>,
    /// Those of them that one of GateIron's packages would not run without,
    /// which wait even when they fix a flaw under attack.
    pub held_for_gateiron: BTreeSet<String>,
    pub dropped: BTreeSet<DroppedSoname>,
    pub warnings: Vec<String>,
    /// What to warn of a library, by name, should it install all the same as
    /// a package waits for one that nobody can build again.
    pub left: Vec<(String, String)>,
    /// The installed packages that no repository has and the AUR, which was
    /// read, does not have either.
    pub delisted: BTreeSet<String>,
}

/// The updates to the foreign packages `pending` keeps, with the packages new
/// to the machine they need from the AUR. Brings the maintainers `local`
/// records up to date with what the AUR says of each: a package not seen
/// before, or since installed in another version, is seen afresh.
pub(crate) fn updates(
    pending: &Pending,
    manager: &impl PackageManager,
    rules: &Rules,
    aur: &mut dyn Aur,
    local: &mut Local,
    now: i64,
) -> Found {
    let trust = Trust::new(rules, now);
    let foreign = from_the_aur(pending, rules);
    if foreign.is_empty() {
        return Found::default();
    }
    let mut found = Found::default();
    let checks = Checks::new(pending, manager);
    let rebuilds: Vec<(&Kept, Rebuilds)> = foreign
        .iter()
        .map(|kept| (*kept, checks.rebuilds(kept)))
        .collect();
    let names: Vec<String> = foreign.iter().map(|kept| kept.name.clone()).collect();
    let answers = match aur.info(&names) {
        Ok(answers) => answers,
        Err(unavailable) => return unread(&rebuilds, &unavailable),
    };
    local
        .maintainers
        .packages
        .retain(|name, _| names.contains(name));
    if local.maintainers.lost {
        found.warnings.push(
            "the record of who maintains each package from the AUR could not be read, so each \
             waits as after a change of hands: the system journal says why"
                .to_owned(),
        );
    }
    for (kept, rebuilds) in rebuilds {
        let Rebuilds {
            causes,
            kernels,
            missing,
        } = rebuilds;
        let Some(answer) = answers.iter().find(|answer| answer.name == kept.name) else {
            let undeclared = undeclared(causes);
            for cause in &undeclared {
                if let Rebuild::Dropped {
                    library, soname, ..
                } = cause
                {
                    let warning = format!(
                        "{} needs {soname}, which the new {library} no longer provides, and the \
                         AUR does not have it to build again: build it again by hand after the \
                         update",
                        kept.name
                    );
                    found.left.push((library.clone(), warning));
                }
            }
            found.hold_for(&undeclared, kept);
            found.hold_for(&kernels, kept);
            found.delisted.insert(kept.name.clone());
            continue;
        };
        let declared = causes.iter().filter_map(|r| r.declared_by(&kept.name));
        found.dropped.extend(declared);
        if !builds_safely(answer, &mut found.warnings) {
            found.hold_for(&causes, kept);
            found.hold_for(&kernels, kept);
            continue;
        }
        let seen = local.maintainers.packages.get(&kept.name);
        let mut causes = causes
            .into_iter()
            .filter(|rebuild| untried(kept, rebuild, seen, &mut found.warnings))
            .collect::<Vec<_>>()
            .into_iter();
        // One build answers for one kernel, with all else as it is once that
        // has installed: any other kernel it has modules for waits its turn.
        let mut kernels = kernels.into_iter();
        let order = vercmp(answer.version.as_str(), kept.build.version.as_str());
        let missing = missing.filter(|_| order != Ordering::Less);
        // What a kernel lacks already comes last, as nothing waits for it.
        let rebuild = causes.next().or_else(|| kernels.next()).or(missing);
        found.hold_for(kernels.as_slice(), kept);
        let updates = order == Ordering::Greater || rebuild.is_some();
        let vetting = vetting(kept, answer, &mut local.maintainers, &trust, updates, aur)
            .filter(|reason| !local.approves(&kept.name, &answer.version, reason));
        if updates {
            let failed = rebuild.as_ref().and_then(|rebuild| {
                failed(
                    &local.maintainers.packages[&kept.name],
                    answer,
                    rebuild,
                    &trust,
                )
            });
            if let Some(reason) = local.unbuildable.clone().or(vetting).or(failed) {
                found.barred.insert(kept.name.clone(), reason);
            }
            let from = kept.build.version.clone();
            let change = ForeignChange::Upgrade { from };
            found.updates.push(ForeignUpdate {
                also_for: causes.collect(),
                ..update(rules, answer, change, rebuild)
            });
        }
    }
    found.bar_failed_needs(&local.maintainers, &trust);
    found.bar_failing_bases();
    // Each package vetted is now recorded as waiting from now, so that the
    // record written after this plan is whole again.
    local.maintainers.lost = false;
    add_new_dependencies(&mut found, pending, manager, rules, aur, local, &trust);
    found
}

/// Those of `causes` that the package does not declare: what it declares,
/// libalpm refuses to drop, unless the package makes way.
fn undeclared(mut causes: Vec<Rebuild>) -> Vec<Rebuild> {
    causes.retain(|cause| !matches!(cause, Rebuild::Dropped { declared: true, .. }));
    causes
}

/// Ties each library to the next release of GateIron's packages that link what
/// it drops, or has it wait until there is one that does not. Temporary, with
/// the rules' `[gateiron]`.
pub(crate) fn tie_releases(
    found: &mut Found,
    pending: &Pending,
    manager: &impl PackageManager,
    rules: &Rules,
    learned: &Learned,
) {
    let dropped = dropped(&pending.offers);
    let kept = pending.kept.iter();
    for kept in kept.filter(|kept| kept.foreign && rules.is_gateiron(&kept.name)) {
        let causes = broken(kept, &dropped, manager);
        let mut updates = found.updates.iter_mut();
        let release = updates.find(|update| update.name == kept.name);
        let (cured, kept_back): (Vec<_>, Vec<_>) = causes.into_iter().partition(|cause| {
            let release = release.as_deref();
            release.is_some_and(|release| !needs_old(release, cause, &pending.offers, learned))
        });
        let declared = cured.iter().filter_map(|r| r.declared_by(&kept.name));
        found.dropped.extend(declared);
        if let Some(release) = release {
            let mut cured = cured.into_iter();
            release.rebuild = cured.next();
            release.also_for = cured.collect();
        }
        // One it declares too: libalpm does not refuse to drop what another
        // package is built again for.
        found.hold_for(&kept_back, kept);
        let libraries = kept_back.iter().filter_map(Rebuild::built_for);
        found.held_for_gateiron.extend(libraries.map(str::to_owned));
    }
}

/// Whether `release` says, or was `learned`, to need the installed build of
/// the library that `cause` is for and not the one among `offers`.
fn needs_old(
    release: &ForeignUpdate,
    cause: &Rebuild,
    offers: &[Offer],
    learned: &Learned,
) -> bool {
    let mut offers = offers.iter();
    let library = offers.find(|offer| Some(&*offer.package.name) == cause.built_for());
    let Some((library, installed)) = library.and_then(|o| Some((o, o.installed.as_ref()?))) else {
        return false;
    };
    let answers = |need: &Depend, version: &str, provides: &[String]| {
        satisfies_dep(need, &*library.package.name, Version::new(version))
            || provides
                .iter()
                .any(|provide| satisfies_provide(need, Depend::new(provide.as_str())))
    };
    let learned = learned.of(&release.name, &release.version);
    let learned = learned.filter(|need| need.any_of.is_empty());
    let needs = release.depends.iter();
    needs
        .chain(learned.map(|need| &need.dependency))
        .map(|need| Depend::new(need.as_str()))
        .any(|need| {
            answers(&need, &installed.version, &installed.provides)
                && !answers(&need, &library.package.version, &library.relations.provides)
        })
}

impl Found {
    /// Has what `rebuilds` are for wait for `kept`, which is not built again
    /// now.
    fn hold_for(&mut self, rebuilds: &[Rebuild], kept: &Kept) {
        for (package, reason) in rebuilds.iter().filter_map(|r| r.held_for(&kept.name)) {
            self.held.entry(package.to_owned()).or_insert(reason);
        }
    }

    /// Has an update wait whose build failed for a program built again that
    /// needs it, for as long as the program is.
    fn bar_failed_needs(&mut self, maintainers: &Maintainers, trust: &Trust) {
        for update in self
            .updates
            .iter()
            .filter(|update| update.rebuild.is_none())
        {
            let seen = maintainers.packages.get(&update.name);
            let Some(failed) = seen.and_then(|seen| seen.failed.as_ref()) else {
                continue;
            };
            let mut rebuilds = self
                .updates
                .iter()
                .filter_map(|other| other.rebuild.as_ref());
            let again = failed.again(trust.now);
            if let Some(rebuild) = rebuilds.find(|rebuild| rebuild.cause() == failed.cause)
                && failed.version == update.version
                && trust.now < again
            {
                let barred = self.barred.entry(update.name.clone());
                barred.or_insert_with(|| rebuild.failed(again));
            }
        }
    }

    /// Has the updates built with one whose build failed wait as it does: the
    /// same build makes them all.
    fn bar_failing_bases(&mut self) {
        let failing: Vec<(String, HoldReason)> = self
            .updates
            .iter()
            .filter_map(|update| {
                let reason = self.barred.get(&update.name)?;
                matches!(reason, HoldReason::BuildFailed { .. })
                    .then(|| (update.base.clone(), reason.clone()))
            })
            .collect();
        for (base, reason) in &failing {
            for update in self.updates.iter().filter(|update| update.base == *base) {
                let barred = self.barred.entry(update.name.clone());
                barred.or_insert_with(|| reason.clone());
            }
        }
    }
}

/// Whether `rebuild` may cure `kept`: not when the build installed, `seen`
/// before, was made for the same, which goes among the `warnings`.
fn untried(
    kept: &Kept,
    rebuild: &Rebuild,
    seen: Option<&Seen>,
    warnings: &mut Vec<String>,
) -> bool {
    let tried = seen.is_some_and(|seen| {
        seen.version == kept.build.version && seen.rebuilt.as_ref() == Some(&rebuild.cause())
    });
    if tried {
        warnings.push(format!(
            "{} was built again because {rebuild}, and that did not cure it: \
             build it by hand",
            kept.name
        ));
    }
    !tried
}

/// Why the AUR's `answer` is not built again for `rebuild` now, when the last
/// build of the same for the same, as `seen`, failed.
fn failed(
    seen: &Seen,
    answer: &AurPackage,
    rebuild: &Rebuild,
    trust: &Trust,
) -> Option<HoldReason> {
    let failed = seen.failed.as_ref()?;
    let again = failed.again(trust.now);
    let same = failed.version == answer.version && failed.cause == rebuild.cause();
    (same && trust.now < again).then(|| rebuild.failed(again))
}

/// The foreign packages `pending` keeps that update from the AUR: all but
/// GateIron's own, so that a package given one of their names in the AUR
/// cannot take them over.
fn from_the_aur<'p>(pending: &'p Pending, rules: &Rules) -> Vec<&'p Kept> {
    pending
        .kept
        .iter()
        .filter(|kept| kept.foreign && !rules.is_gateiron(&kept.name))
        .collect()
}

/// Whether `name` is a single path component: one a path joined with it
/// stays inside the directory.
pub(crate) fn is_component(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@._+:~-".contains(c))
}

/// What is found when the AUR cannot be read: a warning, and what waits
/// because a foreign package among `rebuilds` cannot be built again.
fn unread(rebuilds: &[(&Kept, Rebuilds)], unavailable: &Unavailable) -> Found {
    let mut found = Found::default();
    found.warnings.push(format!(
        "the AUR could not be read, so packages from it were not checked: {unavailable}: {}",
        unavailable.source
    ));
    for (
        kept,
        Rebuilds {
            causes, kernels, ..
        },
    ) in rebuilds
    {
        found.hold_for(causes, kept);
        found.hold_for(kernels, kept);
        let declared = causes.iter().filter_map(|r| r.declared_by(&kept.name));
        found.dropped.extend(declared);
    }
    found
}

/// Whether the AUR's `answer` can be built, adding to `warnings` when not.
/// A name or version that is not one path component would lead the build,
/// and what is kept of it, outside their directories.
fn builds_safely(answer: &AurPackage, warnings: &mut Vec<String>) -> bool {
    let safe = [&answer.name, &answer.package_base, &answer.version]
        .into_iter()
        .all(|part| is_component(part));
    if !safe {
        warnings.push(format!(
            "the AUR gives {} as {} {}, which cannot be built safely",
            answer.name, answer.package_base, answer.version
        ));
    }
    safe
}

fn update(
    rules: &Rules,
    answer: &AurPackage,
    change: ForeignChange,
    rebuild: Option<Rebuild>,
) -> ForeignUpdate {
    let built = if rules.is_prebuilt(&answer.name) || answer.make_depends.is_empty() {
        Built::Prebuilt
    } else {
        Built::Here
    };
    ForeignUpdate {
        name: answer.name.clone(),
        base: answer.package_base.clone(),
        version: answer.version.clone(),
        change,
        origin: Origin::Aur,
        built,
        depends: answer.depends.clone(),
        make_depends: answer
            .make_depends
            .iter()
            .chain(&answer.check_depends)
            .cloned()
            .collect(),
        provides: answer.provides.clone(),
        rebuild,
        also_for: Vec::new(),
        maintainer: answer.maintainer.clone(),
        comaintainers: answer.comaintainers.clone(),
        last_modified: answer.last_modified,
        out_of_date: answer.out_of_date,
        size: None,
        downloaded: false,
        file: None,
    }
}

/// The most packages new to the machine one plan takes from the AUR, and the
/// longest chain of them. Real packages need far fewer: more is likely a loop
/// in the AUR, or a package someone got wrong.
const MOST_NEW: usize = 50;
const DEEPEST: usize = 10;

/// Adds to `found` the packages new to the machine that its updates need from
/// the AUR, and in turn what those need. Each waits until it can be trusted,
/// unless `local` has a person's approval of it. What the AUR does not have is
/// left to the repositories, and waits as missing there; should the AUR not
/// answer at all, what needed it waits for the next check.
fn add_new_dependencies(
    found: &mut Found,
    pending: &Pending,
    manager: &impl PackageManager,
    rules: &Rules,
    aur: &mut dyn Aur,
    local: &mut Local,
    trust: &Trust,
) {
    let mut asked = BTreeSet::new();
    let mut added = 0;
    for _ in 0..DEEPEST {
        let unmet = unmet(&found.updates, pending, manager, &asked);
        if unmet.is_empty() {
            forget_unneeded(found, &mut local.maintainers);
            return;
        }
        asked.extend(unmet.keys().cloned());
        let candidates = match candidates(aur, &unmet) {
            Ok(candidates) => candidates,
            Err(unavailable) => {
                wait_for_unread(found, &unmet, &unavailable);
                return;
            }
        };
        for (name, needs) in &unmet {
            let Some((chosen, alternatives)) = choose(&candidates[name], needs) else {
                continue;
            };
            if found
                .updates
                .iter()
                .any(|update| update.name == chosen.name)
                || !builds_safely(chosen, &mut found.warnings)
            {
                continue;
            }
            if added == MOST_NEW {
                found.warnings.push(format!(
                    "the updates from the AUR need more than {MOST_NEW} packages new to this \
                     computer, so no more were looked for: {name} and what needs it wait"
                ));
                forget_unneeded(found, &mut local.maintainers);
                return;
            }
            added += 1;
            let need = needs[0].clone();
            let waiting = Waiting::of(chosen, local.maintainers.new.get(&chosen.name), trust.now);
            let qualifies = trust.qualifies(waiting.since, chosen);
            local.maintainers.new.insert(chosen.name.clone(), waiting);
            let reason = HoldReason::NewFromAur {
                need: need.clone(),
                alternatives,
                qualifies,
            };
            let waits = trust
                .waits(reason, qualifies, chosen)
                .filter(|reason| !local.approves(&chosen.name, &chosen.version, reason));
            if let Some(reason) = local.unbuildable.clone().or(waits) {
                found.barred.insert(chosen.name.clone(), reason);
            }
            let change = ForeignChange::Dependency(need);
            found.updates.push(update(rules, chosen, change, None));
        }
    }
    let left = unmet(&found.updates, pending, manager, &asked);
    if let Some(name) = left.keys().next() {
        found.warnings.push(format!(
            "the updates from the AUR need a chain of more than {DEEPEST} packages new to this \
             computer, so it was followed no further: {name} and what needs it wait"
        ));
    }
    forget_unneeded(found, &mut local.maintainers);
}

/// Forgets the waits of packages new to the machine that no update in
/// `found` needs any more. Not called when the AUR could not be read, so
/// that what was not asked keeps its wait.
fn forget_unneeded(found: &Found, maintainers: &mut Maintainers) {
    maintainers.new.retain(|name, _| {
        found.updates.iter().any(|update| {
            update.name == *name && matches!(update.change, ForeignChange::Dependency(_))
        })
    });
}

/// What the AUR has for each name `unmet` gives: the package of that name,
/// or else those that provide it.
fn candidates(
    aur: &mut dyn Aur,
    unmet: &BTreeMap<String, Vec<Need>>,
) -> Result<BTreeMap<String, Vec<AurPackage>>, Unavailable> {
    let names: Vec<String> = unmet.keys().cloned().collect();
    let answers = aur.info(&names)?;
    let mut candidates = BTreeMap::new();
    for name in names {
        let own: Vec<AurPackage> = answers
            .iter()
            .filter(|answer| answer.name == name)
            .cloned()
            .collect();
        let found = if own.is_empty() {
            aur.providers(&name)?
        } else {
            own
        };
        candidates.insert(name, found);
    }
    Ok(candidates)
}

/// The package among `candidates` that meets every one of `needs`, and the
/// others that would too. Of several, the one most voted for is taken, then
/// the most popular: by name alone, one registered to sort first would be
/// chosen, and install by itself once it has waited.
fn choose<'c>(
    candidates: &'c [AurPackage],
    needs: &[Need],
) -> Option<(&'c AurPackage, Vec<String>)> {
    let meets = |candidate: &AurPackage, need: &Need| {
        let dependency = Depend::new(need.dependency.as_str());
        satisfies_dep(
            &dependency,
            &candidate.name,
            alpm::Version::new(&*candidate.version),
        ) || candidate
            .provides
            .iter()
            .any(|provide| satisfies_provide(&dependency, Depend::new(provide.as_str())))
    };
    let mut fitting: Vec<&AurPackage> = candidates
        .iter()
        .filter(|candidate| needs.iter().all(|need| meets(candidate, need)))
        .collect();
    fitting.sort_by(|one, other| {
        other
            .num_votes
            .cmp(&one.num_votes)
            .then(other.popularity.total_cmp(&one.popularity))
            .then_with(|| one.name.cmp(&other.name))
    });
    let (chosen, others) = fitting.split_first()?;
    Some((
        chosen,
        others.iter().map(|other| other.name.clone()).collect(),
    ))
}

/// Holds what needs any of `unmet`, which the AUR could not be read for,
/// until the next check, and says why.
fn wait_for_unread(
    found: &mut Found,
    unmet: &BTreeMap<String, Vec<Need>>,
    unavailable: &Unavailable,
) {
    found.warnings.push(format!(
        "the AUR could not be read, so what updates from it need was not looked for there: \
         {unavailable}: {}",
        unavailable.source
    ));
    for need in unmet.values().flatten() {
        found
            .barred
            .entry(need.needed_by.clone())
            .or_insert_with(|| HoldReason::AurUnread {
                dependency: need.dependency.clone(),
            });
    }
}

/// What `updates` need that nothing installed or installing provides and
/// no repository has, and was not `asked` of the AUR before: by name, with
/// every update's need of it. One that pacman ignores never installs, so it
/// needs nothing.
fn unmet(
    updates: &[ForeignUpdate],
    pending: &Pending,
    manager: &impl PackageManager,
    asked: &BTreeSet<String>,
) -> BTreeMap<String, Vec<Need>> {
    let provided = |name: &str| {
        let provides = |own: &str, provides: &[String]| {
            own == name
                || provides
                    .iter()
                    .any(|provide| Depend::new(provide.as_str()).name() == name)
        };
        pending
            .kept
            .iter()
            .any(|kept| provides(&kept.name, &kept.build.provides))
            || pending
                .offers
                .iter()
                .any(|offer| provides(&offer.package.name, &offer.relations.provides))
            || updates.iter().any(|update| update.goes_by(name))
    };
    let mut unmet: BTreeMap<String, Vec<Need>> = BTreeMap::new();
    for update in updates
        .iter()
        .filter(|update| !manager.ignores(&update.name))
    {
        for dependency in update.needs() {
            let name = Depend::new(dependency.as_str()).name().to_owned();
            if asked.contains(&name) || provided(&name) {
                continue;
            }
            let satisfiers = manager.satisfiers(dependency);
            if satisfiers.exact.is_some() || !satisfiers.providers.is_empty() {
                continue;
            }
            unmet.entry(name).or_default().push(Need {
                dependency: dependency.clone(),
                needed_by: update.name.clone(),
            });
        }
    }
    unmet
}

/// Why a build of `kept` from the AUR waits, if it does: no one maintains it,
/// who does has changed or the record of who did was lost, those who maintain
/// it are on probation, or, once it has waited, it is flagged. What they did
/// before, which `aur` is asked only for one that `updates`, ends the probation
/// of a package only first seen lately, and no wait after a change of hands.
fn vetting(
    kept: &Kept,
    answer: &AurPackage,
    maintainers: &mut Maintainers,
    trust: &Trust,
    updates: bool,
    aur: &mut dyn Aur,
) -> Option<HoldReason> {
    let lost = maintainers.lost;
    let seen = maintainers
        .packages
        .entry(kept.name.clone())
        .or_insert_with(|| first_seen(answer, &kept.build.version, lost, trust.now));
    if seen.version != kept.build.version {
        let changes_hands = seen.probation.is_some() && changed(seen, answer, trust.now).is_some();
        *seen = Seen {
            probation: seen.probation,
            changed_hands: seen.changed_hands || changes_hands,
            ..Seen::of(answer, &kept.build.version)
        };
    }
    let waiting = Waiting::of(answer, seen.changed.as_ref(), trust.now);
    let qualifies = trust.qualifies(waiting.since, answer);
    if let Some(reason) = changed(seen, answer, qualifies) {
        seen.changed = Some(waiting);
        let mut reason = trust.waits(reason, qualifies, answer);
        if let Some(HoldReason::MaintainerChanged { active_since, .. }) = &mut reason
            && updates
        {
            *active_since = trust.upkeep(answer, aur).first;
        }
        return reason;
    }
    // Who had it for a while may have pushed under the name of who has it back.
    seen.changed_hands |= seen.changed.take().is_some();
    if let Some(lost) = seen.record_lost {
        let qualifies = trust.qualifies(lost.min(trust.now), answer);
        if let Some(reason) = trust.waits(HoldReason::RecordLost { qualifies }, qualifies, answer) {
            return Some(reason);
        }
    }
    // An account that took a package over could wait out the wait and only
    // then push what it came to push: until probation ends, each build
    // waits from when it was pushed, as the first did.
    let since = seen
        .probation
        .map(|since| since.min(trust.now))
        .filter(|&since| trust.on_probation(since))?;
    let changed_hands = seen.changed_hands;
    let qualifies = answer.last_modified.saturating_add(trust.wait);
    let reason = HoldReason::OnProbation {
        since,
        changed_hands,
        qualifies,
    };
    let reason = trust.waits(reason, qualifies, answer)?;
    if updates && !changed_hands && trust.is_long_kept(answer, aur) {
        seen.probation = None;
        return None;
    }
    Some(reason)
}

/// The record of a package not recorded before: on probation from `now`, and,
/// when the record was `lost`, waiting from now too. Nothing tells a package
/// first seen from one whose record was deleted, so each new build of it waits
/// from when it was pushed.
fn first_seen(answer: &AurPackage, version: &str, lost: bool, now: i64) -> Seen {
    Seen {
        probation: Some(now),
        record_lost: lost.then_some(now),
        ..Seen::of(answer, version)
    }
}

/// How who maintains the AUR's `answer` differs from who did as `seen`,
/// as a reason to wait until `qualifies`, if it does.
fn changed(seen: &Seen, answer: &AurPackage, qualifies: i64) -> Option<HoldReason> {
    let Some(now) = &answer.maintainer else {
        return Some(HoldReason::Orphaned { qualifies });
    };
    if seen.maintainer.as_ref() != Some(now) {
        return Some(HoldReason::MaintainerChanged {
            from: seen.maintainer.clone(),
            to: now.clone(),
            active_since: None,
            qualifies,
        });
    }
    let added: Vec<String> = answer
        .comaintainers
        .difference(&seen.comaintainers)
        .cloned()
        .collect();
    (!added.is_empty()).then_some(HoldReason::CoMaintainersAdded {
        names: added,
        qualifies,
    })
}

/// What an installed foreign package needs building again for.
struct Rebuilds {
    /// What is missing, or will be, whatever kernel runs: one build is for
    /// all of it.
    causes: Vec<Rebuild>,
    /// Each kernel that installs in place of one it has modules for.
    kernels: Vec<Rebuild>,
    /// A kernel installed that it had modules for, and has not for this build.
    missing: Option<Rebuild>,
}

/// What tells whether an installed foreign package needs building again,
/// read once for all of them.
struct Checks<'p, M> {
    manager: &'p M,
    dropped: Vec<Dropped<'p>>,
    /// The file names of every library installed, and of those installing.
    libraries: BTreeSet<String>,
    /// Each language's version installed, or installing, and the one installed
    /// now.
    languages: Vec<(&'static Language, String, Option<String>)>,
    kernels: Kernels,
    /// What installs in place of a kernel installed, by its release.
    replaced: BTreeMap<String, &'p PendingUpgrade>,
    /// The version of each kernel's package installed, or installing.
    versions: BTreeMap<String, String>,
}

impl<'p, M: PackageManager> Checks<'p, M> {
    fn new(pending: &'p Pending, manager: &'p M) -> Self {
        let mut libraries = manager.libraries();
        libraries.extend(
            pending
                .offers
                .iter()
                .flat_map(|offer| &offer.relations.provides)
                .filter_map(|provide| soname_file(provide)),
        );
        let version = |name: &str| {
            let offered = pending
                .offers
                .iter()
                .find(|offer| offer.package.name == name);
            offered
                .map(|offer| offer.package.version.clone())
                .or_else(|| {
                    let kept = pending.kept.iter().find(|kept| kept.name == name)?;
                    Some(kept.build.version.clone())
                })
        };
        let installed = |name: &str| {
            let mut offers = pending.offers.iter();
            let Some(offer) = offers.find(|offer| offer.package.name == name) else {
                return version(name);
            };
            Some(offer.installed.as_ref()?.version.clone())
        };
        let languages = LANGUAGES
            .iter()
            .filter_map(|language| {
                let to = language::series(&version(language.package)?)?;
                let now = installed(language.package).and_then(|now| language::series(&now));
                Some((language, to, now))
            })
            .collect();
        let kernels = manager.kernels();
        let replaced = kernels
            .iter()
            .filter_map(|(release, name)| {
                let mut offers = pending.offers.iter();
                let offer = offers.find(|offer| offer.package.name == *name)?;
                Some((release.clone(), &offer.package))
            })
            .collect();
        let versions = kernels
            .values()
            .filter_map(|name| Some((name.clone(), version(name)?)))
            .collect();
        Self {
            manager,
            dropped: dropped(&pending.offers),
            libraries,
            languages,
            kernels,
            replaced,
            versions,
        }
    }

    fn rebuilds(&self, kept: &Kept) -> Rebuilds {
        Rebuilds {
            causes: broken(kept, &self.dropped, self.manager)
                .into_iter()
                .chain(self.unresolved(kept))
                .chain(self.languages(kept))
                .collect(),
            kernels: self.modules(kept),
            missing: self.missing(kept),
        }
    }

    fn modules(&self, kept: &Kept) -> Vec<Rebuild> {
        if kept.modules.is_empty() {
            return Vec::new();
        }
        let files = self.manager.files(&kept.name);
        let served = served(&files);
        self.replaced
            .iter()
            .filter(|(release, _)| served.contains(release.as_str()))
            .map(|(_, kernel)| Rebuild::Kernel {
                package: kernel.name.clone(),
                version: kernel.version.clone(),
            })
            .collect()
    }

    fn missing(&self, kept: &Kept) -> Option<Rebuild> {
        let files = self.manager.files(&kept.name);
        let release = lacking(&files, &self.kernels).into_iter().next()?;
        let package = self.kernels[release].clone();
        let version = self.versions.get(&package)?.clone();
        Some(Rebuild::MissingModule { package, version })
    }

    fn unresolved(&self, kept: &Kept) -> Option<Rebuild> {
        let links = self.manager.links(&kept.name);
        if links.is_empty() {
            return None;
        }
        let files = self.manager.files(&kept.name);
        let own: BTreeSet<&str> = files
            .iter()
            .filter_map(|file| file.rsplit('/').next())
            .collect();
        links
            .into_iter()
            .find(|soname| !self.libraries.contains(soname) && !own.contains(soname.as_str()))
            .map(|soname| Rebuild::Unresolved { soname })
    }

    fn languages(&self, kept: &Kept) -> Vec<Rebuild> {
        let files = self.manager.files(&kept.name);
        let other_version = |(language, to, now): &(&Language, String, Option<String>)| {
            let versions = || files.iter().filter_map(|file| language.version_of(file));
            let is_now = |from: &&str| now.as_deref() == Some(*from);
            let works = versions().find(|from| from != to && is_now(from));
            let from = works.or_else(|| versions().find(|from| from != to))?;
            Some(Rebuild::Language {
                package: language.package.to_owned(),
                from: from.to_owned(),
                to: to.clone(),
                left: works.is_none(),
            })
        };
        self.languages.iter().filter_map(other_version).collect()
    }
}

fn dropped(offers: &[Offer]) -> Vec<Dropped<'_>> {
    offers
        .iter()
        .filter_map(|offer| Some((offer, offer.installed.as_ref()?)))
        .flat_map(|(offer, installed)| {
            let provided: Vec<Depend> = offer
                .relations
                .provides
                .iter()
                .map(|provide| Depend::new(provide.as_str()))
                .collect();
            installed.provides.iter().filter_map(move |soname| {
                let file = soname_file(soname)?;
                let old = Depend::new(soname.as_str());
                let kept = provided
                    .iter()
                    .any(|provide| satisfies_provide(&old, provide));
                (!kept).then(|| Dropped {
                    library: offer,
                    soname: soname.clone(),
                    file,
                })
            })
        })
        .collect()
}

/// The dropped sonames a foreign package needs: those its dependencies name,
/// and then those only its programs link.
fn broken(kept: &Kept, dropped: &[Dropped<'_>], manager: &impl PackageManager) -> Vec<Rebuild> {
    if dropped.is_empty() {
        return Vec::new();
    }
    let links: BTreeSet<String> = manager.links(&kept.name);
    let is_declared = |dropped: &Dropped<'_>| {
        let old = Depend::new(dropped.soname.as_str());
        let new: Vec<Depend> = dropped
            .library
            .relations
            .provides
            .iter()
            .map(|provide| Depend::new(provide.as_str()))
            .collect();
        kept.build.depends.iter().any(|depend| {
            let depend = Depend::new(depend.as_str());
            satisfies_provide(&depend, &old)
                && !new
                    .iter()
                    .any(|provide| satisfies_provide(&depend, provide))
        })
    };
    let mut needed: Vec<(bool, &Dropped<'_>)> = dropped
        .iter()
        .map(|dropped| (is_declared(dropped), dropped))
        .filter(|(declared, dropped)| *declared || links.contains(&dropped.file))
        .collect();
    needed.sort_by_key(|(declared, _)| Reverse(*declared));
    needed
        .into_iter()
        .map(|(declared, dropped)| Rebuild::Dropped {
            library: dropped.library.package.name.clone(),
            soname: dropped.soname.clone(),
            declared,
        })
        .collect()
}

/// The file name a soname provide stands for: `libicuuc.so.76` for
/// `libicuuc.so=76-64`, as makepkg writes it from the library's soname, and
/// `libfoo.so` for `libfoo.so=-64`, from a soname with no version.
fn soname_file(provide: &str) -> Option<String> {
    let depend = Depend::new(provide);
    let dep: &Dep = &depend;
    let name = dep.name();
    let version = dep.version()?.to_string();
    let number = version
        .strip_suffix("-64")
        .or_else(|| version.strip_suffix("-32"))?;
    // A soname is lower case by convention, and makepkg writes it as found.
    #[expect(clippy::case_sensitive_file_extension_comparisons)]
    let library = name.ends_with(".so");
    library.then(|| {
        if number.is_empty() {
            name.to_owned()
        } else {
            format!("{name}.{number}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::soname_file;

    #[test]
    fn a_soname_provide_names_the_file_programs_link() {
        assert_eq!(
            soname_file("libicuuc.so=76-64").as_deref(),
            Some("libicuuc.so.76")
        );
        assert_eq!(
            soname_file("libalpm.so=16.0-64").as_deref(),
            Some("libalpm.so.16.0")
        );
        assert_eq!(soname_file("libfoo.so=-64").as_deref(), Some("libfoo.so"));
        assert_eq!(soname_file("libfoo.so").as_deref(), None);
        assert_eq!(soname_file("java-runtime=21").as_deref(), None);
        assert_eq!(soname_file("sh=5.2-64").as_deref(), None);
    }
}
