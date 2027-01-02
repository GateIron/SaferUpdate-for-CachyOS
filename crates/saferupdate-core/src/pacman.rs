// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! pacman's databases, read through libalpm.

use crate::entries::Entries;
use crate::modules::Kernels;
use crate::passive::is_passive;
use crate::plan::{Change, KeptFor, Need, PendingUpgrade};
use crate::planner::{
    Attempt, InstalledBuild, Kept, KernelFiles, Offer, PackageManager, Pending, Problem, Relations,
    Replacement, Satisfiers, Standing,
};
use crate::{Error, elf};
use alpm::{
    Alpm, AlpmList, Db, Dep, Depend, Package, PackageReason, Pkg, PrepareData, Question, SigLevel,
    TransFlag, Usage,
};
use pacmanconf::Config;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::ops::{Deref, DerefMut};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fs, io};

/// The name and cache server of each repository that has one, from pacman's
/// configuration at `conf`. Read with pacman's own parser, as the
/// configuration reader leaves cache servers out.
pub(crate) fn cache_servers(conf: &Path) -> Vec<(String, String)> {
    Command::new("/usr/bin/pacman-conf")
        .arg("--config")
        .arg(conf)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| cache_servers_in(&String::from_utf8_lossy(&output.stdout)))
        .unwrap_or_default()
}

/// `conf` is as `pacman-conf` prints it.
fn cache_servers_in(conf: &str) -> Vec<(String, String)> {
    let mut section = "";
    let mut servers = Vec::new();
    for line in conf.lines() {
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            section = name;
        } else if let Some(server) = line.strip_prefix("CacheServer = ") {
            servers.push((section.to_owned(), server.to_owned()));
        }
    }
    servers
}

/// pacman's databases, with the repositories, ignored packages and signature
/// levels its configuration sets.
pub struct Pacman {
    alpm: Alpm,
    /// `IgnorePkg` and `IgnoreGroup`.
    configured: Ignored,
    held_by_config: BTreeSet<String>,
    /// Those of them that a person has install all the same.
    unlocked: BTreeSet<String>,
    /// What is left of `configured` without those.
    ignored: Ignored,
    /// The installed packages that `HoldPkg` names, which pacman asks before
    /// removing.
    kept_by_config: BTreeSet<String>,
    /// The files that pacman's configuration includes.
    included: BTreeSet<PathBuf>,
}

/// Adds to `found` the files that pacman's configuration at `conf` includes,
/// and those that they do. One that cannot be read includes none.
fn include(conf: &Path, found: &mut BTreeSet<PathBuf>) {
    let text = fs::read(conf).unwrap_or_default();
    for line in String::from_utf8_lossy(&text).lines() {
        let Some((key, pattern)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "Include" {
            continue;
        }
        for path in matching(pattern.trim()) {
            if found.insert(path.clone()) {
                include(&path, found);
            }
        }
    }
}

/// Every file that the shell pattern `pattern` may name, and more: all whose
/// path begins as it does before its first special character.
fn matching(pattern: &str) -> Vec<PathBuf> {
    let Some(special) = pattern.find(['*', '?', '[']) else {
        return vec![PathBuf::from(pattern)];
    };
    let start = &pattern[..special];
    let dir = &start[..=start.rfind('/').unwrap_or(0)];
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let paths = entries.map(|entry| entry.path());
    paths
        .filter(|path| path.is_file() && path.to_string_lossy().starts_with(start))
        .collect()
}

/// Names and groups for libalpm to ignore, as shell patterns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ignored {
    packages: Vec<String>,
    groups: Vec<String>,
    /// The packages installed that are not ignored only so that one unlocked
    /// can replace them, each with those that would.
    replaced: BTreeMap<String, BTreeSet<String>>,
}

impl Pacman {
    /// Opens this machine's databases, as [`Self::open_fresh_copy`] does.
    ///
    /// # Errors
    ///
    /// When pacman's configuration cannot be read, the copy cannot be set up
    /// in `dir` or refreshed, or libalpm cannot open the databases.
    pub fn from_system(dir: &Path) -> Result<Self, Error> {
        let config = Config::new().map_err(Error::Config)?;
        let conf = Path::new("/etc/pacman.conf");
        Ok(Self::open_fresh_copy(&config, dir)?.configured_at(conf))
    }

    /// What the configuration ignores still, if anything was unlocked.
    pub(crate) fn left_ignored(&self) -> Option<&Ignored> {
        (!self.unlocked.is_empty()).then_some(&self.ignored)
    }

    /// Reads which files pacman's configuration at `conf` includes, which the
    /// configuration reader leaves out.
    #[must_use]
    pub fn configured_at(mut self, conf: &Path) -> Self {
        let mut found = BTreeSet::new();
        include(conf, &mut found);
        self.included = found;
        self
    }

    /// Opens the databases where `config` says they are, and changes nothing
    /// in them.
    ///
    /// # Errors
    ///
    /// When libalpm cannot open them as configured.
    pub fn open(config: &Config) -> Result<Self, Error> {
        let alpm = configured_alpm(config, Path::new(&config.db_path))?;
        Self::new(alpm, config)
    }

    /// Opens the databases `config` describes with a private copy of its
    /// sync databases in `dir`, brought up to date from its mirrors first.
    /// Its own sync databases, and its lock, are never touched.
    ///
    /// # Errors
    ///
    /// When the copy cannot be set up in `dir` or refreshed, or libalpm
    /// cannot open the databases as configured.
    pub fn open_fresh_copy(config: &Config, dir: &Path) -> Result<Self, Error> {
        link_local_db(Path::new(&config.db_path), dir).map_err(|source| Error::PrivateCopy {
            path: dir.to_owned(),
            source,
        })?;
        let mut alpm = configured_alpm(config, dir)?;
        alpm.syncdbs_mut().update(false).map_err(Error::Refresh)?;
        Self::new(alpm, config)
    }

    fn new(mut alpm: Alpm, config: &Config) -> Result<Self, Error> {
        let configured = Ignored::configured(config);
        // The names may be shell patterns, which libalpm matches only for
        // what it ignores.
        let kept = Ignored {
            packages: config.hold_pkg.clone(),
            ..Ignored::default()
        };
        kept.apply(&mut alpm).map_err(Error::Open)?;
        let kept_by_config = alpm
            .localdb()
            .pkgs()
            .iter()
            .filter(|package| package.should_ignore())
            .map(|package| package.name().to_owned())
            .collect();
        configured.apply(&mut alpm).map_err(Error::Open)?;
        Ok(Self {
            held_by_config: held_by_config(&alpm),
            unlocked: BTreeSet::new(),
            ignored: configured.clone(),
            configured,
            kept_by_config,
            included: BTreeSet::new(),
            alpm,
        })
    }
}

/// Sets libalpm up as pacman sets itself up, but on the databases in
/// `db_path`.
pub(crate) fn configured_alpm(config: &Config, db_path: &Path) -> Result<Alpm, Error> {
    let mut alpm = Alpm::new(config.root_dir.as_bytes(), db_path.as_os_str().as_bytes())
        .map_err(Error::Open)?;
    alpm_utils::configure_alpm(&mut alpm, config).map_err(Error::Open)?;
    // alpm-utils 5.0 sets IgnorePkg twice and IgnoreGroup never.
    Ignored::configured(config)
        .apply(&mut alpm)
        .map_err(Error::Open)?;
    // It also replaces libalpm's own hook directory with the configured
    // ones, where pacman adds them to it: the hooks that packages install,
    // which rebuild the initramfs and deploy the kernel, would never run.
    let hook_dirs: Vec<String> =
        std::iter::once(format!("{}usr/share/libalpm/hooks/", alpm.root()))
            .chain(config.hook_dir.iter().cloned())
            .collect();
    alpm.set_hookdirs(hook_dirs.iter()).map_err(Error::Open)?;
    // And it takes a file signature level left unset as checking nothing,
    // where pacman takes it as the default level.
    if config.local_file_sig_level.is_empty() {
        alpm.set_local_file_siglevel(SigLevel::USE_DEFAULT)
            .map_err(Error::Open)?;
    }
    if config.remote_file_sig_level.is_empty() {
        alpm.set_remote_file_siglevel(SigLevel::USE_DEFAULT)
            .map_err(Error::Open)?;
    }
    // Replacements are accepted, as `pacman -Su --noconfirm` accepts them, and
    // so are deleting a corrupt download and importing a missing key. Every
    // other question keeps libalpm's answer, which declines: above all, a
    // package the plan holds back is not installed when something needs it,
    // which --noconfirm would answer yes.
    alpm.set_question_cb((), |question, ()| match question.question() {
        Question::Replace(replace) => replace.set_replace(true),
        Question::Corrupted(mut corrupted) => corrupted.set_remove(true),
        Question::ImportKey(mut import) => import.set_import(true),
        _ => {}
    });
    Ok(alpm)
}

impl Ignored {
    pub(crate) fn configured(config: &Config) -> Self {
        Self {
            packages: config.ignore_pkg.clone(),
            groups: config.ignore_group.clone(),
            replaced: BTreeMap::new(),
        }
    }

    pub(crate) fn apply(&self, alpm: &mut Alpm) -> alpm::Result<()> {
        alpm.set_ignorepkgs(self.packages.iter())?;
        alpm.set_ignoregroups(self.groups.iter())
    }

    /// What is left of it without the `unlocked` packages, nor those installed
    /// that they replace: a pattern or a group may name others, so each of
    /// those by its own name.
    fn without(&self, unlocked: &BTreeSet<String>, alpm: &mut Alpm) -> alpm::Result<Self> {
        self.apply(alpm)?;
        let mut held = held_by_config(alpm);
        if held.is_disjoint(unlocked) {
            return Ok(self.clone());
        }
        let mut by_replaced: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        held.retain(|package| !unlocked.contains(package));
        for package in alpm.syncdbs().into_iter().flat_map(|db| db.pkgs()) {
            if unlocked.contains(package.name()) {
                for replaced in replaced_installed(alpm, package) {
                    if held.contains(&replaced) {
                        let by = by_replaced.entry(replaced).or_default();
                        by.insert(package.name().to_owned());
                    }
                }
            }
        }
        held.retain(|package| !by_replaced.contains_key(package));
        Ok(Self {
            packages: held.into_iter().collect(),
            groups: Vec::new(),
            replaced: by_replaced,
        })
    }

    /// The same with `others`, where only what `installs` does. What was to be
    /// replaced by one that does not install is ignored again.
    pub(crate) fn with(
        mut self,
        others: impl IntoIterator<Item = String>,
        installs: impl Fn(&str) -> bool,
    ) -> Self {
        self.packages.extend(others);
        let replaced = std::mem::take(&mut self.replaced).into_iter();
        let stay = replaced.filter(|(_, by)| !by.iter().any(|package| installs(package)));
        self.packages.extend(stay.map(|(package, _)| package));
        self
    }
}

impl PackageManager for Pacman {
    fn pending(&mut self) -> Result<Pending, Error> {
        let transaction = Transaction::begin(&mut self.alpm, &Ignored::default(), &[])?;
        transaction.sysupgrade()?;
        let no_additions = BTreeMap::new();
        let localdb = transaction.localdb();
        let kernels = installed_kernels(localdb);
        let sync = Path::new(transaction.dbpath()).join("sync");
        let mut entries = Entries::new(sync, transaction.dbext());
        let offers = transaction
            .trans_add()
            .iter()
            .map(|package| {
                let installed = localdb.pkg(package.name()).ok();
                let replaced = package.replaces().into_iter();
                let mut replaced =
                    replaced.filter_map(|replaced| literal_satisfier(localdb, replaced));
                let described = describe(&transaction, package, &no_additions)?;
                let published = entries
                    .date(&described.repository, &described.name, &described.version)
                    // Nothing is out before it is built.
                    .filter(|&date| date >= described.build_date);
                Ok(Offer {
                    package: described,
                    published,
                    relations: relations(package),
                    installed: installed.map(installed_build),
                    kernel: installed.is_some_and(installs_kernel) || replaced.any(installs_kernel),
                    modules: installed
                        .is_some_and(|package| !modules_for(package, &kernels).is_empty()),
                    firmware: installed.map(firmware).unwrap_or_default(),
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let offered: BTreeSet<&str> = offers
            .iter()
            .map(|offer| offer.package.name.as_str())
            .collect();
        let kept = localdb
            .pkgs()
            .iter()
            .filter(|package| !offered.contains(package.name()))
            .map(|package| Kept {
                name: package.name().to_owned(),
                build: installed_build(package),
                foreign: is_foreign(&transaction, package),
                modules: modules_for(package, &kernels),
            })
            .collect();
        Ok(Pending { offers, kept })
    }

    fn ignores(&self, package: &str) -> bool {
        self.held_by_config.contains(package) && !self.unlocked.contains(package)
    }

    fn unlock(&mut self, packages: &BTreeSet<String>) -> Result<(), Error> {
        if self.unlocked != *packages {
            let left = self.configured.without(packages, &mut self.alpm);
            self.ignored = left.map_err(Error::Transaction)?;
            self.unlocked.clone_from(packages);
        }
        Ok(())
    }

    fn attempt(
        &mut self,
        held: &BTreeSet<String>,
        added: &BTreeMap<String, Need>,
        archived: &[Replacement],
        assumed: &BTreeSet<String>,
        removed: &BTreeSet<String>,
    ) -> Result<Attempt, Error> {
        let ignored = self.ignored.clone();
        let ignored = ignored.with(held.union(removed).cloned(), |name| !held.contains(name));
        let assumed: Vec<Depend> = archived
            .iter()
            .flat_map(answers_for)
            .chain(assumed.iter().map(|soname| Depend::new(soname.as_str())))
            .collect();
        let trial = Trial {
            ignored,
            assumed,
            added,
            archived,
            removed,
        };
        // libalpm takes the first package that will do even where an upgrade
        // it comes to later names another, unless it is told of that one.
        let mut settled = BTreeSet::new();
        let mut tried = self.try_with(&trial, &settled)?;
        loop {
            let (problems, named) = match tried {
                Tried::Accepted(installs) => return Ok(Attempt::Accepted(installs)),
                Tried::Refused(problems) => return Ok(Attempt::Refused(problems)),
                Tried::Unasked { problems, named } => (problems, named),
            };
            if named.is_subset(&settled) {
                return Ok(Attempt::Refused(problems));
            }
            settled.extend(named);
            tried = match self.try_with(&trial, &settled) {
                // What could not be settled waits for a person to choose.
                Ok(Tried::Refused(_)) | Err(_) => return Ok(Attempt::Refused(problems)),
                Ok(tried) => tried,
            };
        }
    }

    fn standing(&self, package: &str) -> Option<Standing> {
        let localdb = self.alpm.localdb();
        let installed = localdb.pkg(package).ok()?;
        let files = self.files(package);
        let others = || {
            localdb
                .pkgs()
                .iter()
                .filter(|other| other.name() != package)
        };
        let configured =
            || self.kept_by_config.contains(package) || self.held_by_config.contains(package);
        let used = || files.iter().find(|file| !is_passive(file));
        let optional = || {
            others().find(|other| {
                let mut wanted = other.optdepends().iter();
                wanted.any(|dependency| satisfied_by(dependency, installed))
            })
        };
        let kept_for = if installed.reason() == PackageReason::Explicit {
            Some(KeptFor::Itself)
        } else if configured() {
            Some(KeptFor::Configured)
        } else if let Some(path) = used() {
            Some(KeptFor::File { path: path.clone() })
        } else if let Some(other) = optional() {
            Some(KeptFor::Optional {
                package: other.name().to_owned(),
            })
        } else {
            self.linked(package, &files)
                .next()
                .map(|package| KeptFor::Linked { package })
        };
        Some(Standing {
            version: installed.version().to_string(),
            kept_for,
        })
    }

    fn relies_on(&self, package: &str) -> bool {
        let root = Path::new(OsStr::from_bytes(self.alpm.root().as_bytes()));
        let files = self.files(package).into_iter();
        let paths = files.map(|file| root.join(file));
        let mut paths = paths.filter(|path| !path.as_os_str().as_bytes().ends_with(b"/"));
        paths.any(|path| self.included.contains(&path))
    }

    fn asks_first(&self, package: &str) -> bool {
        self.kept_by_config.contains(package)
    }

    fn linking(&self, package: &str) -> BTreeSet<String> {
        self.linked(package, &self.files(package)).collect()
    }

    fn satisfiers(&self, dependency: &str) -> Satisfiers {
        satisfiers(&self.alpm, Depend::new(dependency).as_dep())
    }

    fn description(&self, package: &str) -> Option<String> {
        offered(&self.alpm, package)?.desc().map(str::to_owned)
    }

    fn relations(&self, package: &str) -> Option<(String, Relations)> {
        let package = offered(&self.alpm, package)?;
        Some((package.version().to_string(), relations(package)))
    }

    fn links(&self, package: &str) -> BTreeSet<String> {
        let Ok(installed) = self.alpm.localdb().pkg(package) else {
            return BTreeSet::new();
        };
        self.elf_files(installed)
            .filter_map(Result::ok)
            .filter(|needed| needed.is_64)
            .flat_map(|needed| needed.sonames)
            .collect()
    }

    fn files(&self, package: &str) -> Vec<String> {
        let Ok(installed) = self.alpm.localdb().pkg(package) else {
            return Vec::new();
        };
        installed
            .files()
            .files()
            .iter()
            .map(|file| String::from_utf8_lossy(file.name()).into_owned())
            .collect()
    }

    fn kernels(&self) -> BTreeMap<String, String> {
        installed_kernels(self.alpm.localdb())
    }

    /// Besides those of every package, those in the loader's own directories,
    /// where a library no package owns still serves.
    fn libraries(&self) -> BTreeSet<String> {
        let root = Path::new(OsStr::from_bytes(self.alpm.root().as_bytes()));
        let packaged = self
            .alpm
            .localdb()
            .pkgs()
            .iter()
            .flat_map(|package| package.files().files().iter())
            .filter_map(|file| file.name().rsplit(|&byte| byte == b'/').next())
            .map(|name| OsStr::from_bytes(name).to_owned())
            .collect::<Vec<_>>();
        let unpackaged = ["usr/lib", "usr/lib32", "usr/local/lib"]
            .into_iter()
            .filter_map(|dir| fs::read_dir(root.join(dir)).ok())
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.file_name()));
        packaged
            .into_iter()
            .chain(unpackaged)
            .filter(|name| name.as_bytes().windows(3).any(|part| part == b".so"))
            .map(|name| name.to_string_lossy().into_owned())
            .collect()
    }

    fn requires_signed_files(&self) -> bool {
        requires_signed_files(&self.alpm)
    }
}

/// Whether `alpm`, as pacman configures it, refuses a package file it is
/// handed unless signed by a key in pacman's keyring.
pub(crate) fn requires_signed_files(alpm: &Alpm) -> bool {
    let level = alpm.local_file_siglevel();
    level.contains(SigLevel::PACKAGE) && !level.contains(SigLevel::PACKAGE_OPTIONAL)
}

impl Pacman {
    /// What each program and library of `package` needs, or why that cannot be
    /// told.
    fn elf_files<'p>(
        &self,
        package: &'p Package,
    ) -> impl Iterator<Item = io::Result<elf::Needed>> + use<'p> {
        let root = PathBuf::from(OsStr::from_bytes(self.alpm.root().as_bytes()));
        package
            .files()
            .files()
            .iter()
            .filter(|file| !file.name().ends_with(b"/"))
            .filter_map(move |file| {
                match elf::needed(&root.join(OsStr::from_bytes(file.name()))) {
                    // Deleted since, or a link to nothing, it links nothing.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    needed => needed.transpose(),
                }
            })
    }

    /// The other installed packages that no repository has and that may need
    /// one of the `files` of `package`.
    fn linked(&self, package: &str, files: &[String]) -> impl Iterator<Item = String> {
        let names: BTreeSet<&str> = files
            .iter()
            .filter_map(|file| file.rsplit('/').next())
            .collect();
        self.alpm
            .localdb()
            .pkgs()
            .iter()
            .filter(move |other| {
                other.name() != package
                    && is_foreign(&self.alpm, other)
                    && self.may_link(other, &names)
            })
            .map(|other| other.name().to_owned())
    }

    /// Whether a program of `package` links a library named among `names`, or
    /// cannot be read to tell. One built elsewhere may link it without its
    /// package saying so.
    fn may_link(&self, package: &Package, names: &BTreeSet<&str>) -> bool {
        self.elf_files(package).any(|needed| {
            needed.map_or(true, |needed| {
                let mut sonames = needed.sonames.iter();
                sonames.any(|soname| names.contains(soname.as_str()))
            })
        })
    }
}

/// The packages pacman's configuration holds back: those it ignores, in any
/// repository or installed, and those that replace an installed package it
/// ignores, which libalpm then never offers as a replacement.
fn held_by_config(alpm: &Alpm) -> BTreeSet<String> {
    let installed = alpm.localdb().pkgs();
    let offered = || alpm.syncdbs().into_iter().flat_map(|db| db.pkgs());
    let mut held: BTreeSet<String> = installed
        .iter()
        .chain(offered())
        .filter(|package| package.should_ignore())
        .map(|package| package.name().to_owned())
        .collect();
    let replacers: Vec<String> = offered()
        .filter(|package| {
            replaced_installed(alpm, package)
                .iter()
                .any(|replaced| held.contains(replaced))
        })
        .map(|package| package.name().to_owned())
        .collect();
    held.extend(replacers);
    held
}

/// Links the system's local database into `dir`, the database path of the
/// private copy.
pub(crate) fn link_local_db(system_db_path: &Path, dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let link = dir.join("local");
    let target = system_db_path.join("local");
    match fs::read_link(&link) {
        Ok(existing) if existing == target => return Ok(()),
        Ok(_) => fs::remove_file(&link)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    symlink(target, link)
}

/// A libalpm transaction, released however it ends. It takes no lock, as
/// planning never commits it, and the lock might be the system's.
struct Transaction<'a>(&'a mut Alpm);

impl<'a> Transaction<'a> {
    fn begin(alpm: &'a mut Alpm, ignored: &Ignored, assumed: &[Depend]) -> Result<Self, Error> {
        ignored.apply(alpm).map_err(Error::Transaction)?;
        alpm.set_assume_installed(assumed.iter())
            .map_err(Error::Transaction)?;
        alpm.trans_init(TransFlag::NO_LOCK)
            .map_err(Error::Transaction)?;
        Ok(Self(alpm))
    }

    fn sysupgrade(&self) -> Result<(), Error> {
        self.sync_sysupgrade(false).map_err(Error::Transaction)
    }

    /// Adds packages by name, each from the first repository that has it.
    fn add<'n>(&self, names: impl Iterator<Item = &'n String>) -> Result<(), Error> {
        for name in names {
            let package = self
                .syncdbs()
                .iter()
                .find_map(|db| db.pkg(name.as_str()).ok())
                .ok_or_else(|| Error::Unaccounted(name.clone()))?;
            self.trans_add_pkg(package)
                .map_err(|refused| Error::Transaction(refused.error))?;
        }
        Ok(())
    }

    /// Removes the installed packages of these names. libalpm does not ask
    /// about a conflict with a package already being removed, so that
    /// question, when it comes, is always declined.
    fn remove<'n>(&self, names: impl Iterator<Item = &'n String>) -> Result<(), Error> {
        let localdb = self.localdb();
        for name in names {
            let package = localdb
                .pkg(name.as_str())
                .map_err(|_| Error::NotInstalled(name.clone()))?;
            self.trans_remove_pkg(package).map_err(Error::Transaction)?;
        }
        Ok(())
    }

    /// Returns why libalpm refused the transaction, if it did.
    fn prepare(&mut self) -> Result<Option<Vec<Refusal>>, Error> {
        let Err(error) = self.trans_prepare() else {
            return Ok(None);
        };
        let refusals = match error.data() {
            Some(PrepareData::UnsatisfiedDeps(missing)) => missing
                .iter()
                .map(|missing| Refusal::Unmet {
                    dependency: missing.depend().to_string(),
                    target: missing.target().to_owned(),
                    causing: missing.causing_pkg().map(str::to_owned),
                })
                .collect(),
            Some(PrepareData::ConflictingDeps(conflicts)) => conflicts
                .iter()
                .map(|conflict| Refusal::Conflict {
                    package: conflict.package1().name().to_owned(),
                    with: conflict.package2().name().to_owned(),
                })
                .collect(),
            _ => return Err(Error::Transaction(error.error())),
        };
        Ok(Some(refusals))
    }
}

impl Deref for Transaction<'_> {
    type Target = Alpm;

    fn deref(&self) -> &Alpm {
        self.0
    }
}

impl DerefMut for Transaction<'_> {
    fn deref_mut(&mut self) -> &mut Alpm {
        self.0
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        let _ = self.0.trans_release();
    }
}

/// A reason libalpm refused a transaction, copied out of its error, which
/// borrows the handle.
enum Refusal {
    /// `target` has a dependency nothing satisfies. `causing` is the
    /// package whose removal or upgrade broke it, when an installed
    /// package's dependency is what broke.
    Unmet {
        dependency: String,
        target: String,
        causing: Option<String>,
    },
    Conflict {
        package: String,
        with: String,
    },
}

impl Refusal {
    fn into_problem(
        self,
        alpm: &Alpm,
        targets: &BTreeSet<String>,
        removed: &BTreeSet<String>,
    ) -> Problem {
        match self {
            Self::Unmet {
                dependency,
                target,
                causing,
            } => {
                let wanted = Depend::new(dependency.as_str());
                let satisfied = |name: &&String| {
                    let installed = alpm.localdb().pkg(name.as_str());
                    installed.is_ok_and(|installed| satisfied_by(&wanted, installed))
                };
                let removed = removed.iter().find(satisfied).cloned();
                let need = Need {
                    dependency,
                    needed_by: target,
                };
                match removed {
                    Some(removed) => Problem::Needed { removed, need },
                    None => Problem::Unmet {
                        responsible: responsible(
                            alpm,
                            causing.as_deref().unwrap_or(&need.needed_by),
                            targets,
                        ),
                        need,
                    },
                }
            }
            Self::Conflict { package, with } => {
                let mut pair = [package, with];
                let installs = alpm.trans_add();
                if installs.iter().any(|package| package.name() == pair[1]) {
                    // libalpm names two packages that both install in any
                    // order. The one more likely to be in the way comes
                    // last: one installed before, and above all as a
                    // dependency.
                    pair.sort_by_key(|name| {
                        let installed = alpm.localdb().pkg(name.as_str()).ok();
                        installed.map(|installed| installed.reason() == PackageReason::Depend)
                    });
                }
                let [package, with] = pair;
                Problem::Conflict {
                    responsible: responsible(alpm, &package, targets),
                    package,
                    with,
                }
            }
        }
    }
}

/// The targets of the transaction that bring `package` into it: the package
/// itself if it is one, the targets that replace it if it is installed, or
/// else the targets that pull it in as a dependency, however indirectly.
fn responsible(alpm: &Alpm, package: &str, targets: &BTreeSet<String>) -> BTreeSet<String> {
    if targets.contains(package) {
        return BTreeSet::from([package.to_owned()]);
    }
    let transaction = alpm.trans_add();
    let replacers: BTreeSet<String> = transaction
        .iter()
        .filter(|target| targets.contains(target.name()))
        .filter(|target| {
            replaced_installed(alpm, target)
                .iter()
                .any(|replaced| replaced == package)
        })
        .map(|target| target.name().to_owned())
        .collect();
    if !replacers.is_empty() {
        return replacers;
    }
    let mut found = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut queue = vec![package.to_owned()];
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        for dependent in transaction
            .iter()
            .filter(|dependent| brings_in(alpm, dependent, &name))
        {
            let dependent = dependent.name().to_owned();
            if targets.contains(&dependent) {
                found.insert(dependent);
            } else {
                queue.push(dependent);
            }
        }
    }
    found
}

fn describe(
    alpm: &Alpm,
    package: &Package,
    added: &BTreeMap<String, Need>,
) -> Result<PendingUpgrade, Error> {
    let name = package.name();
    let unaccounted = || Error::Unaccounted(name.to_owned());
    let replaces = replaced_installed(alpm, package);
    let change = if let Ok(installed) = alpm.localdb().pkg(name) {
        Change::Upgrade {
            from: installed.version().to_string(),
        }
    } else if let Some(need) = added.get(name) {
        Change::Dependency(need.clone())
    } else if replaces.is_empty() {
        let mut needs = needs_for(alpm, package);
        let asked = needs
            .iter()
            .position(|need| !has_choice(alpm, need, package));
        if needs.is_empty() {
            return Err(unaccounted());
        }
        Change::Dependency(needs.swap_remove(asked.unwrap_or_default()))
    } else {
        Change::Replacement
    };
    Ok(PendingUpgrade {
        name: name.to_owned(),
        version: package.version().to_string(),
        repository: package.db().ok_or_else(unaccounted)?.name().to_owned(),
        build_date: package.build_date(),
        download_size: package.download_size().try_into().unwrap_or_default(),
        size: package.size().try_into().unwrap_or_default(),
        change,
        replaces,
    })
}

fn relations(package: &Package) -> Relations {
    Relations {
        base: package.base().unwrap_or(package.name()).to_owned(),
        groups: package.groups().iter().map(str::to_owned).collect(),
        depends: strings(package.depends()),
        provides: strings(package.provides()),
        conflicts: strings(package.conflicts()),
    }
}

fn installed_build(package: &Package) -> InstalledBuild {
    InstalledBuild {
        version: package.version().to_string(),
        depends: strings(package.depends()),
        provides: strings(package.provides()),
        conflicts: strings(package.conflicts()),
        kernels: kernel_files(package),
    }
}

/// Whether no repository has `package`.
fn is_foreign(alpm: &Alpm, package: &Package) -> bool {
    let syncdbs = alpm.syncdbs();
    syncdbs.iter().all(|db| db.pkg(package.name()).is_err())
}

pub(crate) fn installs_kernel(package: &Package) -> bool {
    package
        .files()
        .files()
        .iter()
        .filter_map(|file| str::from_utf8(file.name()).ok())
        .any(|file| kernel_release(file).is_some())
}

/// The packages of those of `kernels` that an installed package has modules
/// for.
fn modules_for(package: &Package, kernels: &Kernels) -> BTreeSet<String> {
    let files = package.files();
    files
        .files()
        .iter()
        .filter_map(|file| module_release(str::from_utf8(file.name()).ok()?))
        .filter_map(|release| kernels.get(release))
        .cloned()
        .collect()
}

/// What `package`, installed or read from its file, has of kernels.
pub(crate) fn kernel_files(package: &Pkg) -> KernelFiles {
    let files = package.files();
    let paths = || {
        let files = files.files().iter();
        files.filter_map(|file| str::from_utf8(file.name()).ok())
    };
    let kernel = paths().find_map(kernel_release).map(str::to_owned);
    let modules = match kernel {
        Some(_) => BTreeSet::new(),
        None => paths()
            .filter_map(module_release)
            .map(str::to_owned)
            .collect(),
    };
    KernelFiles { kernel, modules }
}

/// The release of the kernel that `path` is a module for, if it is one.
pub(crate) fn module_release(path: &str) -> Option<&str> {
    let (release, module) = path.strip_prefix("usr/lib/modules/")?.split_once('/')?;
    let name = module.rsplit('/').next()?;
    name.contains(".ko").then_some(release)
}

/// The firmware an installed package has, as paths under `/usr/lib/firmware`:
/// none when it has anything else but licenses.
fn firmware(package: &Package) -> Vec<String> {
    let files = package.files();
    files
        .files()
        .iter()
        .map(|file| String::from_utf8_lossy(file.name()))
        .filter(|file| !file.ends_with('/') && !file.starts_with("usr/share/licenses/"))
        .map(|file| Some(file.strip_prefix("usr/lib/firmware/")?.to_owned()))
        .collect::<Option<_>>()
        .unwrap_or_default()
}

pub(crate) fn installed_kernels(localdb: &Db) -> Kernels {
    let mut kernels = Kernels::new();
    for package in localdb.pkgs() {
        let files = package.files();
        let found = files
            .files()
            .iter()
            .filter_map(|file| kernel_release(str::from_utf8(file.name()).ok()?));
        kernels.extend(found.map(|release| (release.to_owned(), package.name().to_owned())));
    }
    kernels
}

/// By its name or by what it provides.
fn satisfied_by(dependency: &Dep, package: &Package) -> bool {
    alpm_utils::depends::satisfies(
        dependency,
        package.name(),
        package.version(),
        package.provides().iter(),
    )
}

fn strings(list: AlpmList<&Dep>) -> Vec<String> {
    list.iter().map(ToString::to_string).collect()
}

/// The release of the kernel that installs `path`, if that is the file in
/// which a kernel names the package it came from,
/// `usr/lib/modules/<release>/pkgbase`, which no other package has.
pub(crate) fn kernel_release(path: &str) -> Option<&str> {
    path.strip_prefix("usr/lib/modules/")
        .and_then(|rest| rest.strip_suffix("/pkgbase"))
        .filter(|release| !release.is_empty() && !release.contains('/'))
}

/// Fails if the transaction removes a package that the plan would not name:
/// one neither among `removed` nor replaced by what installs or by an archived
/// build.
fn account_for_removals(
    alpm: &Alpm,
    installs: &[PendingUpgrade],
    archived: &[Replacement],
    removed: &BTreeSet<String>,
) -> Result<(), Error> {
    match alpm.trans_remove().iter().find(|gone| {
        let name = gone.name();
        !removed.contains(name)
            && !archived
                .iter()
                .any(|replacement| replacement.build.name == name)
            && !installs
                .iter()
                .any(|install| install.replaces.iter().any(|replaced| replaced == name))
    }) {
        Some(gone) => Err(Error::Unaccounted(gone.name().to_owned())),
        None => Ok(()),
    }
}

/// What an archived build answers to, for libalpm to take as installed
/// once the build installed is removed in its favour: its name at its
/// version, and what it provides.
fn answers_for(replacement: &Replacement) -> impl Iterator<Item = Depend> + '_ {
    let build = &replacement.build;
    std::iter::once(format!("{}={}", build.name, build.version))
        .chain(replacement.provides.iter().cloned())
        .map(|answer| Depend::new(answer.as_str()))
}

/// The installed packages that `package` replaces: those its `replaces`
/// names literally, by name and version, as libalpm matches them.
fn replaced_installed(alpm: &Alpm, package: &Package) -> Vec<String> {
    package
        .replaces()
        .iter()
        .filter_map(|replaced| literal_satisfier(alpm.localdb(), replaced))
        .map(|installed| installed.name().to_owned())
        .collect()
}

/// The package in `db` that satisfies `dependency` by its own name and
/// version, not through what it provides. libalpm matches replacements this
/// way but exports no function for it.
fn literal_satisfier<'a>(db: &'a Db, dependency: &Dep) -> Option<&'a Package> {
    db.pkg(dependency.name()).ok().filter(|package| {
        alpm_utils::depends::satisfies_dep(dependency, package.name(), package.version())
    })
}

/// The first repository's build of `package`.
fn offered<'a>(alpm: &'a Alpm, package: &str) -> Option<&'a Package> {
    let mut repositories = alpm.syncdbs().iter();
    repositories.find_map(|db| db.pkg(package).ok())
}

/// The repository packages that satisfy a dependency.
fn satisfiers(alpm: &Alpm, wanted: &Dep) -> Satisfiers {
    let dbs: Vec<&Db> = alpm
        .syncdbs()
        .iter()
        .filter(|db| {
            db.usage()
                .is_ok_and(|usage| usage.intersects(Usage::INSTALL | Usage::UPGRADE))
        })
        .collect();
    let exact = dbs
        .iter()
        .find_map(|db| literal_satisfier(db, wanted))
        .map(|package| package.name().to_owned());
    let mut providers: Vec<String> = Vec::new();
    for package in dbs.iter().flat_map(|db| db.pkgs()) {
        let name = package.name();
        if name != wanted.name()
            && !providers.iter().any(|provider| provider == name)
            && package
                .provides()
                .iter()
                .any(|provided| alpm_utils::depends::satisfies_provide(wanted, provided))
        {
            providers.push(name.to_owned());
        }
    }
    Satisfiers { exact, providers }
}

/// An upgrade to try, as [`PackageManager::attempt`] is asked for it.
struct Trial<'t> {
    ignored: Ignored,
    assumed: Vec<Depend>,
    added: &'t BTreeMap<String, Need>,
    archived: &'t [Replacement],
    removed: &'t BTreeSet<String>,
}

enum Tried {
    Accepted(Vec<PendingUpgrade>),
    Refused(Vec<Problem>),
    /// libalpm chose for a person. `named` would do as well, and come in
    /// whatever is chosen.
    Unasked {
        problems: Vec<Problem>,
        named: BTreeSet<String>,
    },
}

impl Pacman {
    /// Tries `trial` with the packages `settled` named to libalpm beforehand.
    fn try_with(&mut self, trial: &Trial<'_>, settled: &BTreeSet<String>) -> Result<Tried, Error> {
        let Trial {
            added,
            archived,
            removed,
            ..
        } = *trial;
        let mut transaction = Transaction::begin(&mut self.alpm, &trial.ignored, &trial.assumed)?;
        transaction.sysupgrade()?;
        transaction.add(added.keys())?;
        let replaced = archived.iter().map(|replacement| &replacement.build.name);
        transaction.remove(replaced.chain(removed))?;
        let targets: BTreeSet<String> = transaction
            .trans_add()
            .iter()
            .map(|package| package.name().to_owned())
            .collect();
        transaction.add(settled.difference(&targets))?;
        if let Some(refusals) = transaction.prepare()? {
            return Ok(Tried::Refused(
                refusals
                    .into_iter()
                    .map(|refusal| refusal.into_problem(&transaction, &targets, removed))
                    .collect(),
            ));
        }
        let needed = needed_by_targets(&transaction, &targets, &BTreeMap::new());
        if let Some(needless) = settled.iter().find(|name| !needed.contains(*name)) {
            return Err(Error::Unaccounted(needless.clone()));
        }
        let unasked = chosen_unasked(&transaction, &targets);
        if !unasked.is_empty() {
            let named = settling(&transaction, &targets, &unasked);
            let unmet = |(package, need): (String, Need)| Problem::Unmet {
                responsible: responsible(&transaction, &package, &targets),
                need,
            };
            return Ok(Tried::Unasked {
                problems: unasked.into_iter().map(unmet).collect(),
                named,
            });
        }
        let installs = transaction
            .trans_add()
            .iter()
            .map(|package| describe(&transaction, package, added))
            .collect::<Result<Vec<_>, _>>()?;
        account_for_removals(&transaction, &installs, archived, removed)?;
        Ok(Tried::Accepted(installs))
    }
}

/// What libalpm would install without asking, having taken it as the first of
/// several packages that provide what an upgrade needs: each package, and the
/// need.
fn chosen_unasked(alpm: &Alpm, targets: &BTreeSet<String>) -> BTreeMap<String, Need> {
    alpm.trans_add()
        .iter()
        .filter(|package| !targets.contains(package.name()))
        .filter_map(|package| {
            let needs = needs_for(alpm, package);
            let asked = needs.iter().any(|need| !has_choice(alpm, need, package));
            let need = needs.into_iter().next().filter(|_| !asked)?;
            Some((package.name().to_owned(), need))
        })
        .collect()
}

/// The packages that come in without those `unasked`, and do for what they
/// were taken for.
fn settling(
    alpm: &Alpm,
    targets: &BTreeSet<String>,
    unasked: &BTreeMap<String, Need>,
) -> BTreeSet<String> {
    let needed = needed_by_targets(alpm, targets, unasked);
    let wanted: Vec<Depend> = unasked
        .values()
        .map(|need| Depend::new(need.dependency.as_str()))
        .collect();
    alpm.trans_add()
        .iter()
        .filter(|package| !targets.contains(package.name()))
        .filter(|package| needed.contains(package.name()))
        .filter(|package| wanted.iter().any(|wanted| satisfied_by(wanted, package)))
        .map(|package| package.name().to_owned())
        .collect()
}

/// The `targets`, and what they need in turn without those `unasked`.
fn needed_by_targets(
    alpm: &Alpm,
    targets: &BTreeSet<String>,
    unasked: &BTreeMap<String, Need>,
) -> BTreeSet<String> {
    let mut needed = targets.clone();
    let mut others: BTreeMap<&str, Vec<Need>> = alpm
        .trans_add()
        .iter()
        .filter(|package| !targets.contains(package.name()))
        .filter(|package| !unasked.contains_key(package.name()))
        .map(|package| (package.name(), needs_for(alpm, package)))
        .collect();
    loop {
        let before = needed.len();
        others.retain(|name, needs| {
            let is_needed = needs.iter().any(|need| needed.contains(&need.needed_by));
            if is_needed {
                needed.insert((*name).to_owned());
            }
            !is_needed
        });
        if needed.len() == before {
            return needed;
        }
    }
}

/// Whether others than `package` could meet `need` as well.
fn has_choice(alpm: &Alpm, need: &Need, package: &Package) -> bool {
    let wanted = Depend::new(need.dependency.as_str());
    if wanted.name() == package.name() {
        return false;
    }
    let Satisfiers { exact, providers } = satisfiers(alpm, &wanted);
    exact.is_some() || providers.len() > 1
}

/// What others in the transaction need that `package` meets, and nothing that
/// stays installed does.
fn needs_for(alpm: &Alpm, package: &Package) -> Vec<Need> {
    let mut needs = Vec::new();
    for dependent in alpm.trans_add() {
        if dependent.name() == package.name() {
            continue;
        }
        let depends = dependent.depends().iter();
        let met = depends.filter(|dependency| satisfied_by(dependency, package));
        needs.extend(
            met.filter(|dependency| !stays_met(alpm, dependency))
                .map(|dependency| Need {
                    dependency: dependency.to_string(),
                    needed_by: dependent.name().to_owned(),
                }),
        );
    }
    needs
}

/// Whether something installed that the transaction leaves as it is meets
/// `dependency`.
fn stays_met(alpm: &Alpm, dependency: &Dep) -> bool {
    let changes = |name: &str| {
        let mut changing = alpm.trans_add().iter().chain(alpm.trans_remove().iter());
        changing.any(|package| package.name() == name)
    };
    let localdb = alpm.localdb();
    let mut installed = localdb.pkgs().iter();
    installed.any(|package| satisfied_by(dependency, package) && !changes(package.name()))
}

/// Whether `dependent` brings `package` into the transaction.
fn brings_in(alpm: &Alpm, dependent: &Package, package: &str) -> bool {
    dependent.depends().iter().any(|dependency| {
        alpm.trans_add()
            .find_satisfier(dependency.to_string())
            .is_some_and(|satisfier| satisfier.name() == package)
            && !stays_met(alpm, dependency)
    })
}

#[cfg(test)]
mod tests {
    use super::{cache_servers, configured_alpm, kernel_release, link_local_db};
    use alpm::{SigLevel, Usage};
    use pacmanconf::Config;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    #[test]
    fn cache_servers_are_read_with_their_repository() {
        let dir = tempfile::tempdir().unwrap();
        let conf = dir.path().join("pacman.conf");
        fs::write(
            &conf,
            "[options]\n\
             [core]\nCacheServer = http://cache.lan/$repo\nServer = https://m/$repo\n\
             [extra]\nServer = https://m/$repo\n",
        )
        .unwrap();

        assert_eq!(
            cache_servers(&conf),
            [("core".to_owned(), "http://cache.lan/core".to_owned())]
        );
    }

    /// pacman-conf merges a repository's signature level with the global one,
    /// as pacman does, and prints nothing for a level left unset, which
    /// libalpm reads as the global.
    #[test]
    fn libalpm_is_set_up_as_pacman_sets_itself_up() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| format!("{}/{name}", dir.path().display());
        for name in [
            "root", "db", "cache1", "cache2", "hooks1", "hooks2", "gnupg",
        ] {
            fs::create_dir_all(at(name)).unwrap();
        }
        let conf = format!(
            "[options]\nRootDir = {root}/\nDBPath = {db}/\nCacheDir = {c1}/\nCacheDir = {c2}/\n\
             HookDir = {h1}/\nHookDir = {h2}/\nGPGDir = {gpg}/\nLogFile = {log}\n\
             IgnorePkg = editor spellcheck\nIgnoreGroup = gnome\nArchitecture = x86_64 x86_64_v3\n\
             NoUpgrade = etc/fstab\nNoExtract = usr/share/doc/*\nSigLevel = Required DatabaseOptional\n\
             RemoteFileSigLevel = Optional TrustAll\nUseSyslog\nCheckSpace\n\
             DisableDownloadTimeout\nDownloadUser = alpm\nDisableSandboxFilesystem\n\
             [core]\nSigLevel = PackageTrustAll\nServer = https://one.example/core\n\
             Server = https://two.example/core\n\
             [extra]\nUsage = Sync Search\nServer = https://one.example/extra\n\
             [own]\nSigLevel = Never\nServer = file:///srv/local\n",
            root = at("root"),
            db = at("db"),
            c1 = at("cache1"),
            c2 = at("cache2"),
            h1 = at("hooks1"),
            h2 = at("hooks2"),
            gpg = at("gnupg"),
            log = at("pacman.log"),
        );
        let path = at("pacman.conf");
        fs::write(&path, conf).unwrap();
        let config = Config::with_opts(None, Some(&path), None).unwrap();

        let alpm = configured_alpm(&config, Path::new(&at("db"))).unwrap();

        let list = |items: alpm::AlpmList<'_, &str>| -> Vec<String> {
            items.iter().map(str::to_owned).collect()
        };
        assert_eq!(alpm.root(), at("root/"));
        assert_eq!(alpm.dbpath(), at("db/"));
        assert_eq!(list(alpm.cachedirs()), [at("cache1/"), at("cache2/")]);
        assert_eq!(
            list(alpm.hookdirs()),
            [
                at("root/usr/share/libalpm/hooks/"),
                at("hooks1/"),
                at("hooks2/")
            ],
            "the configured hook directories are added to libalpm's own"
        );
        assert_eq!(alpm.gpgdir(), Some(at("gnupg/").as_str()));
        assert_eq!(alpm.logfile(), Some(at("pacman.log").as_str()));
        assert_eq!(list(alpm.ignorepkgs()), ["editor", "spellcheck"]);
        assert_eq!(list(alpm.ignoregroups()), ["gnome"]);
        assert_eq!(list(alpm.architectures()), ["x86_64", "x86_64_v3"]);
        assert_eq!(list(alpm.noupgrades()), ["etc/fstab"]);
        assert_eq!(list(alpm.noextracts()), ["usr/share/doc/*"]);
        let required = SigLevel::PACKAGE | SigLevel::DATABASE | SigLevel::DATABASE_OPTIONAL;
        assert_eq!(alpm.default_siglevel(), required);
        assert_eq!(
            alpm.local_file_siglevel(),
            required,
            "a file level left unset is the default, not checking nothing"
        );
        assert_eq!(
            alpm.remote_file_siglevel(),
            SigLevel::PACKAGE
                | SigLevel::PACKAGE_OPTIONAL
                | SigLevel::PACKAGE_MARGINAL_OK
                | SigLevel::PACKAGE_UNKNOWN_OK
        );
        assert!(alpm.use_syslog());
        assert!(alpm.check_space());
        assert!(alpm.dl_timeout_disabled());
        assert_eq!(alpm.sandbox_user(), Some("alpm"));
        assert!(alpm.sandbox_filesystem_disabled());
        assert!(!alpm.sandbox_syscalls_disabled());

        let repos: Vec<(String, SigLevel, Vec<String>, Usage)> = alpm
            .syncdbs()
            .iter()
            .map(|db| {
                (
                    db.name().to_owned(),
                    db.siglevel(),
                    list(db.servers()),
                    db.usage().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            repos,
            [
                (
                    "core".to_owned(),
                    required | SigLevel::PACKAGE_MARGINAL_OK | SigLevel::PACKAGE_UNKNOWN_OK,
                    vec![
                        "https://one.example/core".to_owned(),
                        "https://two.example/core".to_owned()
                    ],
                    Usage::ALL,
                ),
                (
                    "extra".to_owned(),
                    required,
                    vec!["https://one.example/extra".to_owned()],
                    Usage::SYNC | Usage::SEARCH,
                ),
                (
                    "own".to_owned(),
                    SigLevel::NONE,
                    vec!["file:///srv/local".to_owned()],
                    Usage::ALL,
                ),
            ]
        );
    }

    #[test]
    fn links_the_local_db_and_repairs_a_stale_link() {
        let root = tempfile::tempdir().unwrap();
        let system = root.path().join("system");
        let copy = root.path().join("copy");

        link_local_db(&system, &copy).unwrap();
        assert_eq!(
            fs::read_link(copy.join("local")).unwrap(),
            system.join("local")
        );

        fs::remove_file(copy.join("local")).unwrap();
        symlink("/elsewhere/local", copy.join("local")).unwrap();
        link_local_db(&system, &copy).unwrap();
        link_local_db(&system, &copy).unwrap();
        assert_eq!(
            fs::read_link(copy.join("local")).unwrap(),
            system.join("local")
        );
    }

    #[test]
    fn a_kernel_is_known_by_the_file_naming_its_package() {
        assert_eq!(
            kernel_release("usr/lib/modules/7.3.8-1-cachyos/pkgbase"),
            Some("7.3.8-1-cachyos")
        );
        assert_eq!(
            kernel_release("usr/lib/modules/7.3.8-1-cachyos/vmlinuz"),
            None
        );
        assert_eq!(
            kernel_release("usr/lib/modules/7.3.8-1-cachyos/extra/pkgbase"),
            None
        );
        assert_eq!(kernel_release("usr/lib/modules//pkgbase"), None);
        assert_eq!(kernel_release("usr/share/doc/pkgbase"), None);
    }
}
