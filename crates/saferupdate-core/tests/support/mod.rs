// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! A machine made up for one test: its installed packages and the
//! repositories it upgrades from, written as pacman databases in a temporary
//! directory and read by the real libalpm. Each test states its own, so there
//! are no recorded files to keep up to date.

// Each test file compiles this module, and none uses all of it.
#![allow(dead_code)]

use pacmanconf::{Config, Repository};
use saferupdate_core::apply::{Cancel, Target};
use saferupdate_core::pacman::Pacman;
use saferupdate_core::plan::{
    ArchivedBuild, ForeignEntry, HoldReason, PendingUpgrade, Plan, PlanEntry, Status,
};
use saferupdate_core::planner::{self, Local, Relations};
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{
    Archive, Aur, AurPackage, Downloaded, Flaw, Flaws, Hardware, Issue, KernelFlaw, KnownFlaws,
    News, NewsItem, OpenReports, PackageChange, PciDevice, Release, Releases, Report, Reports,
    Sources, Tracker, Unavailable,
};
use signal_hook::consts::SIGINT;
use signal_hook::iterator::Signals;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead, BufReader, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

/// When every package here was built, unless it says otherwise.
pub const BUILD_DATE: i64 = CREATED - 365 * 86_400;

/// What every package here takes to download.
pub const DOWNLOAD_SIZE: u64 = 4096;

/// Who maintains every package in the AUR here, unless a test says.
pub const MAINTAINER: &str = "maintainer";

/// When every plan here is made, in seconds since the Unix epoch.
pub const CREATED: i64 = 1_766_100_000;

/// A moment `count` days before the plan is made.
pub fn days_ago(count: i64) -> i64 {
    CREATED - count * 86_400
}

const PLAN_SCHEMA: &str = include_str!("../../../../schema/plan.schema.json");

/// A package as its database entry describes it.
#[derive(Clone)]
pub struct Pkg {
    name: String,
    version: String,
    depends: Vec<String>,
    optdepends: Vec<String>,
    dependency: bool,
    provides: Vec<String>,
    conflicts: Vec<String>,
    replaces: Vec<String>,
    groups: Vec<String>,
    base: Option<String>,
    build_date: i64,
    /// When its repository got it, unless as it was built.
    published: Option<i64>,
    install_date: Option<i64>,
    files: Vec<String>,
    contents: Vec<(String, Vec<u8>)>,
    claimed_size: Option<u64>,
    install: Option<String>,
    backup: Vec<String>,
}

/// A package with no relations to any other.
pub fn pkg(name: &str, version: &str) -> Pkg {
    Pkg {
        name: name.to_owned(),
        version: version.to_owned(),
        depends: Vec::new(),
        optdepends: Vec::new(),
        dependency: false,
        provides: Vec::new(),
        conflicts: Vec::new(),
        replaces: Vec::new(),
        groups: Vec::new(),
        base: None,
        build_date: BUILD_DATE,
        published: None,
        install_date: None,
        files: Vec::new(),
        contents: Vec::new(),
        claimed_size: None,
        install: None,
        backup: Vec::new(),
    }
}

impl Pkg {
    pub fn depends(mut self, dependency: &str) -> Self {
        self.depends.push(dependency.to_owned());
        self
    }

    /// A package it can use, when that is installed.
    pub fn optional(mut self, dependency: &str) -> Self {
        self.optdepends.push(dependency.to_owned());
        self
    }

    /// The same package, installed as a dependency of another.
    pub fn pulled_in(mut self) -> Self {
        self.dependency = true;
        self
    }

    pub fn provides(mut self, provision: &str) -> Self {
        self.provides.push(provision.to_owned());
        self
    }

    pub fn conflicts(mut self, conflict: &str) -> Self {
        self.conflicts.push(conflict.to_owned());
        self
    }

    pub fn replaces(mut self, replaced: &str) -> Self {
        self.replaces.push(replaced.to_owned());
        self
    }

    pub fn group(mut self, group: &str) -> Self {
        self.groups.push(group.to_owned());
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The same package as a repository offers it: sync databases carry no
    /// file lists.
    pub fn without_files(mut self) -> Self {
        self.files.clear();
        self
    }

    /// The source package it is built from.
    pub fn base(mut self, base: &str) -> Self {
        self.base = Some(base.to_owned());
        self
    }

    pub fn built(mut self, date: i64) -> Self {
        self.build_date = date;
        self
    }

    /// The same package, which its repository got at `date`.
    pub fn published(mut self, date: i64) -> Self {
        self.published = Some(date);
        self
    }

    /// The header of its entry in its repository's database, whose text is
    /// `desc`.
    fn entry_header(&self, desc: &str) -> tar::Header {
        let mut header = tar::Header::new_ustar();
        header.set_size(desc.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(self.published.unwrap_or(self.build_date).unsigned_abs());
        header.set_cksum();
        header
    }

    /// Installed at `date`, as the local database records it.
    pub fn installed_on(mut self, date: i64) -> Self {
        self.install_date = Some(date);
        self
    }

    /// Installs a kernel, as the file naming its package shows.
    pub fn kernel(mut self) -> Self {
        let release = format!("{}-{}", self.version, self.name);
        self.files = vec![
            "usr/".to_owned(),
            "usr/lib/".to_owned(),
            "usr/lib/modules/".to_owned(),
            format!("usr/lib/modules/{release}/"),
            format!("usr/lib/modules/{release}/pkgbase"),
            format!("usr/lib/modules/{release}/kernel/fs/ext4.ko.zst"),
            format!("usr/lib/modules/{release}/vmlinuz"),
        ];
        self
    }

    /// Installs a module of the kernel `release`.
    pub fn module(mut self, release: &str) -> Self {
        let file = format!(
            "usr/lib/modules/{release}/extramodules/{}.ko.zst",
            self.name
        );
        self.files = vec![file];
        self
    }

    /// A file it installs, besides a file naming its version in
    /// `usr/share/<name>/version`.
    pub fn file(mut self, path: &str, contents: Vec<u8>) -> Self {
        self.contents.push((path.to_owned(), contents));
        self
    }

    /// A file of `bytes` that no compression makes smaller, so that its
    /// download takes time.
    pub fn payload(self, bytes: usize) -> Self {
        let mut state = u32::try_from(bytes % 0xffff_ffff).unwrap() ^ 0x9e37_79b9;
        let noise = (0..bytes)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect();
        let path = format!("usr/share/{}/payload", self.name);
        self.file(&path, noise)
    }

    /// Runs `script` as its install scriptlet, which defines the functions
    /// libalpm calls, such as `pre_upgrade`.
    pub fn scriptlet(mut self, script: &str) -> Self {
        self.install = Some(script.to_owned());
        self
    }

    /// Keeps a person's changes to its file `path`, as a configuration file.
    pub fn backup(mut self, path: &str) -> Self {
        self.backup.push(path.to_owned());
        self
    }

    /// Says it installs `bytes`, whatever it holds.
    pub fn claiming(mut self, bytes: u64) -> Self {
        self.claimed_size = Some(bytes);
        self
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Its file, as a repository serves it.
    pub fn file_name(&self) -> String {
        format!("{}-any.pkg.tar.zst", self.entry())
    }

    /// The files it installs, with their contents.
    fn contents(&self) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<(String, Vec<u8>)> = self
            .files
            .iter()
            .filter(|path| !path.ends_with('/'))
            .map(|path| (path.clone(), self.name.clone().into_bytes()))
            .collect();
        files.push((
            format!("usr/share/{}/version", self.name),
            self.version.clone().into_bytes(),
        ));
        files.extend(self.contents.iter().cloned());
        files
    }

    /// What it says it installs: what its files hold, unless it claims more.
    fn installed_size(&self) -> u64 {
        self.claimed_size.unwrap_or_else(|| {
            self.contents()
                .iter()
                .map(|(_, contents)| contents.len() as u64)
                .sum()
        })
    }

    /// The package file, as makepkg builds it: `.PKGINFO`, then its files.
    pub fn build(&self) -> Vec<u8> {
        let files = self.contents();
        let size = self.installed_size();
        let mut pkginfo = format!(
            "pkgname = {}\npkgbase = {}\npkgver = {}\npkgdesc = a test package\n\
             builddate = {}\npackager = SaferUpdate tests\nsize = {size}\narch = any\n",
            self.name,
            self.base.as_deref().unwrap_or(&self.name),
            self.version,
            self.build_date,
        );
        for (key, values) in [
            ("group", &self.groups),
            ("depend", &self.depends),
            ("provides", &self.provides),
            ("conflict", &self.conflicts),
            ("replaces", &self.replaces),
            ("backup", &self.backup),
        ] {
            for value in values {
                writeln!(pkginfo, "{key} = {value}").unwrap();
            }
        }
        let encoder = zstd::Encoder::new(Vec::new(), 3).unwrap();
        let mut archive = tar::Builder::new(encoder);
        let mut append = |path: &str, contents: &[u8], mode: u32| {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(mode);
            header.set_mtime(u64::try_from(self.build_date).unwrap());
            header.set_cksum();
            archive.append_data(&mut header, path, contents).unwrap();
        };
        append(".PKGINFO", pkginfo.as_bytes(), 0o644);
        if let Some(script) = &self.install {
            append(".INSTALL", script.as_bytes(), 0o644);
        }
        for (path, contents) in &files {
            let executable = path.starts_with("usr/bin/") || path.starts_with("usr/lib/");
            append(path, contents, if executable { 0o755 } else { 0o644 });
        }
        archive.into_inner().unwrap().finish().unwrap()
    }

    fn entry(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }

    /// Its `desc` file, in a sync database when `in_repo` and in the local
    /// one otherwise.
    fn desc(&self, in_repo: bool) -> String {
        self.desc_with(in_repo.then_some((DOWNLOAD_SIZE, self.claimed_size.unwrap_or(0))))
    }

    /// Its `desc` file, in a sync database that gives its download and
    /// installed sizes when `repo` has them, and in the local one otherwise.
    fn desc_with(&self, repo: Option<(u64, u64)>) -> String {
        let mut desc = String::new();
        let mut field = |key: &str, values: &[String]| {
            if !values.is_empty() {
                writeln!(desc, "%{key}%\n{}\n", values.join("\n")).unwrap();
            }
        };
        if let Some((download, installed)) = repo {
            field("FILENAME", &[self.file_name()]);
            field("CSIZE", &[download.to_string()]);
            if installed > 0 {
                field("ISIZE", &[installed.to_string()]);
            }
        }
        field("NAME", std::slice::from_ref(&self.name));
        field("BASE", self.base.as_slice());
        field("VERSION", std::slice::from_ref(&self.version));
        field("ARCH", &["any".to_owned()]);
        field("BUILDDATE", &[self.build_date.to_string()]);
        if repo.is_none() {
            let installed: Vec<String> = self.install_date.iter().map(i64::to_string).collect();
            field("INSTALLDATE", &installed);
            if self.dependency {
                field("REASON", &["1".to_owned()]);
            }
        }
        field("GROUPS", &self.groups);
        field("DEPENDS", &self.depends);
        field("OPTDEPENDS", &self.optdepends);
        field("PROVIDES", &self.provides);
        field("CONFLICTS", &self.conflicts);
        field("REPLACES", &self.replaces);
        desc
    }
}

/// The machine a test plans for.
#[derive(Clone, Default)]
pub struct Machine {
    installed: Vec<Pkg>,
    repos: Vec<(String, Vec<Pkg>)>,
    mirrors: Vec<(String, Vec<Pkg>)>,
    ignored: Vec<String>,
    ignored_groups: Vec<String>,
    kept: Vec<String>,
    local_file_sig_level: Vec<String>,
}

/// What came of planning on a fresh copy of the sync databases.
pub struct FreshCopy {
    pub plan: Plan,
    /// Whether the machine's own sync databases are as they were.
    pub system_sync_unchanged: bool,
    /// Any database lock left behind, in the machine's database path or the
    /// copy's.
    pub locks_left: Vec<PathBuf>,
}

impl Machine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn installed(mut self, packages: impl IntoIterator<Item = Pkg>) -> Self {
        self.installed.extend(packages);
        self
    }

    /// A repository, after those already added in pacman's order.
    pub fn repo(mut self, name: &str, packages: impl IntoIterator<Item = Pkg>) -> Self {
        self.repos
            .push((name.to_owned(), packages.into_iter().collect()));
        self
    }

    /// The same machine, with the date its repositories got `package`.
    pub fn published(mut self, package: &str, date: i64) -> Self {
        for offered in self.repos.iter_mut().flat_map(|(_, packages)| packages) {
            if offered.name == package {
                offered.published = Some(date);
            }
        }
        self
    }

    /// What a repository's mirror offers now, which the machine's own sync
    /// database for it does not have yet.
    pub fn mirror(mut self, repo: &str, packages: impl IntoIterator<Item = Pkg>) -> Self {
        self.mirrors
            .push((repo.to_owned(), packages.into_iter().collect()));
        self
    }

    /// A package pacman's configuration ignores.
    pub fn ignoring(mut self, package: &str) -> Self {
        self.ignored.push(package.to_owned());
        self
    }

    /// A pattern of packages pacman's configuration has it ask before
    /// removing.
    pub fn asking_before_removing(mut self, pattern: &str) -> Self {
        self.kept.push(pattern.to_owned());
        self
    }

    /// A group pacman's configuration ignores.
    pub fn ignoring_group(mut self, group: &str) -> Self {
        self.ignored_groups.push(group.to_owned());
        self
    }

    /// pacman's `LocalFileSigLevel`, as its configuration gives it.
    pub fn local_file_sig_level(mut self, level: &[&str]) -> Self {
        self.local_file_sig_level = names(level);
        self
    }

    /// The plan for this machine, from its own sync databases, by the rules
    /// as shipped, with sources that know of no report, archived build or
    /// release.
    pub fn plan(&self) -> Plan {
        self.plan_with(&Rules::default(), &mut Recorded::default())
    }

    /// The plan for this machine by `rules`, reading `sources`.
    pub fn plan_with(&self, rules: &Rules, sources: &mut Recorded) -> Plan {
        self.plan_settled(rules, sources, &mut Local::default())
    }

    /// The plan for this machine by `rules`, reading `sources`, with what
    /// `local` settles.
    pub fn plan_settled(&self, rules: &Rules, sources: &mut Recorded, local: &mut Local) -> Plan {
        self.plan_at(rules, sources, local, CREATED)
    }

    /// The plan for this machine by `rules`, reading `sources`, with what
    /// `local` settles, made `created` seconds after the Unix epoch.
    pub fn plan_at(
        &self,
        rules: &Rules,
        sources: &mut Recorded,
        local: &mut Local,
        created: i64,
    ) -> Plan {
        let root = tempfile::tempdir().expect("a temporary directory");
        let db_path = root.path().join("db");
        self.write_dbs(&db_path);
        self.write_files(root.path());

        let mut pacman =
            Pacman::open(&self.config(root.path(), &db_path)).expect("libalpm opens the databases");
        checked_plan(&mut pacman, rules, sources, local, created)
    }

    /// The files of the installed packages, under `root`.
    fn write_files(&self, root: &Path) {
        for package in &self.installed {
            for (path, contents) in &package.contents {
                let path = root.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, contents).unwrap();
            }
        }
    }

    /// The plan for this machine from a private copy of its sync databases,
    /// refreshed from its mirrors.
    pub fn plan_on_fresh_copy(&self) -> FreshCopy {
        let root = tempfile::tempdir().expect("a temporary directory");
        let db_path = root.path().join("db");
        let copy = root.path().join("copy");
        let mirror = root.path().join("mirror");
        self.write_dbs(&db_path);
        write_sync_dbs(&mirror, &self.mirrors);
        let mut config = self.config(root.path(), &db_path);
        for repo in &mut config.repos {
            repo.servers = vec![format!("file://{}", mirror.display())];
        }
        let system_sync = read_dir(&db_path.join("sync"));

        let mut pacman =
            Pacman::open_fresh_copy(&config, &copy).expect("the copy is made and refreshed");
        FreshCopy {
            plan: checked_plan(
                &mut pacman,
                &Rules::default(),
                &mut Recorded::default(),
                &mut Local::default(),
                CREATED,
            ),
            system_sync_unchanged: read_dir(&db_path.join("sync")) == system_sync,
            locks_left: [db_path.join("db.lck"), copy.join("db.lck")]
                .into_iter()
                .filter(|lock| lock.exists())
                .collect(),
        }
    }

    fn write_dbs(&self, db_path: &Path) {
        self.write_local_db(db_path);
        write_sync_dbs(&db_path.join("sync"), &self.repos);
    }

    fn config(&self, root: &Path, db_path: &Path) -> Config {
        let mut config = Config::default();
        root.to_str()
            .expect("a UTF-8 path")
            .clone_into(&mut config.root_dir);
        db_path
            .to_str()
            .expect("a UTF-8 path")
            .clone_into(&mut config.db_path);
        config.ignore_pkg.clone_from(&self.ignored);
        config.ignore_group.clone_from(&self.ignored_groups);
        config.hold_pkg.clone_from(&self.kept);
        config
            .local_file_sig_level
            .clone_from(&self.local_file_sig_level);
        config.repos = self
            .repos
            .iter()
            .map(|(name, _)| {
                let mut repo = Repository::default();
                repo.name.clone_from(name);
                repo.usage = vec!["All".to_owned()];
                repo
            })
            .collect();
        config
    }

    fn write_local_db(&self, db_path: &Path) {
        let local = db_path.join("local");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("ALPM_DB_VERSION"), "9\n").unwrap();
        for package in &self.installed {
            let dir = local.join(package.entry());
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("desc"), package.desc(false)).unwrap();
            let files: Vec<&str> = package
                .files
                .iter()
                .chain(package.contents.iter().map(|(path, _)| path))
                .map(String::as_str)
                .collect();
            let files = if files.is_empty() {
                String::new()
            } else {
                format!("%FILES%\n{}\n\n", files.join("\n"))
            };
            fs::write(dir.join("files"), files).unwrap();
        }
    }
}

/// A machine made up in a temporary directory, as pacman's configuration
/// describes it, with its mirrors served over HTTP from the same directory.
pub struct Sandbox {
    pub dir: tempfile::TempDir,
    pub target: Target,
    pub servers: Vec<Server>,
}

impl Sandbox {
    pub fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    /// The root packages install into.
    pub fn root(&self) -> PathBuf {
        self.path("root")
    }

    /// The machine's database path.
    pub fn db(&self) -> PathBuf {
        self.path("db")
    }

    /// The version installed of a package, from the local database.
    pub fn installed(&self, name: &str) -> Option<String> {
        fs::read_dir(self.db().join("local"))
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .find_map(|entry| {
                let version = entry.strip_prefix(name)?.strip_prefix('-')?;
                (version.matches('-').count() == 1).then(|| version.to_owned())
            })
    }

    /// Whether the local database says a package was installed as a
    /// dependency.
    pub fn installed_as_dependency(&self, name: &str) -> bool {
        let version = self.installed(name).expect("it is installed");
        fs::read_to_string(
            self.db()
                .join("local")
                .join(format!("{name}-{version}/desc")),
        )
        .unwrap()
        .contains("%REASON%\n1\n")
    }

    /// Every file in the machine's sync directory, with its contents.
    pub fn system_sync(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        read_dir(&self.db().join("sync"))
    }

    /// Each installed package's name, version and install reason, from the
    /// local database.
    pub fn local_packages(&self) -> Vec<(String, String, String)> {
        let mut packages: Vec<(String, String, String)> = fs::read_dir(self.db().join("local"))
            .unwrap()
            .filter_map(|entry| fs::read_to_string(entry.ok()?.path().join("desc")).ok())
            .map(|desc| {
                let field = |key: &str| {
                    desc.split(&format!("%{key}%\n"))
                        .nth(1)
                        .and_then(|rest| rest.lines().next())
                        .unwrap_or("0")
                        .to_owned()
                };
                (field("NAME"), field("VERSION"), field("REASON"))
            })
            .collect();
        packages.sort();
        packages
    }

    /// What libalpm wrote to pacman's log, each line without its time.
    pub fn alpm_log(&self) -> Vec<String> {
        fs::read_to_string(self.path("pacman.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once("] [ALPM] "))
            .map(|(_, event)| event.to_owned())
            .collect()
    }

    /// Gives the root a shell, busybox's, for scriptlets and hooks, which
    /// libalpm runs inside it. Arch's busybox is linked statically, so it
    /// needs nothing else there. Arch's libalpm runs scriptlets with bash,
    /// which here hands them to that shell: busybox has no bash of its own.
    pub fn with_shell(&self) {
        let busybox = Path::new("/usr/bin/busybox");
        assert!(
            busybox.exists(),
            "scriptlets and hooks here run busybox: pacman -S busybox"
        );
        let bin = self.root().join("usr/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::copy(busybox, bin.join("busybox")).unwrap();
        std::os::unix::fs::symlink("usr/bin", self.root().join("bin")).unwrap();
        std::os::unix::fs::symlink("busybox", bin.join("sh")).unwrap();
        fs::write(bin.join("bash"), "#!/bin/sh\nexec /bin/sh \"$@\"\n").unwrap();
        fs::set_permissions(bin.join("bash"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Puts the hook `text` in pacman's hook directory as `name`.hook.
    pub fn hook(&self, name: &str, text: &str) {
        fs::write(self.path("hooks").join(format!("{name}.hook")), text).unwrap();
    }

    /// Every libalpm lock left, in the machine's database path or the
    /// private copy's.
    pub fn locks_left(&self) -> Vec<PathBuf> {
        [
            self.db().join("db.lck"),
            self.target.databases().join("db.lck"),
        ]
        .into_iter()
        .filter(|lock| lock.exists())
        .collect()
    }
}

impl Machine {
    /// This machine in a sandbox: its installed packages and its own sync
    /// databases written as pacman keeps them, and what its mirrors offer
    /// built as package files and served by `servers`, each a server with
    /// the speed it is held to, if any. `options` go in pacman.conf's
    /// [options].
    pub fn sandbox(&self, servers: &[Option<u64>], options: &[&str]) -> Sandbox {
        let dir = tempfile::tempdir().expect("a temporary directory");
        // libalpm downloads as pacman's DownloadUser, which must reach the
        // cache and the private copy.
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let path = |name: &str| dir.path().join(name);
        self.write_local_db(&path("db"));
        write_sync_dbs(&path("db/sync"), &self.repos);
        for dir in [
            "root",
            "cache",
            "gnupg",
            "hooks",
            "state",
            "power",
            "saferupdate",
        ] {
            fs::create_dir_all(path(dir)).unwrap();
        }
        fs::write(
            path("mountinfo"),
            "25 1 0:25 / / rw,relatime shared:1 - ext4 /dev/root rw\n",
        )
        .unwrap();
        for (repo, packages) in &self.mirrors {
            write_repo(&path("mirror").join(repo), repo, packages);
        }
        let servers: Vec<Server> = servers
            .iter()
            .map(|&speed| Server::start(&path("mirror"), speed))
            .collect();
        let mut conf = format!(
            "[options]\nRootDir = {root}\nDBPath = {db}/\nCacheDir = {cache}/\n\
             LogFile = {log}\nGPGDir = {gnupg}/\nHookDir = {hooks}/\nArchitecture = x86_64\n\
             SigLevel = Never\nDisableSandboxFilesystem\n",
            root = path("root").display(),
            db = path("db").display(),
            cache = path("cache").display(),
            log = path("pacman.log").display(),
            gnupg = path("gnupg").display(),
            hooks = path("hooks").display(),
        );
        // Only root can download as another user: a test run as a person
        // downloads as that person.
        if rustix::process::geteuid().is_root() {
            conf.push_str("DownloadUser = alpm\n");
        }
        for package in &self.ignored {
            writeln!(conf, "IgnorePkg = {package}").unwrap();
        }
        for option in options {
            writeln!(conf, "{option}").unwrap();
        }
        for (repo, _) in &self.mirrors {
            writeln!(conf, "\n[{repo}]").unwrap();
            for server in &servers {
                writeln!(conf, "Server = {}/{repo}", server.url()).unwrap();
            }
        }
        fs::write(path("pacman.conf"), conf).unwrap();
        let target = target_in(dir.path());
        Sandbox {
            dir,
            target,
            servers,
        }
    }
}

/// Where a run finds the machine made up in `dir`.
pub fn target_in(dir: &Path) -> Target {
    let path = |name: &str| dir.join(name);
    Target {
        pacman_conf: path("pacman.conf"),
        state_dir: path("state"),
        cache_dir: path("saferupdate"),
        mountinfo: path("mountinfo"),
        power_supplies: path("power"),
        build_account: "saferupdate-build".to_owned(),
        // Builds run in systemd's sandbox where systemd runs, as in a
        // container started with it, and plainly where it does not.
        sandbox: Path::new("/run/systemd/system").is_dir(),
        aur_git: None,
    }
}

/// Builds each package into `dir` and writes the repository's sync
/// database, `<name>.db`, beside them, giving each file's real size.
pub fn write_repo(dir: &Path, name: &str, packages: &[Pkg]) {
    fs::create_dir_all(dir).unwrap();
    let file = fs::File::create(dir.join(format!("{name}.db"))).unwrap();
    let mut archive = tar::Builder::new(file);
    for package in packages {
        let built = package.build();
        fs::write(dir.join(package.file_name()), &built).unwrap();
        let desc = package.desc_with(Some((built.len() as u64, package.installed_size())));
        archive
            .append_data(
                &mut package.entry_header(&desc),
                format!("{}/desc", package.entry()),
                desc.as_bytes(),
            )
            .unwrap();
    }
    archive.finish().unwrap();
}

/// Passes this process's SIGINT to the run `cancel` stops, as a program
/// running updates must: libalpm raises SIGINT in the process when it
/// loses the download child the run interrupts.
pub fn pass_signals(cancel: Cancel) {
    static CURRENT: Mutex<Option<Cancel>> = Mutex::new(None);
    static LISTENING: OnceLock<()> = OnceLock::new();
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(cancel);
    LISTENING.get_or_init(|| {
        let mut signals = Signals::new([SIGINT]).unwrap();
        thread::spawn(move || {
            for _ in signals.forever() {
                if let Some(cancel) = &*CURRENT.lock().unwrap_or_else(PoisonError::into_inner) {
                    cancel.interrupted();
                }
            }
        });
    });
}

/// A web server for the files in one directory, on this machine, that
/// sends no faster than its speed, in bytes a second, while it has one.
pub struct Server {
    port: u16,
    speed: Arc<AtomicU64>,
    /// How many files it has sent, whole or in part.
    pub sent: Arc<AtomicU64>,
}

impl Server {
    pub fn start(dir: &Path, speed: Option<u64>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let speed = Arc::new(AtomicU64::new(speed.unwrap_or(0)));
        let sent = Arc::new(AtomicU64::new(0));
        let (dir, limit, count) = (dir.to_owned(), Arc::clone(&speed), Arc::clone(&sent));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (dir, limit, count) = (dir.clone(), Arc::clone(&limit), Arc::clone(&count));
                thread::spawn(move || {
                    let _ = serve(stream, &dir, &limit, &count);
                });
            }
        });
        Self { port, speed, sent }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Holds it to `speed` bytes a second from now on, or to none.
    pub fn limit(&self, speed: Option<u64>) {
        self.speed.store(speed.unwrap_or(0), Ordering::Relaxed);
    }
}

fn serve(mut stream: TcpStream, dir: &Path, speed: &AtomicU64, sent: &AtomicU64) -> io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header.trim().is_empty() {
            break;
        }
    }
    let path = request.split_whitespace().nth(1).unwrap_or("/");
    let file = (!path.contains(".."))
        .then(|| fs::read(dir.join(path.trim_start_matches('/'))).ok())
        .flatten();
    let Some(body) = file else {
        return stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    };
    sent.fetch_add(1, Ordering::Relaxed);
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    for chunk in body.chunks(16 * 1024) {
        stream.write_all(chunk)?;
        let micros = (chunk.len() as u64 * 1_000_000).checked_div(speed.load(Ordering::Relaxed));
        if let Some(micros) = micros {
            thread::sleep(Duration::from_micros(micros));
        }
    }
    Ok(())
}

/// Writes each repository as a sync database in `dir`.
fn write_sync_dbs(dir: &Path, repos: &[(String, Vec<Pkg>)]) {
    fs::create_dir_all(dir).unwrap();
    for (name, packages) in repos {
        let file = fs::File::create(dir.join(format!("{name}.db"))).unwrap();
        let mut archive = tar::Builder::new(file);
        for package in packages {
            let desc = package.desc(true);
            archive
                .append_data(
                    &mut package.entry_header(&desc),
                    format!("{}/desc", package.entry()),
                    desc.as_bytes(),
                )
                .unwrap();
        }
        archive.finish().unwrap();
    }
}

/// Every file in a directory, with its contents.
fn read_dir(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let contents = fs::read(&path).unwrap();
            (path, contents)
        })
        .collect()
}

/// The plan, made `created` seconds after the Unix epoch, checked against
/// the plan's schema.
fn checked_plan(
    pacman: &mut Pacman,
    rules: &Rules,
    recorded: &mut Recorded,
    local: &mut Local,
    created: i64,
) -> Plan {
    let created =
        SystemTime::UNIX_EPOCH + Duration::from_secs(created.try_into().expect("a moment since"));
    let plan = planner::plan(pacman, rules, recorded.sources(), local, created)
        .expect("the upgrade can be planned");
    assert_follows_schema(&plan);
    plan
}

/// What the sources answer in a test: the tracker's open issues, the
/// problems reported, the flaws known, the archive's builds, the AUR's packages, the news, the
/// machine's hardware, and GateIron's releases.
#[derive(Default)]
pub struct Recorded {
    pub tracker: RecordedTracker,
    pub reports: RecordedReports,
    pub flaws: RecordedFlaws,
    pub archive: RecordedArchive,
    pub aur: RecordedAur,
    pub news: RecordedNews,
    pub hardware: RecordedHardware,
    pub releases: RecordedReleases,
}

/// The problems reported to Arch and to CachyOS.
#[derive(Default)]
pub struct RecordedReports {
    open: OpenReports,
    /// What changed since each report, by its link; the others cannot be
    /// read.
    changes: BTreeMap<String, Vec<PackageChange>>,
}

/// The security flaws known.
#[derive(Default)]
pub struct RecordedFlaws {
    known: KnownFlaws,
    pub reads: usize,
}

/// GateIron's releases: where GitHub redirects each `releases/latest`
/// address, and each release's files, recorded or served by a web server on
/// this machine in place of GitHub.
#[derive(Default)]
pub struct RecordedReleases {
    /// Each `releases/latest/download/` address, with where GitHub sends it.
    redirects: BTreeMap<String, String>,
    files: BTreeMap<String, Vec<u8>>,
    /// The server with each release's files under GitHub's paths.
    server: Option<String>,
    downloaded: Option<tempfile::TempDir>,
    /// How many files were downloaded.
    pub downloads: usize,
}

impl RecordedReleases {
    /// The packages downloaded that are still kept.
    pub fn kept(&self) -> Vec<PathBuf> {
        let Some(dir) = &self.downloaded else {
            return Vec::new();
        };
        fs::read_dir(dir.path())
            .unwrap()
            .flat_map(|release| fs::read_dir(release.unwrap().path()).unwrap())
            .map(|file| file.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "zst"))
            .collect()
    }
}

#[derive(Default)]
pub struct RecordedAur {
    packages: Vec<AurPackage>,
    down: bool,
    answers_left: Option<usize>,
}

impl RecordedAur {
    /// Whether it answers this question.
    fn answers(&mut self) -> Result<(), Unavailable> {
        let left = self.answers_left.map(|left| left.checked_sub(1));
        if self.down || left == Some(None) {
            return Err(Unavailable::new("the AUR", "offline"));
        }
        self.answers_left = left.flatten();
        Ok(())
    }
}

#[derive(Default)]
pub struct RecordedNews {
    items: BTreeMap<String, Vec<NewsItem>>,
    /// The text of each page, by its address; one not here cannot be read.
    pages: BTreeMap<String, String>,
    down: bool,
    /// How many times a feed was asked for.
    pub reads: usize,
}

#[derive(Default)]
pub struct RecordedHardware {
    devices: Vec<PciDevice>,
    lists: BTreeMap<PathBuf, BTreeSet<u16>>,
}

#[derive(Default)]
pub struct RecordedTracker {
    issues: Vec<Issue>,
    down: bool,
    /// How many times it was asked.
    pub reads: usize,
}

#[derive(Default)]
pub struct RecordedArchive {
    builds: Vec<(ArchivedBuild, Vec<String>)>,
}

impl Recorded {
    pub fn new() -> Self {
        Self::default()
    }

    /// An issue in the tracker, opened now.
    pub fn issue(self, number: u64, title: &str) -> Self {
        self.issue_opened(number, title, days_ago(0))
    }

    /// An open issue in the tracker, opened at `opened`.
    pub fn issue_opened(mut self, number: u64, title: &str, opened: i64) -> Self {
        self.tracker.issues.push(Issue {
            number,
            title: title.to_owned(),
            opened,
        });
        self
    }

    /// A tracker that cannot be read.
    pub fn tracker_down(mut self) -> Self {
        self.tracker.down = true;
        self
    }

    /// An open report that is serious by its label, filed with the source
    /// package `project` at Arch.
    pub fn reported(self, project: &str, title: &str, text: &str, opened: i64) -> Self {
        let link = format!("https://arch.example/{project}/{}", self.next_report());
        self.report(Some(project), title, text, &link, opened)
    }

    /// An open report in CachyOS's list.
    pub fn reported_to_cachyos(self, title: &str, opened: i64) -> Self {
        let link = format!("https://cachyos.example/{}", self.next_report());
        self.report(None, title, "", &link, opened)
    }

    fn next_report(&self) -> usize {
        self.reports.open.reports.len() + 1
    }

    fn report(
        mut self,
        project: Option<&str>,
        title: &str,
        text: &str,
        link: &str,
        opened: i64,
    ) -> Self {
        self.reports.changes.insert(link.to_owned(), Vec::new());
        self.reports.open.reports.push(Report {
            project: project.map(str::to_owned),
            number: self.next_report() as u64,
            title: title.to_owned(),
            versions: Vec::new(),
            text: text.to_owned(),
            link: link.to_owned(),
            opened,
        });
        self
    }

    /// The last report's field for the versions, by line.
    pub fn about_versions(mut self, lines: &[&str]) -> Self {
        let report = self.reports.open.reports.last_mut().expect("a report");
        report.versions = lines.iter().map(|&line| line.to_owned()).collect();
        self
    }

    /// A change made to the package of the last report.
    pub fn changed(mut self, title: &str, made: i64) -> Self {
        let report = self.reports.open.reports.last().expect("a report");
        let changes = self.reports.changes.get_mut(&report.link);
        changes.expect("its changes").push(PackageChange {
            title: title.to_owned(),
            made,
        });
        self
    }

    /// The changes to the packages reported cannot be read.
    pub fn changes_down(mut self) -> Self {
        self.reports.changes.clear();
        self
    }

    /// A list of reports that cannot be read now.
    pub fn reports_down(mut self) -> Self {
        let missing = Unavailable::new("https://arch.example/", "offline");
        self.reports.open.missing.push(missing);
        self
    }

    /// A flaw of `package`'s, from the version `affected` to the one that
    /// `fixed` it.
    pub fn flaw(
        mut self,
        id: &str,
        exploited: bool,
        package: &str,
        affected: &str,
        fixed: &str,
    ) -> Self {
        self.flaws.known.flaws.push(Flaw {
            id: id.to_owned(),
            exploited,
            packages: vec![package.to_owned()],
            affected: affected.to_owned(),
            fixed: fixed.to_owned(),
        });
        self
    }

    /// A flaw of the kernel's under attack, and the kernels without it.
    pub fn kernel_flaw(mut self, id: &str, fixed: &[(&str, Option<&str>)]) -> Self {
        let fixed = fixed
            .iter()
            .map(|(from, before)| ((*from).to_owned(), before.map(str::to_owned)));
        self.flaws.known.kernel.push(KernelFlaw {
            id: id.to_owned(),
            fixed: fixed.collect(),
        });
        self
    }

    /// The lists of flaws cannot be read now.
    pub fn flaws_down(mut self) -> Self {
        let missing = Unavailable::new("https://flaws.example/", "offline");
        self.flaws.known.missing.push(missing);
        self
    }

    /// A build the archive keeps for `repository`, published at `date`, with
    /// what it depends on.
    pub fn archived(
        mut self,
        repository: &str,
        name: &str,
        version: &str,
        date: i64,
        depends: &[&str],
    ) -> Self {
        let build = ArchivedBuild {
            name: name.to_owned(),
            version: version.to_owned(),
            repository: repository.to_owned(),
            url: format!("https://archive.example/{repository}/{name}-{version}-any.pkg.tar.zst"),
            published: date,
            size: None,
        };
        let depends = depends.iter().map(|&depend| depend.to_owned()).collect();
        self.archive.builds.push((build, depends));
        self
    }

    /// A build the archive keeps at `url`, published at `date`.
    pub fn archived_at(mut self, url: &str, repository: &str, package: &Pkg, date: i64) -> Self {
        let build = ArchivedBuild {
            name: package.name.clone(),
            version: package.version.clone(),
            repository: repository.to_owned(),
            url: url.to_owned(),
            published: date,
            size: None,
        };
        self.archive.builds.push((build, package.depends.clone()));
        self
    }

    /// The sources as the planner reads them.
    pub fn sources(&mut self) -> Sources<'_> {
        Sources {
            tracker: &mut self.tracker,
            reports: &mut self.reports,
            flaws: &mut self.flaws,
            archive: &mut self.archive,
            aur: &mut self.aur,
            news: &mut self.news,
            hardware: &mut self.hardware,
            releases: &mut self.releases,
        }
    }

    /// GitHub sending `latest`, an address under `releases/latest/download/`,
    /// to `location`, as recorded from GitHub.
    pub fn redirect(mut self, latest: &str, location: &str) -> Self {
        self.releases
            .redirects
            .insert(latest.to_owned(), location.to_owned());
        self
    }

    /// A release's file at `url`.
    pub fn release_file(mut self, url: &str, contents: Vec<u8>) -> Self {
        self.releases.files.insert(url.to_owned(), contents);
        self
    }

    /// The releases' files served by the web server at `server`, under the
    /// paths GitHub has them at.
    pub fn releases_served_by(mut self, server: &str) -> Self {
        self.releases.server = Some(server.to_owned());
        self
    }

    /// The AUR's answers, recorded from its RPC interface.
    pub fn aur_answers(mut self, json: &str) -> Self {
        #[derive(serde::Deserialize)]
        struct Answer {
            results: Vec<AurPackage>,
        }
        let answer: Answer = serde_json::from_str(json).expect("a recorded answer");
        self.aur.packages.extend(answer.results);
        self
    }

    /// A package the AUR has, built here unless it needs nothing to build,
    /// maintained by [`MAINTAINER`].
    pub fn in_aur(mut self, name: &str, version: &str, depends: &[&str], make: &[&str]) -> Self {
        let list = |items: &[&str]| items.iter().map(|&item| item.to_owned()).collect();
        self.aur.packages.push(AurPackage {
            name: name.to_owned(),
            package_base: name.to_owned(),
            version: version.to_owned(),
            depends: list(depends),
            make_depends: list(make),
            check_depends: Vec::new(),
            provides: Vec::new(),
            maintainer: Some(MAINTAINER.to_owned()),
            comaintainers: BTreeSet::new(),
            last_modified: 0,
            out_of_date: None,
            num_votes: 0,
            popularity: 0.0,
        });
        self
    }

    /// The package `name` the AUR has, with `names` as its co-maintainers.
    pub fn comaintained_by(mut self, name: &str, names: &[&str]) -> Self {
        let package = self
            .aur
            .packages
            .iter_mut()
            .find(|package| package.name == name);
        package.expect("a package the AUR has").comaintainers =
            names.iter().map(|&name| name.to_owned()).collect();
        self
    }

    /// The package `name` the AUR has, maintained by `maintainer`, or
    /// orphaned.
    pub fn maintained_by(mut self, name: &str, maintainer: Option<&str>) -> Self {
        let package = self
            .aur
            .packages
            .iter_mut()
            .find(|package| package.name == name);
        package.expect("a package the AUR has").maintainer = maintainer.map(str::to_owned);
        self
    }

    /// The package `name` the AUR has, flagged out of date since `since`.
    pub fn flagged(mut self, name: &str, since: i64) -> Self {
        let package = self
            .aur
            .packages
            .iter_mut()
            .find(|package| package.name == name);
        package.expect("a package the AUR has").out_of_date = Some(since);
        self
    }

    /// The package `name` the AUR has, with `votes` votes and as popular.
    pub fn voted_for(mut self, name: &str, votes: u64) -> Self {
        let package = self
            .aur
            .packages
            .iter_mut()
            .find(|package| package.name == name)
            .expect("a package the AUR has");
        package.num_votes = votes;
        package.popularity = f64::from(u32::try_from(votes).expect("a few votes")) / 10.0;
        self
    }

    /// The package `name` the AUR has, its build last pushed `at`.
    pub fn pushed(mut self, name: &str, at: i64) -> Self {
        let package = self
            .aur
            .packages
            .iter_mut()
            .find(|package| package.name == name);
        package.expect("a package the AUR has").last_modified = at;
        self
    }

    /// The package `name` the AUR deleted.
    pub fn deleted_from_aur(mut self, name: &str) -> Self {
        self.aur.packages.retain(|package| package.name != name);
        self
    }

    /// The package `name` the AUR has, which also provides `provide`.
    pub fn providing(mut self, name: &str, provide: &str) -> Self {
        let package = self
            .aur
            .packages
            .iter_mut()
            .find(|package| package.name == name);
        package
            .expect("a package the AUR has")
            .provides
            .push(provide.to_owned());
        self
    }

    /// The AUR answers `count` questions, then no more, as when it goes
    /// down partway through a plan.
    pub fn aur_answers_only(mut self, count: usize) -> Self {
        self.aur.answers_left = Some(count);
        self
    }

    /// The package `name` the AUR has, built from the source package
    /// `base`.
    pub fn based_on(mut self, name: &str, base: &str) -> Self {
        let package = self
            .aur
            .packages
            .iter_mut()
            .find(|package| package.name == name);
        base.clone_into(&mut package.expect("a package the AUR has").package_base);
        self
    }

    /// An AUR that cannot be read.
    pub fn aur_down(mut self) -> Self {
        self.aur.down = true;
        self
    }

    /// The items of the feed at `url`.
    pub fn feed(mut self, url: &str, items: Vec<NewsItem>) -> Self {
        self.news.items.insert(url.to_owned(), items);
        self
    }

    /// The text of the page at `url`.
    pub fn page(mut self, url: &str, text: &str) -> Self {
        self.news.pages.insert(url.to_owned(), text.to_owned());
        self
    }

    /// News that cannot be read.
    pub fn news_down(mut self) -> Self {
        self.news.down = true;
        self
    }

    /// A device on the machine's PCI bus.
    pub fn device(mut self, vendor: u16, device: u16, class: u32) -> Self {
        self.hardware.devices.push(PciDevice {
            vendor,
            device,
            class,
        });
        self
    }

    /// The device IDs listed in the file at `path`.
    pub fn device_list(mut self, path: &str, ids: &[u16]) -> Self {
        self.hardware
            .lists
            .insert(PathBuf::from(path), ids.iter().copied().collect());
        self
    }
}

impl Tracker for RecordedTracker {
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
        self.reads += 1;
        if self.down {
            return Err(Unavailable::new("the tracker", "offline"));
        }
        Ok(self.issues.clone())
    }
}

impl Reports for RecordedReports {
    fn open_reports(&mut self) -> OpenReports {
        self.open.clone()
    }

    fn changes_since(&mut self, report: &Report) -> Result<Vec<PackageChange>, Unavailable> {
        self.changes
            .get(&report.link)
            .cloned()
            .ok_or_else(|| Unavailable::new(&report.link, "offline"))
    }
}

impl Flaws for RecordedFlaws {
    fn known_flaws(&mut self) -> KnownFlaws {
        self.reads += 1;
        self.known.clone()
    }
}

impl Archive for RecordedArchive {
    fn builds(
        &mut self,
        repository: &str,
        package: &str,
    ) -> Result<Vec<ArchivedBuild>, Unavailable> {
        Ok(self
            .builds
            .iter()
            .map(|(build, _)| build)
            .filter(|build| build.repository == repository && build.name == package)
            .cloned()
            .collect())
    }

    fn relations(&mut self, build: &ArchivedBuild) -> Result<Relations, Unavailable> {
        self.builds
            .iter()
            .find(|(kept, _)| kept == build)
            .map(|(_, depends)| Relations {
                base: build.name.clone(),
                depends: depends.clone(),
                ..Relations::default()
            })
            .ok_or_else(|| Unavailable::new(&build.url, "not in the archive"))
    }
}

impl Aur for RecordedAur {
    fn info(&mut self, names: &[String]) -> Result<Vec<AurPackage>, Unavailable> {
        self.answers()?;
        Ok(self
            .packages
            .iter()
            .filter(|package| names.contains(&package.name))
            .cloned()
            .collect())
    }

    fn providers(&mut self, name: &str) -> Result<Vec<AurPackage>, Unavailable> {
        self.answers()?;
        Ok(self
            .packages
            .iter()
            .filter(|package| {
                package
                    .provides
                    .iter()
                    .any(|provide| provide.split(['<', '>', '=']).next() == Some(name))
            })
            .cloned()
            .collect())
    }

    fn srcinfo(&mut self, base: &str) -> Result<Option<String>, Unavailable> {
        Err(Unavailable::new(base, "not recorded"))
    }
}

impl News for RecordedNews {
    fn items(&mut self, url: &str) -> Result<Vec<NewsItem>, Unavailable> {
        self.reads += 1;
        if self.down {
            return Err(Unavailable::new(url, "offline"));
        }
        Ok(self.items.get(url).cloned().unwrap_or_default())
    }

    fn page(&mut self, url: &str) -> Result<String, Unavailable> {
        self.pages
            .get(url)
            .cloned()
            .ok_or_else(|| Unavailable::new(url, "offline"))
    }
}

impl Hardware for RecordedHardware {
    fn pci_devices(&mut self) -> Vec<PciDevice> {
        self.devices.clone()
    }

    fn device_list(&mut self, path: &Path) -> Option<BTreeSet<u16>> {
        self.lists.get(path).cloned()
    }
}

impl Releases for RecordedReleases {
    fn latest(&mut self, latest: &str) -> Result<Release, Unavailable> {
        let location = self
            .redirects
            .get(latest)
            .ok_or_else(|| Unavailable::new(latest, "offline"))?;
        Release::from_redirect(latest, location)
            .ok_or_else(|| Unavailable::new(latest, "not a release"))
    }

    fn download(&mut self, release: &Release) -> Result<Downloaded, Unavailable> {
        let dir = match &mut self.downloaded {
            Some(dir) => dir.path().to_owned(),
            slot @ None => slot.insert(tempfile::tempdir().unwrap()).path().to_owned(),
        };
        let name = release.url.rsplit('/').next().unwrap();
        let file = dir.join(&release.tag).join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut fetch = |url: &str, path: &Path| match self.fetch(url) {
            Some(contents) => {
                self.downloads += 1;
                fs::write(path, contents).unwrap();
                true
            }
            None => false,
        };
        if !fetch(&release.url, &file) {
            return Err(Unavailable::new(&release.url, "not found"));
        }
        // As GitHubReleases keeps it: not where libalpm would look.
        let signature = file.with_file_name(format!("{name}.signature"));
        let signed = fetch(&format!("{}.sig", release.url), &signature);
        Ok(Downloaded {
            file,
            signature: signed.then_some(signature),
        })
    }

    fn keeps(&self, release: &Release) -> bool {
        let kept = self.kept();
        kept.iter().any(|file| {
            let name = release.url.rsplit('/').next();
            file.parent().unwrap().ends_with(&release.tag)
                && file.file_name().unwrap().to_str() == name
        })
    }
}

impl RecordedReleases {
    /// What is at `url`: recorded, or from the server under the same path.
    fn fetch(&self, url: &str) -> Option<Vec<u8>> {
        let Some(server) = &self.server else {
            return self.files.get(url).cloned();
        };
        let path = url.strip_prefix("https://github.com")?;
        let address = server.strip_prefix("http://")?;
        let mut stream = TcpStream::connect(address).ok()?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        )
        .ok()?;
        let mut answer = Vec::new();
        io::Read::read_to_end(&mut stream, &mut answer).ok()?;
        let end = answer.windows(4).position(|window| window == b"\r\n\r\n")?;
        answer
            .starts_with(b"HTTP/1.1 200 ")
            .then(|| answer.split_off(end + 4))
    }
}

/// Signs files as GateIron signs its releases, with a key made for one
/// test, which it forgets afterwards.
pub struct Signer {
    home: tempfile::TempDir,
    /// The public key, armored, as the rules take it.
    pub key: String,
    /// The moment it signs at, when not now.
    at: Option<&'static str>,
}

impl Signer {
    pub fn new() -> Self {
        Self::made(None, "never")
    }

    /// A signer whose key expired long ago, and signed while it was valid.
    pub fn expired() -> Self {
        Self::made(Some("20200101T120000"), "1d")
    }

    fn made(at: Option<&'static str>, expires: &str) -> Self {
        let mut signer = Self {
            home: tempfile::tempdir().unwrap(),
            key: String::new(),
            at,
        };
        signer.gpg(&[
            "--quick-gen-key",
            "GateIron Releases Test",
            "ed25519",
            "sign",
            expires,
        ]);
        signer.key = String::from_utf8(signer.gpg(&["--armor", "--export"])).unwrap();
        signer
    }

    /// The detached signature of `contents`.
    pub fn sign(&self, contents: &[u8]) -> Vec<u8> {
        let file = self.home.path().join("signed");
        fs::write(&file, contents).unwrap();
        let signature = self.home.path().join("signed.sig");
        let _ = fs::remove_file(&signature);
        self.gpg(&[
            "--detach-sign",
            "--output",
            signature.to_str().unwrap(),
            file.to_str().unwrap(),
        ]);
        fs::read(signature).unwrap()
    }

    /// The rules as shipped, with this key as GateIron's.
    pub fn rules(&self) -> Rules {
        rules_with(&format!("[gateiron]\nkeys = '''\n{}'''\n", self.key))
    }

    fn gpg(&self, args: &[&str]) -> Vec<u8> {
        let output = Command::new("gpg")
            .arg("--homedir")
            .arg(self.home.path())
            .args(["--batch", "--pinentry-mode", "loopback", "--passphrase", ""])
            .args(self.at.iter().flat_map(|at| ["--faked-system-time", at]))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "gpg {args:?}");
        output.stdout
    }
}

impl Drop for Signer {
    fn drop(&mut self) {
        // gpg leaves its agent running for the home it was given.
        let _ = Command::new("gpgconf")
            .arg("--homedir")
            .arg(self.home.path())
            .args(["--kill", "all"])
            .status();
    }
}

/// The rules as shipped, with `overrides` as `/etc/saferupdate.conf`.
pub fn rules_with(overrides: &str) -> Rules {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saferupdate.conf");
    fs::write(&path, overrides).unwrap();
    Rules::with_overrides(&path).unwrap()
}

fn assert_follows_schema(plan: &Plan) {
    let schema: serde_json::Value = serde_json::from_str(PLAN_SCHEMA).expect("the schema is JSON");
    let validator = jsonschema::validator_for(&schema).expect("the schema is a valid schema");
    let json = serde_json::to_value(plan).expect("the plan serializes");
    if let Err(error) = validator.validate(&json) {
        panic!("the plan does not follow its schema: {error}\n{json:#}");
    }
    // What only planning reads is not written, so the plan is compared as
    // written.
    let read: Plan = serde_json::from_value(json.clone()).expect("the plan reads back");
    assert_eq!(
        serde_json::to_value(read).unwrap(),
        json,
        "the plan reads back as written"
    );
}

pub fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// A foreign update in the plan, failing if it is not there.
#[track_caller]
pub fn foreign<'p>(plan: &'p Plan, name: &str) -> &'p ForeignEntry {
    plan.foreign()
        .iter()
        .find(|entry| entry.update.name == name)
        .unwrap_or_else(|| {
            panic!(
                "{name} should be in the plan, which has {:?}",
                plan.foreign()
            )
        })
}

/// What installs for a package, failing if it waits or is not in the plan.
#[track_caller]
pub fn installs<'p>(plan: &'p Plan, name: &str) -> &'p PendingUpgrade {
    match plan.package(name) {
        Some(PlanEntry {
            package,
            status: Status::Install,
            ..
        }) => package,
        other => panic!("{name} should install, but the plan has {other:?}"),
    }
}

/// Why a package waits, failing if it installs or is not in the plan.
#[track_caller]
pub fn holds<'p>(plan: &'p Plan, name: &str) -> &'p HoldReason {
    match plan.package(name) {
        Some(PlanEntry {
            status: Status::Hold { reason },
            ..
        }) => reason,
        other => panic!("{name} should wait, but the plan has {other:?}"),
    }
}
