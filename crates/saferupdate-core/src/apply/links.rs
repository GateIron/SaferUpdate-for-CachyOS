// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The library check: a program does not start when a library it links is
//! gone, or lacks a version node or a symbol the program was built with, and
//! its package seldom says which build of the library it needs. A whole
//! upgrade never meets this, as a repository's packages are built against
//! one another. One that holds some of them back can, on either side: what
//! installs may need the build held back, and what is held back may need the
//! build replaced.
//!
//! The check reads the programs and libraries of both from their files, and
//! finds what each would lack once the update is done. It leaves out what
//! the machine lacks already, and a library built to be loaded by a program
//! that has the rest of its symbols. The modules of a language are read only
//! by the version of it they are installed for, which is checked the same
//! way.

use crate::Error;
use crate::elf::Object;
use crate::language::{LANGUAGES, series};
use crate::learned::LearnedNeed;
use alpm::{Alpm, vercmp};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{self, AtomicUsize};
use std::thread;

/// The largest ELF file read whole.
const MAX_ELF: u64 = 1024 * 1024 * 1024;

/// How many packages are read at once: each may hold one [`MAX_ELF`] in
/// memory.
const READERS: usize = 4;

/// What a package that installs, or one that stays, would lack once the
/// update is done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unprovided {
    /// The file that needs it, as its package installs it.
    pub file: String,
    /// What it needs: a library, a version node or symbol of one, or a
    /// version of a language.
    pub needs: String,
    /// What its package would have said it needs, had it said so.
    pub learned: LearnedNeed,
}

impl fmt::Display for Unprovided {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (in {}) needs {}, which the update would not leave installed",
            self.file, self.learned.package, self.needs
        )
    }
}

/// A package that installs, from its file.
#[derive(Clone, Debug)]
pub(super) struct Installing {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) path: PathBuf,
    /// The names of what it says it needs.
    pub(super) depends: Vec<String>,
    /// Whether it was built elsewhere than the repositories, against
    /// libraries that may be newer than any they have.
    pub(super) built_elsewhere: bool,
}

/// What is installed before the update, as far as the check reads it.
#[derive(Debug, Default)]
pub(super) struct Installed {
    root: PathBuf,
    /// The version of each package.
    versions: BTreeMap<String, String>,
    /// The names of what each package says it needs.
    depends: HashMap<String, Vec<String>>,
    /// The packages that provide each name.
    providers: HashMap<String, Vec<String>>,
    /// The package of each file in the loader's own directories.
    owners: HashMap<String, String>,
    /// The files of each package that is held back.
    held: BTreeMap<String, Vec<String>>,
}

impl Installed {
    /// What `alpm` has installed, where `held` names the packages held
    /// back.
    pub(super) fn read(alpm: &Alpm, held: &BTreeSet<&str>) -> Self {
        let mut installed = Self {
            root: PathBuf::from(alpm.root()),
            ..Self::default()
        };
        let names = |list: alpm::AlpmList<'_, &alpm::Dep>| -> Vec<String> {
            list.iter().map(|named| named.name().to_owned()).collect()
        };
        for package in alpm.localdb().pkgs() {
            let name = package.name().to_owned();
            for provided in names(package.provides()) {
                let providers = installed.providers.entry(provided).or_default();
                providers.push(name.clone());
            }
            installed.depends.insert(name, names(package.depends()));
            let files = package.files();
            let files = files
                .files()
                .iter()
                .map(|file| String::from_utf8_lossy(file.name()));
            let kept: Vec<String> = if held.contains(package.name()) {
                files.map(std::borrow::Cow::into_owned).collect()
            } else {
                files
                    .filter(|file| library_directory(file).is_some())
                    .map(std::borrow::Cow::into_owned)
                    .collect()
            };
            installed.add(
                package.name(),
                package.version().as_str(),
                kept,
                held.contains(package.name()),
            );
        }
        installed
    }

    fn add(&mut self, name: &str, version: &str, files: Vec<String>, held: bool) {
        self.versions.insert(name.to_owned(), version.to_owned());
        self.owners.extend(
            files
                .iter()
                .filter(|file| library_directory(file).is_some())
                .map(|file| (file.clone(), name.to_owned())),
        );
        if held {
            self.held.insert(name.to_owned(), files);
        }
    }

    /// The ELF file at `path`, relative to the root, if it is one.
    fn object(&self, path: &str) -> Option<Object> {
        let path = self.root.join(path);
        let file = File::open(path).ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.len() > MAX_ELF {
            return None;
        }
        Object::read(&elf_data(file).ok()??)
    }
}

/// Whether libraries of 64 or of 32 bits are in the directory `file` is
/// in, if it is one the loader looks in.
fn library_directory(file: &str) -> Option<bool> {
    let (directory, _) = file.rsplit_once('/')?;
    match directory {
        "usr/lib" => Some(true),
        "usr/lib32" => Some(false),
        _ => None,
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// The path that the link at `path` leads to, relative to the root as
/// `path` is.
fn led_to(path: &str, target: &Path) -> String {
    let from = if target.is_absolute() { "" } else { path };
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    let target = target.to_string_lossy();
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// Where the loader finds the library `soname`.
fn library_path(soname: &str, is_64: bool) -> String {
    let directory = if is_64 { "usr/lib" } else { "usr/lib32" };
    format!("{directory}/{soname}")
}

/// The whole of `file` if it is an ELF file.
fn elf_data(mut file: impl Read) -> io::Result<Option<Vec<u8>>> {
    const ELF: [u8; 4] = [0x7f, b'E', b'L', b'F'];
    let mut data = Vec::new();
    (&mut file).take(4).read_to_end(&mut data)?;
    if data != ELF {
        return Ok(None);
    }
    file.read_to_end(&mut data)?;
    Ok(Some(data))
}

/// The files of one package that the check reads.
#[derive(Default)]
struct Contents {
    objects: Vec<(String, Arc<Object>)>,
    /// The links it has, each with the path it leads to.
    links: HashMap<String, String>,
    /// A file of each version of a language it has modules for, by the
    /// language's place in [`LANGUAGES`].
    modules: BTreeMap<(usize, String), String>,
}

impl Contents {
    fn note_module(&mut self, file: &str) {
        for (language, spoken) in LANGUAGES.iter().enumerate() {
            if let Some(version) = spoken.version_of(file) {
                self.modules
                    .entry((language, version.to_owned()))
                    .or_insert_with(|| file.to_owned());
            }
        }
    }

    /// Reads a package's file: one compressed with zstd, as every package
    /// is now. Any other has none.
    fn of_package(path: &Path) -> io::Result<Self> {
        const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
        let mut contents = Self::default();
        let mut file = File::open(path)?;
        let mut magic = [0; 4];
        if file.read_exact(&mut magic).is_err() || magic != ZSTD {
            return Ok(contents);
        }
        let mut archive = tar::Archive::new(zstd::Decoder::new((&magic[..]).chain(file))?);
        for entry in archive.entries()? {
            let entry = entry?;
            let path = entry.path()?.to_string_lossy().into_owned();
            contents.note_module(&path);
            let kind = entry.header().entry_type();
            if (kind.is_symlink() || kind.is_hard_link())
                && let Some(target) = entry.link_name()?
            {
                // A hard link names a file of the package by its whole path.
                let from = if kind.is_symlink() { &path } else { "" };
                contents.links.insert(path.clone(), led_to(from, &target));
            }
            if !entry.header().entry_type().is_file() || entry.size() > MAX_ELF {
                continue;
            }
            if let Some(object) = elf_data(entry)?.and_then(|data| Object::read(&data)) {
                contents.objects.push((path, Arc::new(object)));
            }
        }
        Ok(contents)
    }

    /// Reads the files of a package installed.
    fn of_installed(files: &[String], installed: &Installed) -> Self {
        let mut contents = Self::default();
        for file in files.iter().filter(|file| !file.ends_with('/')) {
            contents.note_module(file);
            if let Some(object) = installed.object(file) {
                contents.objects.push((file.clone(), Arc::new(object)));
            }
        }
        contents
    }

    /// The ELF file that `link` leads to, through others if it does.
    fn through(&self, link: &str) -> Option<&Arc<Object>> {
        let mut path = self.links.get(link)?;
        // One that leads back to itself leads nowhere.
        for _ in 0..self.links.len() {
            match self.links.get(path) {
                Some(next) => path = next,
                None => break,
            }
        }
        let (_, object) = self.objects.iter().find(|(file, _)| file == path)?;
        Some(object)
    }

    /// The library `soname` the package has itself, wherever it keeps it.
    fn library(&self, soname: &str, is_64: bool) -> Option<&Arc<Object>> {
        let named = |(path, object): &&(String, Arc<Object>)| {
            object.is_64 == is_64
                && (object.soname.as_deref() == Some(soname) || file_name(path) == soname)
        };
        self.objects.iter().find(named).map(|(_, object)| object)
    }
}

/// What `read` reads of each of `packages`, several at once.
fn read_each<P: Sync>(
    packages: &[P],
    read: impl Fn(&P) -> Result<Contents, Error> + Sync,
) -> Result<Vec<Contents>, Error> {
    let next = AtomicUsize::new(0);
    let read_some = || {
        let mut some = Vec::new();
        loop {
            let index = next.fetch_add(1, atomic::Ordering::Relaxed);
            let Some(package) = packages.get(index) else {
                return Ok(some);
            };
            some.push((index, read(package)?));
        }
    };
    let mut contents: Vec<(usize, Contents)> = Vec::with_capacity(packages.len());
    thread::scope(|scope| {
        let readers: Vec<_> = (0..READERS).map(|_| scope.spawn(read_some)).collect();
        for reader in readers {
            match reader.join() {
                Ok(some) => contents.extend(some?),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        Ok::<_, Error>(())
    })?;
    contents.sort_by_key(|(index, _)| *index);
    Ok(contents.into_iter().map(|(_, contents)| contents).collect())
}

/// Before the update, or after it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum When {
    Now,
    After,
}

/// What the loader finds for a soname.
#[derive(Clone, Default)]
struct Library {
    object: Option<Arc<Object>>,
    /// The package it is from; or, when it is gone, was from.
    owner: Option<String>,
}

/// A library's soname, and whether it is of 64 bits.
type Soname = (String, bool);

/// The libraries installed before the update and after it.
struct World<'a> {
    installed: &'a Installed,
    /// The version of each package that installs.
    installing: BTreeMap<&'a str, &'a str>,
    /// The names of what each of those says it needs.
    depends: BTreeMap<&'a str, &'a [String]>,
    /// The packages the update removes.
    removed: &'a BTreeSet<&'a str>,
    /// The libraries that install.
    libraries: HashMap<Soname, Library>,
    /// Those installed, as they are read.
    read: RefCell<HashMap<Soname, Option<Arc<Object>>>>,
}

impl World<'_> {
    fn library(&self, soname: &str, is_64: bool, when: When) -> Library {
        let key = (soname.to_owned(), is_64);
        if when == When::After
            && let Some(library) = self.libraries.get(&key)
        {
            return library.clone();
        }
        let path = library_path(soname, is_64);
        let owner = self.installed.owners.get(&path).cloned();
        let goes = when == When::After
            && owner.as_deref().is_some_and(|owner| {
                self.installing.contains_key(owner) || self.removed.contains(owner)
            });
        let object = if goes {
            None
        } else {
            let mut read = self.read.borrow_mut();
            read.entry(key)
                .or_insert_with(|| self.installed.object(&path).map(Arc::new))
                .clone()
        };
        Library { object, owner }
    }

    /// Every library the loader loads with `object`, a file of the package
    /// with `contents`, or none when one of them is not found.
    fn loaded_with(
        &self,
        object: &Object,
        contents: &Contents,
        when: When,
    ) -> Option<Vec<Library>> {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut queue: Vec<String> = object.links.clone();
        let mut loaded = Vec::new();
        while let Some(soname) = queue.pop() {
            if !seen.insert(soname.clone()) {
                continue;
            }
            let library = match contents.library(&soname, object.is_64) {
                Some(own) => Library {
                    object: Some(Arc::clone(own)),
                    owner: None,
                },
                None => self.library(&soname, object.is_64, when),
            };
            queue.extend(library.object.as_ref()?.links.iter().cloned());
            loaded.push(library);
        }
        Some(loaded)
    }

    /// The version of `package` once the update is done.
    fn version_after(&self, package: &str) -> Option<&str> {
        self.installing
            .get(package)
            .copied()
            .or_else(|| self.version_now(package))
    }

    fn version_now(&self, package: &str) -> Option<&str> {
        self.installed.versions.get(package).map(String::as_str)
    }

    fn is_held(&self, package: &str) -> bool {
        self.installed.held.contains_key(package)
    }

    /// The packages held back that `package` needs, by what it and those
    /// between say they need.
    fn held_under(&self, package: &str) -> BTreeSet<&str> {
        let mut seen = BTreeSet::from([package]);
        let mut queue = vec![package];
        let mut held = BTreeSet::new();
        while let Some(package) = queue.pop() {
            if let Some((package, _)) = self.installed.held.get_key_value(package) {
                held.insert(package.as_str());
            }
            let installing = self.depends.get(package).copied();
            let depends =
                installing.or_else(|| self.installed.depends.get(package).map(Vec::as_slice));
            for name in depends.into_iter().flatten() {
                let providers = self.installed.providers.get(name).into_iter().flatten();
                let found = providers.chain([name]).map(String::as_str);
                queue.extend(found.filter(|name| seen.insert(name)));
            }
        }
        held
    }

    /// The installed package with another version of the library `soname`,
    /// if one has any.
    fn other_version(&self, soname: &str, is_64: bool) -> Option<&str> {
        let (stem, _) = soname.split_once(".so.")?;
        let prefix = library_path(&format!("{stem}.so."), is_64);
        self.installed
            .owners
            .iter()
            .find(|(path, _)| path.starts_with(&prefix))
            .map(|(_, owner)| owner.as_str())
    }
}

/// What `packages`, which install, and the packages held back would lack
/// once the update that also removes `removed` is done, each with what
/// would have kept the update from it.
pub(super) fn check(
    packages: &[Installing],
    removed: &BTreeSet<&str>,
    installed: &Installed,
) -> Result<Vec<Unprovided>, Error> {
    if installed.held.is_empty() && !packages.iter().any(|package| package.built_elsewhere) {
        return Ok(Vec::new());
    }
    let contents = read_each(packages, |package| {
        Contents::of_package(&package.path).map_err(|source| Error::Unreadable {
            path: package.path.clone(),
            source,
        })
    })?;
    let world = World {
        installed,
        installing: packages
            .iter()
            .map(|package| (package.name.as_str(), package.version.as_str()))
            .collect(),
        depends: packages
            .iter()
            .map(|package| (package.name.as_str(), package.depends.as_slice()))
            .collect(),
        removed,
        libraries: libraries(packages, &contents),
        read: RefCell::default(),
    };
    let mut found = Vec::new();
    for (package, contents) in packages.iter().zip(&contents) {
        if !installed.held.is_empty() || package.built_elsewhere {
            found.extend(lacked_by_installing(&world, package, contents));
        }
    }
    let held: Vec<(&String, &Vec<String>)> = installed
        .held
        .iter()
        .filter(|(name, _)| !removed.contains(name.as_str()))
        .collect();
    let contents = read_each(&held, |(_, files)| {
        Ok(Contents::of_installed(files, installed))
    })?;
    for ((name, _), contents) in held.into_iter().zip(&contents) {
        found.extend(lacked_by_held(&world, name, contents));
    }
    Ok(found)
}

/// The libraries `packages` install where the loader looks, by what a
/// program that links them names.
fn libraries(packages: &[Installing], contents: &[Contents]) -> HashMap<Soname, Library> {
    let mut libraries = HashMap::new();
    for (package, contents) in packages.iter().zip(contents) {
        let mut add = |path: &str, object: &Arc<Object>| {
            if library_directory(path) != Some(object.is_64) {
                return;
            }
            for soname in [Some(file_name(path)), object.soname.as_deref()] {
                let library = Library {
                    object: Some(Arc::clone(object)),
                    owner: Some(package.name.clone()),
                };
                libraries.extend(soname.map(|soname| ((soname.to_owned(), object.is_64), library)));
            }
        };
        for (path, object) in &contents.objects {
            add(path, object);
        }
        for link in contents.links.keys() {
            if let Some(object) = contents.through(link) {
                add(link, object);
            }
        }
    }
    libraries
}

/// What the files of `package`, which installs, would lack: each needs a
/// newer build of the library's package than the update leaves, or the
/// build it replaces.
fn lacked_by_installing(
    world: &World<'_>,
    package: &Installing,
    contents: &Contents,
) -> Vec<Unprovided> {
    let mut found = Found::new(&package.name, &package.version);
    for (path, object) in &contents.objects {
        let before = world.installed.object(path).or_else(|| {
            let soname = object.soname.as_deref()?;
            let path = library_path(soname, object.is_64);
            (world.installed.owners.get(&path)? == &package.name)
                .then(|| world.installed.object(&path))?
        });
        let lacked_already = |soname: &str, node: Option<&String>| {
            before.as_ref().is_some_and(|before| {
                let needed = match node {
                    Some(node) => before.needs.get(soname).is_some_and(|n| n.contains(node)),
                    None => before.links.iter().any(|link| link == soname),
                };
                let library = world.library(soname, object.is_64, When::Now).object;
                needed
                    && match (node, library) {
                        (Some(node), Some(library)) => !library.nodes.contains(node),
                        (_, library) => library.is_none(),
                    }
            })
        };
        // Any other file may do without, as a plugin for a package that is
        // only recommended.
        let must_start = || {
            before.as_ref().map_or(object.program, |before| {
                world.loaded_with(before, contents, When::Now).is_some()
            })
        };
        let known = found.needs.len();
        for soname in &object.links {
            if contents.library(soname, object.is_64).is_some() {
                continue;
            }
            let library = world.library(soname, object.is_64, When::After);
            let Some(provided) = library.object else {
                if lacked_already(soname, None) {
                    continue;
                }
                if let Some(owner) = library.owner {
                    // The update replaces the build that has it.
                    if let Some(version) = world.installing.get(owner.as_str()) {
                        found.add(path, soname, format!("{owner}<{version}"));
                    }
                } else if let Some(owner) = world.other_version(soname, object.is_64) {
                    found.newer(world, path, soname, owner);
                } else if must_start() {
                    // New with a build held back, whichever that is.
                    for owner in world.held_under(&package.name) {
                        found.newer(world, path, soname, owner);
                    }
                    if package.built_elsewhere {
                        found.add(path, soname, soname.clone());
                    }
                }
                continue;
            };
            let Some(owner) = &library.owner else {
                continue;
            };
            let missing = object
                .needs
                .get(soname)
                .into_iter()
                .flatten()
                .filter(|_| !provided.nodes.is_empty())
                .find(|node| {
                    !provided.nodes.contains(*node) && !lacked_already(soname, Some(node))
                });
            if let Some(node) = missing {
                found.newer(world, path, &format!("{node} of {soname}"), owner);
            }
        }
        if found.needs.len() > known {
            continue;
        }
        if let Some((symbol, owners)) =
            unresolved(world, package, contents, object, before.as_ref())
        {
            for owner in owners {
                found.newer(world, path, &format!("{symbol} of {owner}"), &owner);
            }
        }
    }
    for ((language, version), file) in &contents.modules {
        let spoken = LANGUAGES[*language].package;
        let Some(after) = world.version_after(spoken).and_then(series) else {
            continue;
        };
        let newer = vercmp(version.as_str(), after.as_str()) == Ordering::Greater;
        if newer && world.version_now(&package.name) != Some(&package.version) {
            found.newer(world, file, &format!("{spoken} {version}"), spoken);
        }
    }
    found.needs
}

/// A symbol `object`, from a package that installs, would find in none of
/// its libraries, and the packages a newer build of which may have it.
/// Asked only of a file whose build installed finds all of its own, or of
/// a program new to the machine: any other may leave some to the program
/// that loads it.
fn unresolved(
    world: &World<'_>,
    package: &Installing,
    contents: &Contents,
    object: &Object,
    before: Option<&Object>,
) -> Option<(String, BTreeSet<String>)> {
    let loaded = world.loaded_with(object, contents, When::After)?;
    let held: BTreeSet<&String> = loaded
        .iter()
        .filter_map(|library| library.owner.as_ref())
        .filter(|owner| world.is_held(owner))
        .collect();
    if held.is_empty() && !package.built_elsewhere {
        return None;
    }
    let (symbol, library) = object
        .uses
        .iter()
        .find(|(symbol, _)| !loaded.iter().any(|library| provides(library, symbol)))?;
    let resolved = |before: &Object| {
        world
            .loaded_with(before, contents, When::Now)
            .is_some_and(|loaded| {
                before
                    .uses
                    .keys()
                    .all(|symbol| loaded.iter().any(|library| provides(library, symbol)))
            })
    };
    if !before.map_or(object.program, resolved) {
        return None;
    }
    // The library the symbol names is the one to have it; without that, any
    // of those held back may, or else the first that says nothing of its
    // versions, as every library that does names itself.
    let named = library
        .as_ref()
        .and_then(|soname| world.library(soname, object.is_64, When::After).owner);
    let owners = if let Some(owner) = named {
        BTreeSet::from([owner])
    } else if held.is_empty() {
        object
            .links
            .iter()
            .map(|soname| world.library(soname, object.is_64, When::After))
            .find(|library| {
                library
                    .object
                    .as_ref()
                    .is_some_and(|object| object.nodes.is_empty())
            })
            .and_then(|library| library.owner)
            .into_iter()
            .collect()
    } else {
        held.into_iter().cloned().collect()
    };
    Some((symbol.clone(), owners))
}

fn provides(library: &Library, symbol: &str) -> bool {
    library
        .object
        .as_ref()
        .is_some_and(|object| object.defines(symbol))
}

/// What the files of `package`, installed and held back, have now and would
/// lack: each needs the build the update replaces.
fn lacked_by_held(world: &World<'_>, package: &str, contents: &Contents) -> Vec<Unprovided> {
    let Some(version) = world.version_now(package) else {
        return Vec::new();
    };
    let mut found = Found::new(package, version);
    for (path, object) in &contents.objects {
        let mut replaced = Vec::new();
        for library in world
            .loaded_with(object, contents, When::Now)
            .unwrap_or_default()
        {
            if let Some(owner) = &library.owner
                && let Some(version) = world.installing.get(owner.as_str())
            {
                replaced.push((library, *version));
            }
        }
        if replaced.is_empty() {
            continue;
        }
        let after = world.loaded_with(object, contents, When::After);
        for (library, version) in replaced {
            let (Some(owner), Some(before)) = (&library.owner, &library.object) else {
                continue;
            };
            let soname = object.links.iter().find(|soname| {
                let now = world.library(soname, object.is_64, When::Now).object;
                now.is_some_and(|now| Arc::ptr_eq(&now, before))
            });
            let lacks = soname.and_then(|soname| {
                let Some(now) = world.library(soname, object.is_64, When::After).object else {
                    return Some(soname.clone());
                };
                let nodes = object.needs.get(soname).into_iter().flatten();
                nodes
                    .filter(|_| !now.nodes.is_empty())
                    .find(|node| before.nodes.contains(*node) && !now.nodes.contains(*node))
                    .map(|node| format!("{node} of {soname}"))
            });
            let lacks = lacks.or_else(|| {
                let after = after.as_ref()?;
                object
                    .uses
                    .keys()
                    .find(|symbol| {
                        before.defines(symbol)
                            && !after.iter().any(|library| provides(library, symbol))
                    })
                    .map(|symbol| format!("{symbol} of {owner}"))
            });
            if let Some(lacks) = lacks {
                found.add(path, &lacks, format!("{owner}<{version}"));
            }
        }
    }
    for ((language, version), file) in &contents.modules {
        let spoken = LANGUAGES[*language].package;
        let now = world.version_now(spoken).and_then(series);
        if let Some(installing) = world.installing.get(spoken)
            && now.as_ref() == Some(version)
            && series(installing) != now
        {
            let needs = format!("{spoken} {version}");
            found.add(file, &needs, format!("{spoken}<{installing}"));
        }
    }
    found.needs
}

/// What is found of one package, each dependency once.
struct Found<'p> {
    package: &'p str,
    version: &'p str,
    needs: Vec<Unprovided>,
}

impl<'p> Found<'p> {
    fn new(package: &'p str, version: &'p str) -> Self {
        Self {
            package,
            version,
            needs: Vec::new(),
        }
    }

    /// Notes that `file` needs `needs`, which only a newer build of `owner`
    /// than the update leaves may have.
    fn newer(&mut self, world: &World<'_>, file: &str, needs: &str, owner: &str) {
        if let Some(version) = world.version_after(owner) {
            self.add(file, needs, format!("{owner}>{version}"));
        }
    }

    fn add(&mut self, file: &str, needs: &str, dependency: String) {
        if self
            .needs
            .iter()
            .any(|known| known.learned.dependency == dependency)
        {
            return;
        }
        self.needs.push(Unprovided {
            file: file.to_owned(),
            needs: needs.to_owned(),
            learned: LearnedNeed {
                package: self.package.to_owned(),
                version: self.version.to_owned(),
                dependency,
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Installed, Installing, check};
    use std::collections::BTreeSet;
    use std::fmt::Write as _;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    /// Packages compiled here, in a directory of their own, and the root of
    /// a machine with some of them installed.
    struct Bench {
        dir: tempfile::TempDir,
        installed: Installed,
        installing: Vec<Installing>,
    }

    /// A file of a package: its path, and what is in it, or "->" and the
    /// file it links to, or "=>" and the one it is a hard link to.
    type Contents<'f> = (&'f str, Vec<u8>);

    impl Bench {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let installed = Installed {
                root: dir.path().join("root"),
                ..Installed::default()
            };
            let mut bench = Self {
                dir,
                installed,
                installing: Vec::new(),
            };
            let libc = ["usr/lib/libc.so.6", "usr/lib/ld-linux-x86-64.so.2"];
            let libc = libc.map(|file| (file, fs::read(format!("/{file}")).unwrap()));
            bench.install("glibc", "2-1", false, &libc);
            bench
        }

        fn compile(&self, source: &str, map: &str, args: &[&str]) -> Vec<u8> {
            let path = self.dir.path();
            fs::write(path.join("source.c"), source).unwrap();
            fs::write(path.join("versions.map"), map).unwrap();
            let status = Command::new("cc")
                .args(["-o", "out", "source.c"])
                .args(args)
                .current_dir(path)
                .status()
                .unwrap();
            assert!(status.success(), "cc {args:?}");
            fs::read(path.join("out")).unwrap()
        }

        /// The library `soname`, with the functions in `nodes`, each under
        /// its version node: none when that is empty.
        fn library(&self, soname: &str, nodes: &[(&str, &str)]) -> Vec<u8> {
            let mut source = String::new();
            let mut map = String::new();
            for (node, function) in nodes {
                writeln!(source, "int {function}(void) {{ return 1; }}").unwrap();
                writeln!(map, "{node} {{ {function}; }};").unwrap();
            }
            let soname = format!("-Wl,-soname,{soname}");
            let mut args = vec!["-shared", "-fPIC", soname.as_str()];
            if nodes.iter().all(|(node, _)| !node.is_empty()) {
                args.push("-Wl,--version-script=versions.map");
            }
            self.compile(&source, &map, &args)
        }

        /// A file calling `function` from the library `library`: a program,
        /// or with `args`, another.
        fn caller(&self, function: &str, library: &[u8], args: &[&str]) -> Vec<u8> {
            fs::write(self.dir.path().join("linked.so"), library).unwrap();
            let main = if args.is_empty() { "main" } else { "caller" };
            let source =
                format!("int {function}(void); int {main}(void) {{ return {function}(); }}");
            self.compile(&source, "", &[args, &["linked.so"]].concat())
        }

        fn install(&mut self, name: &str, version: &str, held: bool, files: &[Contents<'_>]) {
            for (path, data) in files {
                let path = self.installed.root.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, data).unwrap();
            }
            let files = files.iter().map(|(path, _)| (*path).to_owned()).collect();
            self.installed.add(name, version, files, held);
        }

        /// Has the package `name`, installed, need `needed`.
        fn needs(&mut self, name: &str, needed: &str) {
            let depends = self.installed.depends.entry(name.to_owned()).or_default();
            depends.push(needed.to_owned());
        }

        fn installing(&mut self, name: &str, version: &str, files: &[Contents<'_>]) {
            let path = self.package(name, files);
            self.installing.push(Installing {
                name: name.to_owned(),
                version: version.to_owned(),
                path,
                depends: Vec::new(),
                built_elsewhere: false,
            });
        }

        fn package(&self, name: &str, files: &[Contents<'_>]) -> PathBuf {
            let path = self.dir.path().join(format!("{name}.pkg.tar.zst"));
            let encoder = zstd::Encoder::new(fs::File::create(&path).unwrap(), 0).unwrap();
            let mut archive = tar::Builder::new(encoder);
            for (installed, data) in files {
                let mut header = tar::Header::new_gnu();
                let linked = [
                    (tar::EntryType::Symlink, data.strip_prefix(b"->")),
                    (tar::EntryType::Link, data.strip_prefix(b"=>")),
                ];
                if let Some((kind, target)) = linked
                    .into_iter()
                    .find_map(|(kind, target)| Some((kind, target?)))
                {
                    header.set_entry_type(kind);
                    header.set_size(0);
                    let target = std::str::from_utf8(target).unwrap();
                    archive.append_link(&mut header, installed, target).unwrap();
                    continue;
                }
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                archive
                    .append_data(&mut header, installed, data.as_slice())
                    .unwrap();
            }
            archive.into_inner().unwrap().finish().unwrap();
            path
        }

        /// What the check finds, each as "package version: dependency, for
        /// what".
        fn found(&self) -> Vec<String> {
            check(&self.installing, &BTreeSet::new(), &self.installed)
                .unwrap()
                .into_iter()
                .map(|lacked| {
                    let learned = lacked.learned;
                    format!(
                        "{} {}: {}, for {}",
                        learned.package, learned.version, learned.dependency, lacked.needs
                    )
                })
                .collect()
        }
    }

    const LIBRARY: &str = "usr/lib/libthing.so.1";

    #[test]
    fn a_program_built_with_a_newer_library_than_stays_needs_it() {
        let mut bench = Bench::new();
        let old = bench.library("libthing.so.1", &[("THING_1", "old")]);
        let new = bench.library("libthing.so.1", &[("THING_1", "old"), ("THING_2", "new")]);
        let program = bench.caller("new", &new, &[]);
        let before = bench.caller("old", &old, &[]);
        bench.install("thing", "1-1", true, &[(LIBRARY, old)]);
        bench.install("app", "1-1", false, &[("usr/bin/app", before)]);
        bench.installing("app", "2-1", &[("usr/bin/app", program)]);

        assert_eq!(
            bench.found(),
            ["app 2-1: thing>1-1, for THING_2 of libthing.so.1"]
        );
    }

    #[test]
    fn a_program_installing_with_its_library_needs_nothing() {
        let mut bench = Bench::new();
        let old = bench.library("libthing.so.1", &[("THING_1", "old")]);
        let new = bench.library("libthing.so.1", &[("THING_1", "old"), ("THING_2", "new")]);
        let program = bench.caller("new", &new, &[]);
        bench.install("thing", "1-1", false, &[(LIBRARY, old)]);
        bench.install("other", "1-1", true, &[]);
        bench.installing("thing", "2-1", &[(LIBRARY, new)]);
        bench.installing("app", "2-1", &[("usr/bin/app", program)]);

        assert_eq!(bench.found(), [""; 0]);
    }

    /// As one built with a newer KDE Frameworks, whose libraries do not
    /// version their symbols.
    #[test]
    fn a_program_that_uses_a_symbol_only_the_newer_library_has_needs_it() {
        let mut bench = Bench::new();
        let old = bench.library("libthing.so.1", &[("", "old")]);
        let new = bench.library("libthing.so.1", &[("", "old"), ("", "new")]);
        let program = bench.caller("new", &new, &[]);
        bench.install("thing", "1-1", true, &[(LIBRARY, old)]);
        bench.installing("app", "2-1", &[("usr/bin/app", program)]);

        assert_eq!(bench.found(), ["app 2-1: thing>1-1, for new of thing"]);
    }

    /// A plugin takes what it does not link from the program that loads it.
    #[test]
    fn a_plugin_is_held_to_its_symbols_only_when_it_found_them_all_before() {
        let shared = ["-shared", "-fPIC"];
        for (function, needs) in [("old", 1), ("the_program_has_this", 0)] {
            let mut bench = Bench::new();
            let old = bench.library("libthing.so.1", &[("", "old")]);
            let new = bench.library("libthing.so.1", &[("", "old"), ("", "new")]);
            let before = bench.caller(function, &old, &shared);
            let plugin = bench.caller("new", &new, &shared);
            bench.install("thing", "1-1", true, &[(LIBRARY, old)]);
            let path = "usr/lib/app/plugin.so";
            bench.install("app", "1-1", false, &[(path, before)]);
            bench.installing("app", "2-1", &[(path, plugin)]);

            assert_eq!(bench.found().len(), needs, "{:?}", bench.found());
        }
    }

    #[test]
    fn what_is_held_back_keeps_the_library_it_links() {
        for (soname, functions) in [
            ("libthing.so.2", ["old", "new"]),
            ("libthing.so.1", ["a", "b"]),
        ] {
            let mut bench = Bench::new();
            let old = bench.library("libthing.so.1", &[("", "old")]);
            let new = bench.library(soname, &functions.map(|function| ("", function)));
            let app = bench.caller("old", &old, &[]);
            bench.install("thing", "1-1", false, &[(LIBRARY, old)]);
            bench.install("app", "1-1", true, &[("usr/bin/app", app)]);
            let path = format!("usr/lib/{soname}");
            bench.installing("thing", "2-1", &[(path.as_str(), new)]);

            let found = bench.found();
            assert_eq!(found.len(), 1);
            assert!(found[0].starts_with("app 1-1: thing<2-1"), "{found:?}");
        }
    }

    /// `thing` held back would bring the library, which no package has yet.
    #[test]
    fn a_library_new_with_a_build_held_back_is_found_missing() {
        for through in [None, Some("meta")] {
            let mut bench = Bench::new();
            let extra = bench.library("libextra.so.1", &[("", "extra")]);
            let program = bench.caller("extra", &extra, &[]);
            bench.install("thing", "1-1", true, &[]);
            bench.install("other", "1-1", true, &[]);
            bench.installing("app", "2-1", &[("usr/bin/app", program)]);
            assert_eq!(bench.found(), [""; 0], "nothing it needs is held back");

            bench.installing[0].depends = vec![through.unwrap_or("thing").to_owned()];
            bench.needs("meta", "thing");

            assert_eq!(bench.found(), ["app 2-1: thing>1-1, for libextra.so.1"]);
        }
    }

    #[test]
    fn a_new_plugin_may_lack_the_library_of_a_package_only_recommended() {
        let mut bench = Bench::new();
        let extra = bench.library("libextra.so.1", &[("", "extra")]);
        let plugin = bench.caller("extra", &extra, &["-shared", "-fPIC"]);
        bench.install("thing", "1-1", true, &[]);
        bench.installing("app", "2-1", &[("usr/lib/app/plugin.so", plugin)]);
        bench.installing[0].depends = vec!["thing".to_owned()];

        assert_eq!(bench.found(), [""; 0]);
    }

    /// As SaferUpdate's own release, beside which nothing is held back.
    #[test]
    fn a_release_built_elsewhere_needs_a_library_nothing_has() {
        let mut bench = Bench::new();
        let extra = bench.library("libextra.so.1", &[("", "extra")]);
        let program = bench.caller("extra", &extra, &[]);
        bench.installing("app", "2-1", &[("usr/bin/app", program)]);
        bench.installing[0].built_elsewhere = true;

        assert_eq!(bench.found(), ["app 2-1: libextra.so.1, for libextra.so.1"]);
    }

    #[test]
    fn what_the_machine_lacks_already_is_let_be() {
        let mut bench = Bench::new();
        let old = bench.library("libthing.so.1", &[("THING_1", "old")]);
        let new = bench.library("libthing.so.1", &[("THING_1", "old"), ("THING_2", "new")]);
        let program = bench.caller("new", &new, &["-Wl,-z,lazy", "-nostartfiles", "-shared"]);
        bench.install("thing", "1-1", true, &[(LIBRARY, old)]);
        let path = "usr/lib/app/plugin.so";
        bench.install("app", "1-1", false, &[(path, program.clone())]);
        bench.installing("app", "2-1", &[(path, program)]);

        assert_eq!(bench.found(), [""; 0]);
    }

    #[test]
    fn a_library_the_package_brings_itself_is_let_be() {
        let mut bench = Bench::new();
        let old = bench.library("libthing.so.1", &[("THING_1", "old")]);
        let new = bench.library("libthing.so.1", &[("THING_1", "old"), ("THING_2", "new")]);
        let program = bench.caller("new", &new, &[]);
        bench.install("thing", "1-1", true, &[(LIBRARY, old)]);
        let files = [("opt/app/app", program), ("opt/app/lib/libthing.so.1", new)];
        bench.installing("app", "2-1", &files);

        assert_eq!(bench.found(), [""; 0]);
    }

    #[test]
    fn modules_need_the_language_they_are_installed_for() {
        let module = |version: &str| format!("usr/lib/python{version}/site-packages/six.py");
        let mut bench = Bench::new();
        bench.install("python", "3.13.5-1", true, &[]);
        bench.installing("python-six", "2-1", &[(&module("3.14"), Vec::new())]);
        assert_eq!(
            bench.found(),
            ["python-six 2-1: python>3.13.5-1, for python 3.14"]
        );

        let mut bench = Bench::new();
        bench.install("python", "3.13.5-1", false, &[]);
        bench.install("python-six", "1-1", true, &[(&module("3.13"), Vec::new())]);
        bench.installing("python", "3.14.1-1", &[]);
        assert_eq!(
            bench.found(),
            ["python-six 1-1: python<3.14.1-1, for python 3.13"]
        );
    }

    #[test]
    fn a_library_is_found_through_a_link_to_it() {
        let mut bench = Bench::new();
        let library = bench.library("", &[("", "old")]);
        let app = bench.caller("old", &library, &[]);
        bench.install(
            "thing",
            "1-1",
            false,
            &[("usr/lib/linked.so", library.clone())],
        );
        bench.install("app", "1-1", true, &[("usr/bin/app", app)]);
        bench.installing("thing", "2-1", &[("usr/lib/libthing.so.1.2", library)]);
        assert_eq!(bench.found().len(), 1);

        let library = bench.library("", &[("", "old")]);
        let files = [
            ("usr/lib/linked.so", b"->linked.so.1".to_vec()),
            ("usr/lib/linked.so.1", b"->thing/libthing.so.1".to_vec()),
            (
                "usr/lib/thing/libthing.so.1",
                b"->../thing2/libthing.so.1.2".to_vec(),
            ),
            ("usr/lib/thing2/libthing.so.1.2", library),
        ];
        bench.installing[0].path = bench.package("thing", &files);
        assert_eq!(bench.found(), [""; 0]);

        let library = bench.library("", &[("", "old")]);
        let files = [
            ("usr/lib/linked.so.1.2", library),
            ("usr/lib/linked.so", b"=>usr/lib/linked.so.1.2".to_vec()),
        ];
        bench.installing[0].path = bench.package("thing", &files);
        assert_eq!(bench.found(), [""; 0]);
    }

    /// Nothing is read when no part of a repository's upgrade is held back.
    #[test]
    fn a_whole_upgrade_is_not_read() {
        let mut bench = Bench::new();
        bench.installing("app", "2-1", &[]);
        fs::remove_file(&bench.installing[0].path).unwrap();
        assert_eq!(bench.found(), [""; 0]);

        bench.installing[0].built_elsewhere = true;
        assert!(check(&bench.installing, &BTreeSet::new(), &bench.installed).is_err());
    }
}
