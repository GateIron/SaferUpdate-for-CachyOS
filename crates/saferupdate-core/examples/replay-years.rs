// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Updates a desktop through years of Arch's archive, to find what goes
//! wrong. `tests/replay` replays every night of one year, with a package
//! manager that accepts whatever the rules let through. This plans with the
//! real libalpm on Arch's databases as the archive kept them, so split,
//! renamed and dropped packages, sonames and conflicts all count. CachyOS's
//! kernels, its NVIDIA driver and its tracker come from a corpus that
//! `replay-corpus` wrote for the same years:
//!
//! ```sh
//! cargo run --release -p saferupdate-core --example replay-years -- \
//!     ~/.cache/saferupdate-corpus corpus.json 2021-12-06 2026-12-07 7
//! ```
//!
//! updates every 7 days from the first day to the last. Packages named after
//! that are on the machine too. A day's databases are 5 to 10 MB, and are
//! kept in the directory.
//!
//! It prints each plan that failed, each dependency an update left broken,
//! each installed package removed from the way of an upgrade, each upgrade the package manager refused, and each package that stayed at
//! one build more than [`LONG_STAY`] days while a newer one waited. Arch's
//! news is not read: an update the news said needed manual steps is planned
//! like any other. Nor are packages from the AUR, which keeps no history.

#[path = "../tests/replay/corpus.rs"]
mod corpus;
mod fetcher;
#[path = "../tests/replay/recorded.rs"]
mod recorded;

use alpm::{Alpm, AlpmList, Dep, Package, PackageReason, SigLevel, TransFlag};
use alpm_utils::depends::satisfies;
use corpus::{Build, Corpus};
use fetcher::{ARCH_ARCHIVE, Fetcher};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use pacmanconf::{Config, Repository};
use recorded::{Nothing, Recorded, newest};
use saferupdate_core::pacman::Pacman;
use saferupdate_core::plan::{
    Change, HoldReason, PendingUpgrade, Plan, PlanEntry, Removal, Status,
};
use saferupdate_core::planner::{self, Local};
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{History, Published, Sources, Unavailable};
use saferupdate_core::web::Web;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fmt::Write as _;
use std::time::{Duration, SystemTime};
use std::{env, fs, iter};

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

/// What the desktop starts with, besides what these need: KDE Plasma on
/// CachyOS with an NVIDIA card, and programs from all over Arch. One the
/// first day does not have, or that conflicts with those before it, is left
/// out.
const DESKTOP: &[&str] = &[
    "base",
    "base-devel",
    "linux-cachyos",
    "linux-cachyos-nvidia-open",
    "linux-cachyos-lts",
    "linux-cachyos-lts-nvidia-open",
    "nvidia-utils",
    "lib32-nvidia-utils",
    "mesa",
    "lib32-mesa",
    "vulkan-radeon",
    "vulkan-intel",
    "grub",
    "networkmanager",
    "pulseaudio",
    "pipewire",
    "bluez-utils",
    "cups",
    "fwupd",
    "flatpak",
    "plasma-meta",
    "sddm",
    "kde-applications-meta",
    "gnome-shell",
    "gdm",
    "firefox",
    "chromium",
    "thunderbird",
    "libreoffice-fresh",
    "gimp",
    "krita",
    "inkscape",
    "blender",
    "vlc",
    "mpv",
    "obs-studio",
    "steam",
    "wine",
    "qbittorrent",
    "keepassxc",
    "pinta",
    "docker",
    "qemu",
    "git",
    "nodejs",
    "npm",
    "jdk-openjdk",
    "python-matplotlib",
    "jupyter-notebook",
    "pandoc",
    "texlive-core",
];

/// Arch's repositories; `community` was one until 2023.
const ARCH_REPOSITORIES: &[&str] = &["core", "extra", "community", "multilib"];

/// The kernels, told by name: a sync database carries no file lists.
const KERNELS: &[&str] = &[
    "linux-cachyos",
    "linux-cachyos-lts",
    "linux",
    "linux-lts",
    "linux-zen",
    "linux-hardened",
];

/// The repository of the corpus's packages, which comes first in
/// CachyOS's pacman.conf.
const CACHYOS_REPOSITORY: &str = "cachyos-v3";

/// The most days a package may stay at one build with nothing said.
const LONG_STAY: i64 = 30;

fn main() -> Result<()> {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let [cache, corpus, first, last, days_between, more @ ..] = arguments.as_slice() else {
        return Err(
            "usage: replay-years <directory to keep what is read in> <corpus> \
                    <first day> <last day> <days between updates> [<package>...]"
                .into(),
        );
    };
    let mut corpus: Corpus = serde_json::from_str(&fs::read_to_string(corpus)?)?;
    add_driver_provisions(&mut corpus);
    let (first, last): (Date, Date) = (first.parse()?, last.parse()?);
    let days_between: i64 = days_between.parse()?;
    let rules = Rules::default();
    let mut web = Web::new(&rules);
    let mut fetcher = Fetcher::new(cache.into());
    let mut desktop = Desktop::new()?;
    let mut findings = Findings::default();
    let targets: Vec<&str> = DESKTOP
        .iter()
        .copied()
        .chain(more.iter().map(String::as_str))
        .collect();

    for day in first
        .series(days_between.days())
        .take_while(|day| *day <= last)
    {
        let at = TimeZone::UTC.to_timestamp(day.at(3, 0, 0, 0))?;
        let recorded = Recorded {
            corpus: &corpus,
            at,
        };
        if !desktop.offer(&mut fetcher, day, recorded)? {
            println!("{day} has no snapshot");
            continue;
        }
        if findings.updates == 0 {
            desktop.install(&targets)?;
            findings.broken = desktop.broken()?;
        }
        findings.updates += 1;
        let mut plan = desktop.plan(&rules, recorded, &mut web);
        // Whether a package may go unasked is read from its files, which the
        // databases leave out: they are listed once it is in the way.
        while let Ok(made) = &plan
            && desktop.list_files(&mut fetcher, made)?
        {
            plan = desktop.plan(&rules, recorded, &mut web);
        }
        match plan {
            Ok(plan) => {
                desktop.apply(&plan, &corpus)?;
                findings.planned(day, &plan);
                findings.left_broken(day, desktop.broken()?);
            }
            Err(error) => findings.failed(day, &error),
        }
    }
    findings.print();
    Ok(())
}

/// Has each NVIDIA driver answer to what programs outside the corpus need of
/// a graphics driver: the corpus leaves out what nothing in it depends on.
fn add_driver_provisions(corpus: &mut Corpus) {
    for package in &mut corpus.packages {
        let provisions = match package.name.as_str() {
            "nvidia-utils" => ["opengl-driver", "vulkan-driver"],
            "lib32-nvidia-utils" => ["lib32-opengl-driver", "lib32-vulkan-driver"],
            _ => continue,
        };
        for build in &mut package.builds {
            build.provides.extend(provisions.map(str::to_owned));
        }
    }
}

/// The machine: a root of its own holding pacman's databases, and nothing
/// that they say is installed.
struct Desktop {
    root: tempfile::TempDir,
    config: Config,
    /// What SaferUpdate keeps on it between runs.
    local: Local,
    /// The packages whose files are listed, by name and version.
    listed: BTreeSet<(String, String)>,
}

impl Desktop {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let db = root.path().join("db");
        fs::create_dir_all(db.join("sync"))?;
        fs::create_dir_all(db.join("local"))?;
        fs::write(db.join("local/ALPM_DB_VERSION"), "9\n")?;
        let mut config = Config::default();
        config.root_dir = root.path().display().to_string();
        config.db_path = db.display().to_string();
        Ok(Self {
            root,
            config,
            local: Local::default(),
            listed: BTreeSet::new(),
        })
    }

    /// Offers what Arch's repositories had on `day`, with the corpus's own
    /// packages in front, and says whether the archive has that day.
    fn offer(&mut self, fetcher: &mut Fetcher, day: Date, recorded: Recorded<'_>) -> Result<bool> {
        let sync = self.root.path().join("db/sync");
        let mut offered = vec![CACHYOS_REPOSITORY];
        for &repository in ARCH_REPOSITORIES {
            let url = format!(
                "{ARCH_ARCHIVE}/repos/{}/{repository}/os/x86_64/{repository}.db",
                day.strftime("%Y/%m/%d")
            );
            if let Some(database) = fetcher.get(&url)? {
                fs::write(sync.join(format!("{repository}.db")), database)?;
                offered.push(repository);
            }
        }
        fs::write(
            sync.join(format!("{CACHYOS_REPOSITORY}.db")),
            cachyos_database(recorded)?,
        )?;
        self.config.repos = offered
            .iter()
            .map(|&name| {
                let mut repository = Repository::default();
                name.clone_into(&mut repository.name);
                repository.usage = vec!["All".to_owned()];
                repository
            })
            .collect();
        Ok(offered.contains(&"core"))
    }

    fn alpm(&self) -> Result<Alpm> {
        let alpm = Alpm::new(self.config.root_dir.as_str(), self.config.db_path.as_str())?;
        for repository in &self.config.repos {
            alpm.register_syncdb(repository.name.as_str(), SigLevel::NONE)?;
        }
        Ok(alpm)
    }

    /// Installs `targets` and what they need, leaving out each one that is
    /// not offered or does not go with those before it.
    fn install(&self, targets: &[&str]) -> Result<()> {
        let mut alpm = self.alpm()?;
        let mut chosen: Vec<&str> = Vec::new();
        let mut installs = Vec::new();
        for &target in targets {
            alpm.trans_init(TransFlag::NO_LOCK)?;
            for &name in chosen.iter().chain(iter::once(&target)) {
                if let Some(package) = alpm.syncdbs().iter().find_map(|db| db.pkg(name).ok()) {
                    alpm.trans_add_pkg(package)
                        .map_err(|refused| refused.error)?;
                }
            }
            let accepted = alpm.trans_prepare().is_ok();
            if accepted {
                chosen.push(target);
                installs = alpm.trans_add().iter().map(Entry::offered).collect();
            } else {
                println!("starts without {target}");
            }
            alpm.trans_release()?;
        }
        installs
            .iter()
            .try_for_each(|entry| self.write(entry, !targets.contains(&entry.name.as_str())))
    }

    /// The plan for the update, with Arch's history as it stood then.
    fn plan(
        &mut self,
        rules: &Rules,
        recorded: Recorded<'_>,
        web: &mut Web,
    ) -> Result<Plan, saferupdate_core::Error> {
        let (mut tracker, mut archive) = (recorded, recorded);
        let mut history = HistoryUntil {
            history: web.sources().history,
            at: recorded.at,
        };
        let sources = Sources {
            tracker: &mut tracker,
            archive: &mut archive,
            history: &mut history,
            aur: &mut Nothing,
            news: &mut Nothing,
            hardware: &mut Nothing,
            releases: &mut Nothing,
        };
        let created =
            SystemTime::UNIX_EPOCH + Duration::from_secs(recorded.at.as_second().unsigned_abs());
        planner::plan(
            &mut Pacman::open(&self.config)?,
            rules,
            sources,
            &mut self.local,
            created,
        )
    }

    /// Lists the files of each package `plan` removes, as its package has
    /// them, and says whether there was one not listed before.
    fn list_files(&mut self, fetcher: &mut Fetcher, plan: &Plan) -> Result<bool> {
        let mut found = false;
        for Removal { name, version, .. } in plan.removals() {
            if !self.listed.insert((name.clone(), version.clone())) {
                continue;
            }
            let files = fetcher.files(name, version)?;
            let entry = format!("db/local/{name}-{version}/files");
            fs::write(
                self.root.path().join(entry),
                format!("%FILES%\n{}\n\n", files.join("\n")),
            )?;
            found = true;
        }
        Ok(found)
    }

    /// Leaves the databases as installing `plan` would.
    fn apply(&self, plan: &Plan, corpus: &Corpus) -> Result<()> {
        let alpm = self.alpm()?;
        let installs: Vec<_> = plan
            .packages()
            .iter()
            .filter(|entry| entry.status == Status::Install)
            .map(|entry| &entry.package)
            .collect();
        // A package keeps why it was installed, and one that replaces others
        // takes theirs, as libalpm has it.
        let local = alpm.localdb();
        let dependency = |package: &PendingUpgrade| {
            iter::once(&package.name)
                .chain(&package.replaces)
                .filter_map(|name| local.pkg(name.as_str()).ok())
                .all(|installed| installed.reason() == PackageReason::Depend)
        };
        let installs: Vec<_> = installs
            .into_iter()
            .map(|package| (package, dependency(package)))
            .collect();
        for removal in plan.removals() {
            self.remove(&removal.name)?;
        }
        // All before the first install, as libalpm does it: a package split
        // off one that stays (breeze5 off breeze) replaces the build before
        // the split, not the new one.
        for replaced in installs.iter().flat_map(|(package, _)| &package.replaces) {
            self.remove(replaced)?;
        }
        for (package, dependency) in installs {
            let offered = alpm
                .syncdbs()
                .iter()
                .find(|db| db.name() == package.repository)
                .ok_or("a repository that is not offered")?
                .pkg(package.name.as_str())?;
            self.write(&Entry::offered(offered), dependency)?;
        }
        for archived in plan.archived() {
            let entry = corpus
                .packages
                .iter()
                .filter(|package| package.name == archived.build.name)
                .flat_map(|package| package.builds.iter().map(move |build| (package, build)))
                .find(|(_, build)| build.version == archived.build.version)
                .map(|(package, build)| Entry::recorded(package, build))
                .ok_or("an archived build that is not in the corpus")?;
            let installed = local.pkg(entry.name.as_str())?;
            self.write(&entry, installed.reason() == PackageReason::Depend)?;
        }
        Ok(())
    }

    /// Records a package as installed, in place of the build before it, and
    /// whether that was as a dependency.
    fn write(&self, entry: &Entry, dependency: bool) -> Result<()> {
        self.remove(&entry.name)?;
        let dir = self
            .root
            .path()
            .join("db/local")
            .join(format!("{}-{}", entry.name, entry.version));
        fs::create_dir(&dir)?;
        let reason = if dependency { "%REASON%\n1\n\n" } else { "" };
        fs::write(dir.join("desc"), format!("{}{reason}", entry.desc))?;
        let files = if KERNELS.contains(&entry.name.as_str()) {
            format!("%FILES%\nusr/lib/modules/{}/pkgbase\n\n", entry.version)
        } else {
            String::new()
        };
        fs::write(dir.join("files"), files)?;
        Ok(())
    }

    fn remove(&self, name: &str) -> Result<()> {
        if let Ok(installed) = self.alpm()?.localdb().pkg(name) {
            let entry = format!("db/local/{name}-{}", installed.version());
            fs::remove_dir_all(self.root.path().join(entry))?;
        }
        Ok(())
    }

    /// Each dependency of what is installed that nothing installed
    /// satisfies.
    fn broken(&self) -> Result<BTreeSet<String>> {
        let alpm = self.alpm()?;
        let installed = alpm.localdb().pkgs();
        let mut answers: HashMap<&str, Vec<&Package>> = HashMap::new();
        for package in installed {
            let provided = package.provides().iter().map(Dep::name);
            for name in iter::once(package.name()).chain(provided) {
                answers.entry(name).or_default().push(package);
            }
        }
        let satisfied = |dependency: &Dep| {
            answers.get(dependency.name()).is_some_and(|packages| {
                packages.iter().any(|package| {
                    satisfies(
                        dependency,
                        package.name(),
                        package.version(),
                        package.provides().iter(),
                    )
                })
            })
        };
        Ok(installed
            .iter()
            .flat_map(|package| package.depends().iter().map(move |need| (package, need)))
            .filter(|(_, need)| !satisfied(need))
            .map(|(package, need)| format!("{} needs {need}", package.name()))
            .collect())
    }
}

/// A package's entry in a database.
struct Entry {
    name: String,
    version: String,
    desc: String,
}

impl Entry {
    /// What a repository says of a package.
    fn offered(package: &Package) -> Self {
        let relations =
            |list: AlpmList<'_, &Dep>| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        let version = package.version().to_string();
        Self {
            name: package.name().to_owned(),
            desc: desc(&[
                ("NAME", vec![package.name().to_owned()]),
                ("VERSION", vec![version.clone()]),
                (
                    "BASE",
                    vec![package.base().unwrap_or(package.name()).to_owned()],
                ),
                ("BUILDDATE", vec![package.build_date().to_string()]),
                (
                    "GROUPS",
                    package.groups().iter().map(str::to_owned).collect(),
                ),
                ("REPLACES", relations(package.replaces())),
                ("DEPENDS", relations(package.depends())),
                ("OPTDEPENDS", relations(package.optdepends())),
                ("CONFLICTS", relations(package.conflicts())),
                ("PROVIDES", relations(package.provides())),
            ]),
            version,
        }
    }

    /// What the corpus says of a build.
    fn recorded(package: &corpus::Package, build: &Build) -> Self {
        Self {
            name: package.name.clone(),
            version: build.version.clone(),
            desc: desc(&[
                (
                    "FILENAME",
                    vec![format!(
                        "{}-{}-x86_64_v3.pkg.tar.zst",
                        package.name, build.version
                    )],
                ),
                ("NAME", vec![package.name.clone()]),
                ("VERSION", vec![build.version.clone()]),
                ("BASE", vec![build.base.clone()]),
                ("BUILDDATE", vec![build.built.as_second().to_string()]),
                ("DEPENDS", build.depends.clone()),
                ("PROVIDES", build.provides.clone()),
            ]),
        }
    }
}

/// The fields that hold anything, as pacman's databases write them.
fn desc(fields: &[(&str, Vec<String>)]) -> String {
    let mut desc = String::new();
    for (field, values) in fields.iter().filter(|(_, values)| !values.is_empty()) {
        write!(desc, "%{field}%\n{}\n\n", values.join("\n")).expect("a String takes all");
    }
    desc
}

/// The sync database CachyOS had, from the corpus.
fn cachyos_database(recorded: Recorded<'_>) -> Result<Vec<u8>> {
    let mut database = tar::Builder::new(Vec::new());
    for package in &recorded.corpus.packages {
        if package.repository != CACHYOS_REPOSITORY {
            continue;
        }
        let Some(build) = newest(package, recorded.at) else {
            continue;
        };
        let entry = Entry::recorded(package, build);
        let mut header = tar::Header::new_gnu();
        header.set_size(entry.desc.len().try_into()?);
        header.set_mode(0o644);
        let path = format!("{}-{}/desc", entry.name, entry.version);
        database.append_data(&mut header, path, entry.desc.as_bytes())?;
    }
    Ok(database.into_inner()?)
}

/// Arch's history up to a moment.
struct HistoryUntil<'h> {
    history: &'h mut dyn History,
    at: Timestamp,
}

impl History for HistoryUntil<'_> {
    fn published(&mut self, package: &str) -> Result<Vec<Published>, Unavailable> {
        let mut published = self.history.published(package)?;
        published.retain(|published| published.date <= self.at.as_second());
        Ok(published)
    }
}

/// What went wrong, printed as it is found.
#[derive(Default)]
struct Findings {
    updates: usize,
    failures: usize,
    /// Why the last update failed, if it did.
    failure: Option<String>,
    /// The dependencies broken now.
    broken: BTreeSet<String>,
    /// The upgrades the package manager has refused, each with why.
    refused: BTreeSet<String>,
    /// The builds that stay now while a newer one waits, by package.
    stays: BTreeMap<String, Stay>,
    /// Each package's longest stay.
    longest: BTreeMap<String, Stay>,
}

/// A build that stays installed while a newer one waits.
#[derive(Clone)]
struct Stay {
    build: String,
    since: Date,
    until: Date,
    /// What waits last, and why.
    waits: String,
}

impl Stay {
    fn days(&self) -> i64 {
        (self.until - self.since).get_days().into()
    }
}

impl Findings {
    fn failed(&mut self, day: Date, error: &saferupdate_core::Error) {
        self.failures += 1;
        let causes = iter::successors(error.source(), |&cause| cause.source());
        let why = causes.fold(error.to_string(), |why, cause| format!("{why}: {cause}"));
        if self.failure.as_ref() != Some(&why) {
            println!("{day} fails: {why}");
        }
        self.failure = Some(why);
    }

    fn left_broken(&mut self, day: Date, broken: BTreeSet<String>) {
        for dependency in broken.difference(&self.broken) {
            println!("{day} breaks: {dependency}");
        }
        self.broken = broken;
    }

    fn planned(&mut self, day: Date, plan: &Plan) {
        self.failure = None;
        for Removal { name, because, .. } in plan.removals() {
            println!("{day} removes: {name}: {because}");
        }
        let mut stays = BTreeMap::new();
        for PlanEntry { package, status } in plan.packages() {
            let Status::Hold { reason } = status else {
                continue;
            };
            let waits = format!("{} waits: {reason}", package.version);
            let refused = matches!(
                reason,
                HoldReason::MissingDependency(_)
                    | HoldReason::AmbiguousDependency { .. }
                    | HoldReason::HeldDependency { .. }
                    | HoldReason::Conflict { .. }
                    | HoldReason::InTheWay { .. }
            );
            if refused && self.refused.insert(format!("{}: {reason}", package.name)) {
                println!("{day} refuses: {} {waits}", package.name);
            }
            if let Change::Upgrade { from } = &package.change {
                let since = self
                    .stays
                    .get(&package.name)
                    .filter(|stay| stay.build == *from)
                    .map_or(day, |stay| stay.since);
                let stay = Stay {
                    build: from.clone(),
                    since,
                    until: day,
                    waits,
                };
                if self
                    .longest
                    .get(&package.name)
                    .is_none_or(|longest| longest.days() <= stay.days())
                {
                    self.longest.insert(package.name.clone(), stay.clone());
                }
                stays.insert(package.name.clone(), stay);
            }
        }
        self.stays = stays;
    }

    fn print(&self) {
        println!("{} updates, {} failed", self.updates, self.failures);
        let mut longest: Vec<_> = self
            .longest
            .iter()
            .filter(|(_, stay)| stay.days() > LONG_STAY)
            .collect();
        longest.sort_by_key(|(_, stay)| -stay.days());
        for (name, stay) in longest {
            println!(
                "{name} {} stayed {} days, to {}: {}",
                stay.build,
                stay.days(),
                stay.until,
                stay.waits
            );
        }
    }
}
