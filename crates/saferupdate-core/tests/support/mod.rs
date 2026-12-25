// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! A machine made up for one test: its installed packages and the
//! repositories it upgrades from, written as pacman databases in a temporary
//! directory and read by the real libalpm. Each test states its own, so there
//! are no recorded files to keep up to date.

// Each test file compiles this module, and none uses all of it.
#![allow(dead_code)]

use pacmanconf::{Config, Repository};
use saferupdate_core::pacman::Pacman;
use saferupdate_core::plan::{
    ArchivedBuild, ForeignUpdate, HoldReason, PendingUpgrade, Plan, PlanEntry, Status,
};
use saferupdate_core::planner::{self, Relations};
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{
    Archive, History, Issue, Published, Sources, Tracker, Unavailable,
};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// When every package here was built, unless it says otherwise.
pub const BUILD_DATE: i64 = 1_766_000_000;

/// What every package here takes to download.
pub const DOWNLOAD_SIZE: u64 = 4096;

/// When every plan here is made, in seconds since the Unix epoch.
pub const CREATED: u64 = 1_766_100_000;

/// A moment `count` days before the plan is made.
pub fn days_ago(count: i64) -> i64 {
    i64::try_from(CREATED).unwrap() - count * 86_400
}

const PLAN_SCHEMA: &str = include_str!("../../../../schema/plan.schema.json");

/// A package as its database entry describes it.
#[derive(Clone)]
pub struct Pkg {
    name: String,
    version: String,
    depends: Vec<String>,
    provides: Vec<String>,
    conflicts: Vec<String>,
    replaces: Vec<String>,
    groups: Vec<String>,
    base: Option<String>,
    build_date: i64,
    files: Vec<String>,
}

/// A package with no relations to any other.
pub fn pkg(name: &str, version: &str) -> Pkg {
    Pkg {
        name: name.to_owned(),
        version: version.to_owned(),
        depends: Vec::new(),
        provides: Vec::new(),
        conflicts: Vec::new(),
        replaces: Vec::new(),
        groups: Vec::new(),
        base: None,
        build_date: BUILD_DATE,
        files: Vec::new(),
    }
}

impl Pkg {
    pub fn depends(mut self, dependency: &str) -> Self {
        self.depends.push(dependency.to_owned());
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

    /// Installs a kernel, as the file naming its package shows.
    pub fn kernel(mut self) -> Self {
        let release = format!("{}-{}", self.version, self.name);
        self.files = vec![
            "usr/".to_owned(),
            "usr/lib/".to_owned(),
            "usr/lib/modules/".to_owned(),
            format!("usr/lib/modules/{release}/"),
            format!("usr/lib/modules/{release}/pkgbase"),
            format!("usr/lib/modules/{release}/vmlinuz"),
        ];
        self
    }

    fn entry(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }

    /// Its `desc` file, in a sync database when `in_repo` and in the local
    /// one otherwise.
    fn desc(&self, in_repo: bool) -> String {
        let mut desc = String::new();
        let mut field = |key: &str, values: &[String]| {
            if !values.is_empty() {
                writeln!(desc, "%{key}%\n{}\n", values.join("\n")).unwrap();
            }
        };
        if in_repo {
            field("FILENAME", &[format!("{}-any.pkg.tar.zst", self.entry())]);
            field("CSIZE", &[DOWNLOAD_SIZE.to_string()]);
        }
        field("NAME", std::slice::from_ref(&self.name));
        field("BASE", self.base.as_slice());
        field("VERSION", std::slice::from_ref(&self.version));
        field("ARCH", &["any".to_owned()]);
        field("BUILDDATE", &[self.build_date.to_string()]);
        field("GROUPS", &self.groups);
        field("DEPENDS", &self.depends);
        field("PROVIDES", &self.provides);
        field("CONFLICTS", &self.conflicts);
        field("REPLACES", &self.replaces);
        desc
    }
}

/// The machine a test plans for.
#[derive(Default)]
pub struct Machine {
    installed: Vec<Pkg>,
    repos: Vec<(String, Vec<Pkg>)>,
    mirrors: Vec<(String, Vec<Pkg>)>,
    ignored: Vec<String>,
    ignored_groups: Vec<String>,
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

    /// A group pacman's configuration ignores.
    pub fn ignoring_group(mut self, group: &str) -> Self {
        self.ignored_groups.push(group.to_owned());
        self
    }

    /// The plan for this machine, from its own sync databases, by the rules
    /// as shipped, with sources that know of no report, archived build or
    /// release.
    pub fn plan(&self) -> Plan {
        self.plan_with(&Rules::default(), &mut Recorded::default(), Vec::new())
    }

    /// The plan for this machine by `rules`, reading `sources`, with
    /// updates to its foreign packages.
    pub fn plan_with(
        &self,
        rules: &Rules,
        sources: &mut Recorded,
        foreign: Vec<ForeignUpdate>,
    ) -> Plan {
        let root = tempfile::tempdir().expect("a temporary directory");
        let db_path = root.path().join("db");
        self.write_dbs(&db_path);

        let mut pacman =
            Pacman::open(&self.config(root.path(), &db_path)).expect("libalpm opens the databases");
        checked_plan(&mut pacman, rules, sources, foreign)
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
                Vec::new(),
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
            let files = if package.files.is_empty() {
                String::new()
            } else {
                format!("%FILES%\n{}\n\n", package.files.join("\n"))
            };
            fs::write(dir.join("files"), files).unwrap();
        }
    }
}

/// Writes each repository as a sync database in `dir`.
fn write_sync_dbs(dir: &Path, repos: &[(String, Vec<Pkg>)]) {
    fs::create_dir_all(dir).unwrap();
    for (name, packages) in repos {
        let file = fs::File::create(dir.join(format!("{name}.db"))).unwrap();
        let mut archive = tar::Builder::new(file);
        for package in packages {
            let desc = package.desc(true);
            let mut header = tar::Header::new_ustar();
            header.set_size(desc.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive
                .append_data(
                    &mut header,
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

/// The plan, made at `CREATED`, checked against the plan's schema.
fn checked_plan(
    pacman: &mut Pacman,
    rules: &Rules,
    recorded: &mut Recorded,
    foreign: Vec<ForeignUpdate>,
) -> Plan {
    let created = SystemTime::UNIX_EPOCH + Duration::from_secs(CREATED);
    let Recorded {
        tracker,
        archive,
        history,
        ..
    } = recorded;
    let sources = Sources {
        tracker,
        archive,
        history,
    };
    let plan = planner::plan(pacman, rules, sources, foreign, created)
        .expect("the upgrade can be planned");
    assert_follows_schema(&plan);
    plan
}

/// What the sources answer in a test: the tracker's open issues, the
/// archive's builds, and Arch's releases.
#[derive(Default)]
pub struct Recorded {
    pub tracker: RecordedTracker,
    pub archive: RecordedArchive,
    pub history: RecordedHistory,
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

#[derive(Default)]
pub struct RecordedHistory {
    published: BTreeMap<String, Vec<Published>>,
}

impl Recorded {
    pub fn new() -> Self {
        Self::default()
    }

    /// An issue in the tracker, opened now.
    pub fn issue(mut self, number: u64, title: &str) -> Self {
        self.tracker.issues.push(Issue {
            number,
            title: title.to_owned(),
            opened: days_ago(0),
        });
        self
    }

    /// A tracker that cannot be read.
    pub fn tracker_down(mut self) -> Self {
        self.tracker.down = true;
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
        };
        let depends = depends.iter().map(|&depend| depend.to_owned()).collect();
        self.archive.builds.push((build, depends));
        self
    }

    /// A version Arch published at `date`.
    pub fn published(mut self, package: &str, version: &str, date: i64) -> Self {
        self.history
            .published
            .entry(package.to_owned())
            .or_default()
            .push(Published {
                version: version.to_owned(),
                date,
            });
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

impl History for RecordedHistory {
    fn published(&mut self, package: &str) -> Result<Vec<Published>, Unavailable> {
        Ok(self.published.get(package).cloned().unwrap_or_default())
    }
}

fn assert_follows_schema(plan: &Plan) {
    let schema: serde_json::Value = serde_json::from_str(PLAN_SCHEMA).expect("the schema is JSON");
    let validator = jsonschema::validator_for(&schema).expect("the schema is a valid schema");
    let plan = serde_json::to_value(plan).expect("the plan serializes");
    if let Err(error) = validator.validate(&plan) {
        panic!("the plan does not follow its schema: {error}\n{plan:#}");
    }
}

pub fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// What installs for a package, failing if it waits or is not in the plan.
#[track_caller]
pub fn installs<'p>(plan: &'p Plan, name: &str) -> &'p PendingUpgrade {
    match plan.package(name) {
        Some(PlanEntry {
            package,
            status: Status::Install,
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
