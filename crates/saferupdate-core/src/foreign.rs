// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The updates to installed packages that no repository has, from the AUR:
//! a newer version there, or a build again. A package is built again when a
//! library that installs drops the soname it needs, when a library it links
//! is gone already, or when it installs into a directory of a language's
//! version that is no longer the one installed, as rebuild-detector finds
//! them. What is gone already is found afresh at every check, so a rebuild
//! that failed or was cancelled is tried again. One whose maintainers
//! changed since the version installed, or that no one maintains, waits for
//! a person.

use crate::plan::{Built, ForeignUpdate, HoldReason, Origin, Rebuild};
use crate::planner::{Kept, Local, Offer, PackageManager, Pending};
use crate::rules::Rules;
use crate::sources::{Aur, AurPackage, Maintainers, Seen};
use alpm::{Dep, Depend, vercmp};
use alpm_utils::depends::satisfies_provide;
use std::cmp::Ordering;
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

/// The foreign updates, and what could not be checked.
#[derive(Default)]
pub(crate) struct Found {
    pub updates: Vec<ForeignUpdate>,
    /// The updates that wait before anything is planned, by name, and why:
    /// for a builder, or for a person to review them.
    pub barred: BTreeMap<String, HoldReason>,
    /// Repository packages that wait for a foreign package that cannot be
    /// built again, by name, and why.
    pub held: BTreeMap<String, HoldReason>,
    /// What foreign updates need that the AUR has and nothing installed
    /// provides, by name.
    pub from_aur: BTreeSet<String>,
    pub warnings: Vec<String>,
}

/// The updates to the foreign packages `pending` keeps, by what the AUR
/// has of them and what installing would leave them without. The
/// maintainers `local` records are brought up to date with what the AUR
/// says of each: a package not seen before, or since installed in another
/// version, is seen afresh.
pub(crate) fn updates(
    pending: &Pending,
    manager: &impl PackageManager,
    rules: &Rules,
    aur: &mut dyn Aur,
    local: &mut Local,
) -> Found {
    let foreign = from_the_aur(pending, rules);
    if foreign.is_empty() {
        return Found::default();
    }
    let mut found = Found::default();
    let checks = Checks::new(pending, manager);
    let rebuilds: Vec<(&Kept, Option<Rebuild>)> = foreign
        .iter()
        .map(|kept| (*kept, checks.rebuild(kept)))
        .collect();
    let names: Vec<String> = foreign.iter().map(|kept| kept.name.clone()).collect();
    let answers = match aur.info(&names) {
        Ok(answers) => answers,
        Err(unavailable) => {
            found.warnings.push(format!(
                "the AUR could not be read, so packages from it were not checked: \
                 {unavailable}: {}",
                unavailable.source
            ));
            // A library whose new build drops what a foreign package declares
            // would break it, with no way to build it again.
            for (kept, rebuild) in &rebuilds {
                if let Some(Rebuild::Dropped {
                    library,
                    soname,
                    declared: true,
                }) = rebuild
                {
                    found.held.insert(
                        library.clone(),
                        HoldReason::NeededByHeld {
                            waits_for: kept.name.clone(),
                            dependency: soname.clone(),
                        },
                    );
                }
            }
            return found;
        }
    };
    local
        .maintainers
        .packages
        .retain(|name, _| names.contains(name));
    for (kept, rebuild) in rebuilds {
        let Some(answer) = answers.iter().find(|answer| answer.name == kept.name) else {
            if let Some(Rebuild::Dropped {
                library,
                soname,
                declared: false,
            }) = &rebuild
            {
                found.warnings.push(format!(
                    "{} needs {soname}, which the new {library} no longer provides, and the \
                     AUR does not have it to build again: build it again by hand after the \
                     update",
                    kept.name
                ));
            }
            continue;
        };
        // A name or version that is not one path component would lead the
        // build, and what is kept of it, outside their directories.
        if !is_component(&answer.package_base) || !is_component(&answer.version) {
            found.warnings.push(format!(
                "the AUR gives {} as {} {}, which cannot be built safely",
                kept.name, answer.package_base, answer.version
            ));
            continue;
        }
        let tried = local
            .maintainers
            .packages
            .get(&kept.name)
            .is_some_and(|seen| {
                seen.version == kept.build.version
                    && rebuild
                        .as_ref()
                        .is_some_and(|rebuild| seen.rebuilt.as_ref() == Some(&rebuild.cause()))
            });
        let rebuild = if tried {
            if let Some(rebuild) = &rebuild {
                found.warnings.push(format!(
                    "{} was built again because {rebuild}, and that did not cure it: \
                     build it by hand",
                    kept.name
                ));
            }
            None
        } else {
            rebuild
        };
        let newer =
            vercmp(answer.version.as_str(), kept.build.version.as_str()) == Ordering::Greater;
        let vetting = vetting(kept, answer, &mut local.maintainers);
        if newer || rebuild.is_some() {
            if let Some(reason) = local.unbuildable.clone().or(vetting) {
                found.barred.insert(kept.name.clone(), reason);
            }
            found.updates.push(update(rules, kept, answer, rebuild));
        }
    }
    found.from_aur = from_aur(&found.updates, pending, aur);
    found
}

/// The foreign packages `pending` keeps that update from the AUR: all but
/// GateIron's own, which update from their releases alone, so that a
/// package given one of their names in the AUR cannot take them over.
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

/// The update to `kept` that the AUR's `answer` gives.
fn update(
    rules: &Rules,
    kept: &Kept,
    answer: &AurPackage,
    rebuild: Option<Rebuild>,
) -> ForeignUpdate {
    let built = if rules.is_prebuilt(&answer.name) || answer.make_depends.is_empty() {
        Built::Prebuilt
    } else {
        Built::Here
    };
    ForeignUpdate {
        name: kept.name.clone(),
        base: answer.package_base.clone(),
        version: answer.version.clone(),
        from: kept.build.version.clone(),
        origin: Origin::Aur,
        built,
        depends: answer.depends.clone(),
        make_depends: answer
            .make_depends
            .iter()
            .chain(&answer.check_depends)
            .cloned()
            .collect(),
        rebuild,
        maintainer: answer.maintainer.clone(),
        comaintainers: answer.comaintainers.clone(),
        last_modified: answer.last_modified,
        file: None,
    }
}

/// What `updates` need that nothing installed or installing provides and
/// the AUR has: SaferUpdate builds updates, never what is new, so these
/// are for a person to install.
fn from_aur(updates: &[ForeignUpdate], pending: &Pending, aur: &mut dyn Aur) -> BTreeSet<String> {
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
            || updates.iter().any(|update| update.name == name)
    };
    let unmet: Vec<String> = updates
        .iter()
        .flat_map(ForeignUpdate::needs)
        .map(|need| Depend::new(need.as_str()).name().to_owned())
        .filter(|name| !provided(name))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unmet.is_empty() {
        return BTreeSet::new();
    }
    // Unread, what is unmet is left to the repositories, and failing them
    // waits as missing.
    aur.info(&unmet)
        .map(|answers| answers.into_iter().map(|answer| answer.name).collect())
        .unwrap_or_default()
}

/// Why a build of `kept` from the AUR waits for a person, if it does: no
/// one maintains it, or someone maintains it who did not with the version
/// installed.
fn vetting(kept: &Kept, answer: &AurPackage, maintainers: &mut Maintainers) -> Option<HoldReason> {
    let Some(seen) = maintainers
        .packages
        .get(&kept.name)
        .filter(|seen| seen.version == kept.build.version)
    else {
        maintainers
            .packages
            .insert(kept.name.clone(), Seen::of(answer, &kept.build.version));
        return answer.maintainer.is_none().then_some(HoldReason::Orphaned);
    };
    let Some(now) = &answer.maintainer else {
        return Some(HoldReason::Orphaned);
    };
    if seen.maintainer.as_ref() != Some(now) {
        return Some(HoldReason::MaintainerChanged {
            from: seen.maintainer.clone(),
            to: now.clone(),
        });
    }
    let added: Vec<String> = answer
        .comaintainers
        .difference(&seen.comaintainers)
        .cloned()
        .collect();
    (!added.is_empty()).then_some(HoldReason::CoMaintainersAdded { names: added })
}

/// What tells whether an installed foreign package needs building again,
/// read once for all of them.
struct Checks<'p, M> {
    manager: &'p M,
    dropped: Vec<Dropped<'p>>,
    /// The file names of every library installed, and of those installing.
    libraries: BTreeSet<String>,
    /// Each language's version installed, or installing.
    languages: Vec<(&'static Language, String)>,
}

/// A language whose packages install into a directory named by its version.
struct Language {
    package: &'static str,
    /// Where its versions' directories are, up to the version.
    root: &'static str,
    /// What follows the language's version in their names.
    suffix: &'static str,
}

/// The languages rebuild-detector watches, as Arch installs them.
const LANGUAGES: [Language; 3] = [
    Language {
        package: "python",
        root: "usr/lib/python",
        suffix: "",
    },
    Language {
        package: "perl",
        root: "usr/lib/perl5/",
        suffix: "",
    },
    Language {
        package: "ruby",
        root: "usr/lib/ruby/gems/",
        suffix: ".0",
    },
];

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
        let languages = LANGUAGES
            .iter()
            .filter_map(|language| Some((language, series(&version(language.package)?)?)))
            .collect();
        Self {
            manager,
            dropped: dropped(&pending.offers),
            libraries,
            languages,
        }
    }

    /// Why `kept` needs building again, if it does: a library installing
    /// drops what it needs, it links one nothing installed provides, or its
    /// files are for another version of a language.
    fn rebuild(&self, kept: &Kept) -> Option<Rebuild> {
        broken(kept, &self.dropped, self.manager)
            .or_else(|| self.unresolved(kept))
            .or_else(|| self.language(kept))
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

    fn language(&self, kept: &Kept) -> Option<Rebuild> {
        let files = self.manager.files(&kept.name);
        self.languages.iter().find_map(|(language, to)| {
            let wanted = format!("{to}{}", language.suffix);
            files.iter().find_map(|file| {
                let rest = file.strip_prefix(language.root)?;
                let (directory, _) = rest.split_once('/')?;
                let from = directory.strip_suffix(language.suffix)?;
                let versioned =
                    !from.is_empty() && from.chars().all(|c| c.is_ascii_digit() || c == '.');
                (versioned && directory != wanted).then(|| Rebuild::Language {
                    package: language.package.to_owned(),
                    from: from.to_owned(),
                    to: to.clone(),
                })
            })
        })
    }
}

/// A version's series, its first two numbers: `3.13` for `3.13.5-1`.
fn series(version: &str) -> Option<String> {
    let version = version.split_once(':').map_or(version, |(_, rest)| rest);
    let mut numbers = version.split(['.', '-']);
    Some(format!("{}.{}", numbers.next()?, numbers.next()?))
}

/// The sonames the libraries offered drop.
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

/// The first dropped soname a foreign package needs, by its dependencies
/// or else by what its programs link.
fn broken(kept: &Kept, dropped: &[Dropped<'_>], manager: &impl PackageManager) -> Option<Rebuild> {
    if dropped.is_empty() {
        return None;
    }
    let declared = dropped.iter().find(|dropped| {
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
    });
    let rebuild = |dropped: &Dropped<'_>, declared| Rebuild::Dropped {
        library: dropped.library.package.name.clone(),
        soname: dropped.soname.clone(),
        declared,
    };
    if let Some(dropped) = declared {
        return Some(rebuild(dropped, true));
    }
    let links: BTreeSet<String> = manager.links(&kept.name);
    dropped
        .iter()
        .find(|dropped| links.contains(&dropped.file))
        .map(|dropped| rebuild(dropped, false))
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
    use super::{series, soname_file};

    #[test]
    fn a_series_is_the_first_two_numbers() {
        assert_eq!(series("3.13.5-1").as_deref(), Some("3.13"));
        assert_eq!(series("4:5.42.0-1").as_deref(), Some("5.42"));
        assert_eq!(series("7").as_deref(), None);
    }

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
