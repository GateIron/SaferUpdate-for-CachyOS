// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Writes the corpus that `tests/replay` replays: about a year of releases
//! for one desktop, each fact read from where it is kept.
//!
//! - Arch's packages: each version and when it was uploaded, from Arch's
//!   archive (`/packages/`), read as the release rule reads it. Each
//!   build's date and relations, from its `.PKGINFO`, read as the walkback
//!   reads an archived build's. When each build reached the stable
//!   repositories, from the archive's daily snapshots (`/repos/`): the
//!   first day it was no longer in a testing, staging or unstable
//!   repository.
//! - CachyOS's kernels and NVIDIA driver: CachyOS keeps no history of its
//!   repositories, and its archive keeps only the last three builds
//!   replaced. So each version is dated by the commit that set it in its
//!   PKGBUILD, which is up to three days before the build was published.
//!   A version committed but never published is in the corpus all the
//!   same (linux-cachyos 7.3.10-1 and linux-cachyos-lts 6.18.69-1 were
//!   never in cachyos-v3); nothing tells the two apart after the fact.
//! - CachyOS's kernel tracker: GitHub's REST API, titles and dates only.
//!
//! Run it from the workspace with a directory to keep what it reads, so that
//! a second run reads nothing again:
//!
//! ```sh
//! cargo run -p saferupdate-core --example replay-corpus -- ~/.cache/saferupdate-corpus
//! ```
//!
//! Empty the directory to read the tracker afresh.

// The corpus's types are the replay's, so that what is written is what it
// reads; an example cannot import from a test target.
#[path = "../tests/replay/corpus.rs"]
mod corpus;

use alpm::{Alpm, SigLevel, vercmp};
use corpus::{Build, Corpus, Issue, Package, Tracker, Uploaded};
use curl::easy::{Easy, List};
use jiff::Timestamp;
use jiff::civil::{Date, Time, date};
use jiff::tz::TimeZone;
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::Published;
use saferupdate_core::web::{PkgInfo, PkgInfoReader, Web};
use serde::{Deserialize, Serialize};
use serde_json::ser::Formatter;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::{env, fs};

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

/// The first day whose state the corpus records, two months before the
/// replay's first night so that every package's build then is known.
const FIRST_DAY: Date = date(2025, 10, 1);

/// The last day it records, the day after the replay's last night.
const LAST_DAY: Date = date(2026, 12, 10);

/// The first upload in each package's history: a series that began before
/// the replay's first night has to be dated from its first build.
const HISTORY_FROM: Date = date(2025, 1, 1);

/// The desktop replayed: KDE Plasma on CachyOS, with Intel or AMD graphics
/// beside an NVIDIA card, and both of CachyOS's kernels. Arch's packages,
/// each with its repository and the architecture its files are built for.
const ARCH_PACKAGES: &[(&str, &str, &str)] = &[
    // What everything is built on.
    ("glibc", "core", "x86_64"),
    ("systemd", "core", "x86_64"),
    ("systemd-libs", "core", "x86_64"),
    ("mkinitcpio", "core", "any"),
    // The desktop's releases.
    ("qt6-base", "extra", "x86_64"),
    ("qt6-declarative", "extra", "x86_64"),
    ("qt6-wayland", "extra", "x86_64"),
    ("qt6-svg", "extra", "x86_64"),
    ("kcoreaddons", "extra", "x86_64"),
    ("kconfig", "extra", "x86_64"),
    ("ki18n", "extra", "x86_64"),
    ("kio", "extra", "x86_64"),
    ("kirigami", "extra", "x86_64"),
    ("knotifications", "extra", "x86_64"),
    ("plasma-workspace", "extra", "x86_64"),
    ("kwin", "extra", "x86_64"),
    ("plasma-desktop", "extra", "x86_64"),
    ("powerdevil", "extra", "x86_64"),
    ("breeze", "extra", "x86_64"),
    ("plasma-login-manager", "extra", "x86_64"),
    ("sddm", "extra", "x86_64"),
    ("dolphin", "extra", "x86_64"),
    ("konsole", "extra", "x86_64"),
    ("kate", "extra", "x86_64"),
    ("okular", "extra", "x86_64"),
    ("mesa", "extra", "x86_64"),
    ("vulkan-radeon", "extra", "x86_64"),
    ("vulkan-intel", "extra", "x86_64"),
    // Built on the desktop's libraries, outside its releases.
    ("obs-studio", "extra", "x86_64"),
    ("qbittorrent", "extra", "x86_64"),
    ("krita", "extra", "x86_64"),
    // Built on neither.
    ("linux-firmware", "core", "any"),
    ("python", "core", "x86_64"),
    ("pipewire", "extra", "x86_64"),
    ("networkmanager", "extra", "x86_64"),
    ("firefox", "extra", "x86_64"),
    ("libreoffice-fresh", "extra", "x86_64"),
    ("flatpak", "extra", "x86_64"),
    ("fwupd", "extra", "x86_64"),
];

/// CachyOS's kernels, each with its NVIDIA module, from the PKGBUILDs in
/// this repository.
const KERNELS: &[&str] = &["linux-cachyos", "linux-cachyos-lts"];
const KERNEL_SOURCES: &str = "CachyOS/linux-cachyos";

/// CachyOS's NVIDIA driver, which the modules require at its exact version.
const DRIVER: &str = "nvidia-utils";
const DRIVER_SOURCES: (&str, &str) = ("CachyOS/CachyOS-PKGBUILDS", "nvidia/nvidia-utils/PKGBUILD");

const CACHYOS_REPOSITORY: &str = "cachyos-v3";

const TRACKER: &str = "CachyOS/linux-cachyos";

/// The repositories a build passes through before Arch's stable ones.
const UNSTABLE_REPOSITORIES: &[&str] = &[
    "core-staging",
    "core-testing",
    "extra-staging",
    "extra-testing",
    "kde-unstable",
    "gnome-unstable",
];

const ARCH_ARCHIVE: &str = "https://archive.archlinux.org";

/// The hour, UTC, around which the archive takes each day's snapshot.
const SNAPSHOT_HOUR: i64 = 12;

fn main() -> Result<()> {
    let cache = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("usage: replay-corpus <directory to keep what is read in>")?;
    fs::create_dir_all(&cache)?;
    let mut fetcher = Fetcher::new(cache);

    let mut packages = cachyos_packages(&mut fetcher)?;
    let unstable = Unstable::read(&mut fetcher)?;
    let mut web = Web::new(&Rules::default());
    for &(name, repository, architecture) in ARCH_PACKAGES {
        eprintln!("{name}");
        packages.push(arch_package(
            &mut fetcher,
            &mut web,
            &unstable,
            name,
            repository,
            architecture,
        )?);
    }
    keep_relations_within(&mut packages);
    let corpus = Corpus {
        packages,
        tracker: Tracker {
            repository: TRACKER.to_owned(),
            issues: issues(&mut fetcher)?,
        },
    };

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/replay/corpus.json");
    let mut json = Vec::new();
    corpus.serialize(&mut serde_json::Serializer::with_formatter(
        &mut json,
        OneRecordPerLine::default(),
    ))?;
    json.push(b'\n');
    fs::write(path, json)?;
    eprintln!("wrote {path}");
    Ok(())
}

/// One of Arch's packages: every version uploaded, and each build that
/// reached the stable repositories by the last day.
fn arch_package(
    fetcher: &mut Fetcher,
    web: &mut Web,
    unstable: &Unstable,
    name: &str,
    repository: &str,
    architecture: &str,
) -> Result<Package> {
    let sources = web.sources();
    let end = start_of(LAST_DAY.tomorrow()?);
    let mut uploads: Vec<Published> = sources
        .history
        .published(name)?
        .into_iter()
        .filter(|published| published.date < end)
        .collect();
    uploads.sort_by_key(|published| published.date);
    let (before, during): (Vec<_>, Vec<_>) = uploads
        .iter()
        .partition(|published| published.date < start_of(FIRST_DAY));
    // Of the builds before the first day, only the one installed then is
    // needed, and any newer one still in testing.
    let mut recorded = Vec::new();
    for published in before.iter().rev() {
        let offered = unstable.offered(fetcher, repository, name, published, &uploads)?;
        recorded.push((*published, offered));
        if offered == Some(published.date) {
            break;
        }
    }
    recorded.reverse();
    for published in during {
        recorded.push((
            published,
            unstable.offered(fetcher, repository, name, published, &uploads)?,
        ));
    }

    let mut builds = Vec::new();
    for (published, offered) in recorded {
        let Some(offered) = offered else { continue };
        let initial = name.chars().next().ok_or("an empty name")?;
        let url = format!(
            "{ARCH_ARCHIVE}/packages/{initial}/{name}/{name}-{}-{architecture}.pkg.tar.zst",
            published.version
        );
        let PkgInfo {
            built, relations, ..
        } = fetcher.pkginfo(&url)?;
        builds.push(Build {
            version: published.version.clone(),
            built: Timestamp::from_second(built)?,
            offered: Timestamp::from_second(offered)?,
            base: relations.base,
            groups: relations.groups,
            depends: relations.depends,
            provides: relations.provides,
        });
    }
    // A build older than one that reached the stable repositories after it
    // was never there itself: Arch does not go back a version. Before the
    // first snapshot, a prerelease can read as stable.
    builds.sort_by_key(|build| build.offered);
    let mut oldest_after: Option<String> = None;
    builds.reverse();
    builds.retain(|build| {
        let kept = oldest_after
            .as_ref()
            .is_none_or(|oldest| vercmp(build.version.as_str(), oldest.as_str()) == Ordering::Less);
        if kept {
            oldest_after = Some(build.version.clone());
        }
        kept
    });
    builds.reverse();
    let uploaded = uploads
        .iter()
        .filter(|published| published.date >= start_of(HISTORY_FROM))
        .map(|published| {
            Ok(Uploaded {
                version: published.version.clone(),
                at: Timestamp::from_second(published.date)?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Package {
        name: name.to_owned(),
        repository: repository.to_owned(),
        kernel: false,
        uploaded,
        builds,
    })
}

/// What was in Arch's testing, staging and unstable repositories, by the
/// day of each daily snapshot in the archive.
struct Unstable {
    days: BTreeMap<Date, HashMap<String, Vec<String>>>,
}

impl Unstable {
    fn read(fetcher: &mut Fetcher) -> Result<Self> {
        let mut days = BTreeMap::new();
        let mut day = FIRST_DAY;
        while day <= LAST_DAY {
            eprintln!("snapshot {day}");
            let mut databases = Vec::new();
            for repository in UNSTABLE_REPOSITORIES {
                let url = format!(
                    "{ARCH_ARCHIVE}/repos/{}/{repository}/os/x86_64/{repository}.db",
                    day.strftime("%Y/%m/%d")
                );
                databases.push((*repository, fetcher.get(&url)?));
            }
            // A day the archive has no snapshot of is left out, not read as
            // empty repositories.
            if databases.iter().all(|(_, database)| database.is_some()) {
                days.insert(day, packages_in(&databases)?);
            }
            day = day.tomorrow()?;
        }
        Ok(Self { days })
    }

    /// When `build` of `name` reached the stable repositories, to the day,
    /// or none if it never did. If the first snapshot after its upload does
    /// not have it in an unstable repository, it went to the stable ones at
    /// upload, unless a newer build came before that snapshot: betas replace
    /// each other in kde-unstable within a day. Otherwise the stable
    /// database of the day it left says whether it went there; an unstable
    /// repository can also be emptied.
    fn offered(
        &self,
        fetcher: &mut Fetcher,
        repository: &str,
        name: &str,
        build: &Published,
        uploads: &[Published],
    ) -> Result<Option<i64>> {
        let snapshot = |day: Date| start_of(day) + SNAPSHOT_HOUR * 3600;
        let first = TimeZone::UTC
            .to_datetime(Timestamp::from_second(build.date - SNAPSHOT_HOUR * 3600)?)
            .date()
            .tomorrow()?;
        let held = |versions: &HashMap<String, Vec<String>>| {
            versions
                .get(name)
                .is_some_and(|versions| versions.contains(&build.version))
        };
        let Some((index, (&day, _))) = self
            .days
            .range(first..)
            .enumerate()
            .find(|(_, (_, versions))| !held(versions))
        else {
            return Ok(None);
        };
        // By the snapshot due the day after upload, though the archive may
        // have none that day: a newer build later than that may have
        // replaced this one in the stable repositories instead.
        let overtaken = uploads.iter().any(|upload| {
            (build.date..=snapshot(first)).contains(&upload.date)
                && vercmp(upload.version.as_str(), build.version.as_str()) == Ordering::Greater
        });
        if index == 0 && !overtaken {
            return Ok(Some(build.date));
        }
        let reached = stable(fetcher, day, repository)?
            .get(name)
            .is_some_and(|versions| versions.contains(&build.version));
        Ok(reached.then(|| {
            if index == 0 {
                build.date
            } else {
                start_of(day)
            }
        }))
    }
}

/// The versions of each package in one of Arch's stable repositories on
/// `day`, by its snapshot.
fn stable(
    fetcher: &mut Fetcher,
    day: Date,
    repository: &str,
) -> Result<HashMap<String, Vec<String>>> {
    let url = format!(
        "{ARCH_ARCHIVE}/repos/{}/{repository}/os/x86_64/{repository}.db",
        day.strftime("%Y/%m/%d")
    );
    let database = fetcher
        .get(&url)?
        .ok_or_else(|| format!("{url} is missing"))?;
    packages_in(&[(repository, Some(database))])
}

/// The versions of each package in these repository databases, as libalpm
/// reads them.
fn packages_in(databases: &[(&str, Option<Vec<u8>>)]) -> Result<HashMap<String, Vec<String>>> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join("sync"))?;
    for (repository, database) in databases {
        fs::write(
            dir.path().join("sync").join(format!("{repository}.db")),
            database.as_deref().unwrap_or_default(),
        )?;
    }
    let path = dir
        .path()
        .to_str()
        .ok_or("a temporary path that is not UTF-8")?;
    let alpm = Alpm::new("/", path)?;
    let mut packages: HashMap<String, Vec<String>> = HashMap::new();
    for (repository, _) in databases {
        let db = alpm.register_syncdb(*repository, SigLevel::NONE)?;
        for package in db.pkgs() {
            packages
                .entry(package.name().to_owned())
                .or_default()
                .push(package.version().to_string());
        }
    }
    Ok(packages)
}

/// CachyOS's kernels with their NVIDIA modules, and its NVIDIA driver.
fn cachyos_packages(fetcher: &mut Fetcher) -> Result<Vec<Package>> {
    let mut packages = Vec::new();
    for &kernel in KERNELS {
        let history = pkgbuild_history(fetcher, KERNEL_SOURCES, &format!("{kernel}/PKGBUILD"))?;
        let versions = versions(&history, |variables| {
            Ok(format!(
                "{}.{}-{}",
                variable(variables, "_major")?,
                variable(variables, "_minor")?,
                variable(variables, "pkgrel")?
            ))
        })?;
        let module = format!("{kernel}-nvidia-open");
        let mut kernel_builds = Vec::new();
        let mut module_builds = Vec::new();
        for (at, version, variables) in versions {
            let build = |depends| Build {
                version: version.clone(),
                built: at,
                offered: at,
                base: kernel.to_owned(),
                groups: Vec::new(),
                depends,
                provides: Vec::new(),
            };
            kernel_builds.push(build(Vec::new()));
            module_builds.push(build(vec![
                format!("{kernel}={version}"),
                format!("{DRIVER}={}", variable(variables, "_nv_ver")?),
            ]));
        }
        packages.push(cachyos_package(kernel, true, kernel_builds));
        packages.push(cachyos_package(&module, false, module_builds));
    }
    let (sources, path) = DRIVER_SOURCES;
    let history = pkgbuild_history(fetcher, sources, path)?;
    let builds = versions(&history, |variables| {
        Ok(format!(
            "{}-{}",
            variable(variables, "pkgver")?,
            variable(variables, "pkgrel")?
        ))
    })?
    .into_iter()
    .map(|(at, version, _)| Build {
        version,
        built: at,
        offered: at,
        base: DRIVER.to_owned(),
        groups: Vec::new(),
        depends: Vec::new(),
        provides: Vec::new(),
    })
    .collect();
    packages.push(cachyos_package(DRIVER, false, builds));
    Ok(packages)
}

fn cachyos_package(name: &str, kernel: bool, builds: Vec<Build>) -> Package {
    Package {
        name: name.to_owned(),
        repository: CACHYOS_REPOSITORY.to_owned(),
        kernel,
        uploaded: Vec::new(),
        builds,
    }
}

/// The variables a PKGBUILD sets at the top level.
type Variables = HashMap<String, String>;

/// Each state of a PKGBUILD, with when the commit that made it landed, from
/// the last commit before the first day to the last day.
fn pkgbuild_history(
    fetcher: &mut Fetcher,
    repository: &str,
    path: &str,
) -> Result<Vec<(Timestamp, Variables)>> {
    #[derive(Deserialize)]
    struct Commit {
        sha: String,
        commit: Details,
    }
    #[derive(Deserialize)]
    struct Details {
        committer: Signature,
    }
    #[derive(Deserialize)]
    struct Signature {
        date: Timestamp,
    }

    let until = start_of(LAST_DAY.tomorrow()?);
    let url = format!(
        "https://api.github.com/repos/{repository}/commits?path={path}&until={}&per_page=100",
        Timestamp::from_second(until)?
    );
    let mut commits = Vec::new();
    for page in fetcher.pages(&url)? {
        commits.extend(serde_json::from_slice::<Vec<Commit>>(&page)?);
    }
    commits.sort_by_key(|commit| commit.commit.committer.date);
    let first = commits
        .iter()
        .rposition(|commit| commit.commit.committer.date.as_second() < start_of(FIRST_DAY))
        .unwrap_or(0);
    let mut history = Vec::new();
    for commit in &commits[first..] {
        let url = format!(
            "https://raw.githubusercontent.com/{repository}/{}/{path}",
            commit.sha
        );
        let text = fetcher
            .get(&url)?
            .ok_or_else(|| format!("{url} is missing"))?;
        history.push((
            commit.commit.committer.date,
            variables(&String::from_utf8(text)?),
        ));
    }
    Ok(history)
}

fn variables(pkgbuild: &str) -> Variables {
    pkgbuild
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| {
            name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
        .map(|(name, value)| {
            (
                name.to_owned(),
                value.trim().trim_matches(['"', '\'']).to_owned(),
            )
        })
        .collect()
}

fn variable<'v>(variables: &'v Variables, name: &str) -> Result<&'v str> {
    variables
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| format!("the PKGBUILD sets no {name}").into())
}

/// Each version a PKGBUILD's history moved forward to, with the commit's
/// time and the variables then. A commit that moves it back is a revert,
/// which builds nothing new.
fn versions(
    history: &[(Timestamp, Variables)],
    version: impl Fn(&Variables) -> Result<String>,
) -> Result<Vec<(Timestamp, String, &Variables)>> {
    let mut versions: Vec<(Timestamp, String, &Variables)> = Vec::new();
    for (at, variables) in history {
        let current = version(variables)?;
        let newer = versions.last().is_none_or(|(_, last, _)| {
            vercmp(current.as_str(), last.as_str()) == Ordering::Greater
        });
        if newer {
            versions.push((*at, current, variables));
        }
    }
    Ok(versions)
}

/// Leaves only the relations between packages in the corpus: a dependency
/// on anything else, or a provision nothing in it depends on, cannot change
/// what the rules decide.
fn keep_relations_within(packages: &mut [Package]) {
    let builds = || packages.iter().flat_map(|package| &package.builds);
    let answers: BTreeSet<String> = packages
        .iter()
        .map(|package| package.name.clone())
        .chain(builds().flat_map(|build| build.provides.iter().map(|p| name_of(p).to_owned())))
        .collect();
    for build in packages.iter_mut().flat_map(|package| &mut package.builds) {
        build
            .depends
            .retain(|depend| answers.contains(name_of(depend)));
    }
    let depended: BTreeSet<String> = packages
        .iter()
        .flat_map(|package| &package.builds)
        .flat_map(|build| build.depends.iter().map(|d| name_of(d).to_owned()))
        .collect();
    for build in packages.iter_mut().flat_map(|package| &mut package.builds) {
        build
            .provides
            .retain(|provide| depended.contains(name_of(provide)));
    }
}

/// The name in a dependency or provision, without its version.
fn name_of(relation: &str) -> &str {
    relation.split(['<', '>', '=']).next().unwrap_or(relation)
}

/// Every issue in the tracker open at some time from the first day to the
/// last, without its author, body or anything else.
fn issues(fetcher: &mut Fetcher) -> Result<Vec<Issue>> {
    #[derive(Deserialize)]
    struct Item {
        number: u64,
        title: String,
        created_at: Timestamp,
        closed_at: Option<Timestamp>,
        pull_request: Option<serde::de::IgnoredAny>,
    }
    let url = format!(
        "https://api.github.com/repos/{TRACKER}/issues?state=all&sort=created&direction=asc&per_page=100"
    );
    let (first, last) = (start_of(FIRST_DAY), start_of(LAST_DAY.tomorrow()?));
    let mut issues = Vec::new();
    for page in fetcher.pages(&url)? {
        for item in serde_json::from_slice::<Vec<Item>>(&page)? {
            let open_then = item.created_at.as_second() < last
                && item
                    .closed_at
                    .is_none_or(|closed| closed.as_second() >= first);
            if item.pull_request.is_none() && open_then {
                issues.push(Issue {
                    number: item.number,
                    title: item.title,
                    opened: item.created_at,
                    closed: item.closed_at,
                });
            }
        }
    }
    Ok(issues)
}

/// Midnight UTC at the start of `day`, in seconds since the Unix epoch.
fn start_of(day: Date) -> i64 {
    TimeZone::UTC
        .to_timestamp(day.to_datetime(Time::midnight()))
        .map_or(i64::MIN, Timestamp::as_second)
}

/// Reads over HTTPS and keeps each answer in a directory, so that it is
/// read only once.
struct Fetcher {
    easy: Easy,
    cache: PathBuf,
}

impl Fetcher {
    fn new(cache: PathBuf) -> Self {
        Self {
            easy: Easy::new(),
            cache,
        }
    }

    /// What is at `url`, or none when there is nothing there.
    fn get(&mut self, url: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.request(url)?.map(|(body, _)| body))
    }

    /// The `.PKGINFO` of the package file at `url`, read as the planner
    /// reads an archived build's. The file is kept as far as `.PKGINFO`.
    fn pkginfo(&mut self, url: &str) -> Result<PkgInfo> {
        let kept = self.kept("pkginfo", url);
        let mut reader = PkgInfoReader::new()?;
        if let Ok(start) = fs::read(&kept) {
            return reader
                .feed(&start)?
                .ok_or_else(|| format!("{} has no .PKGINFO", kept.display()).into());
        }
        let easy = self.prepare(url)?;
        easy.range(&format!("0-{}", PkgInfoReader::CAP - 1))?;
        let mut start = Vec::new();
        let mut read = None;
        let performed = {
            let mut transfer = easy.transfer();
            transfer.write_function(|data| {
                start.extend_from_slice(data);
                Ok(match reader.feed(data) {
                    Ok(None) => data.len(),
                    done => {
                        read = Some(done);
                        0
                    }
                })
            })?;
            transfer.perform()
        };
        match performed {
            Ok(()) => {}
            Err(error) if error.is_write_error() && read.is_some() => {}
            Err(error) => return Err(error.into()),
        }
        match easy.response_code()? {
            200 | 206 => {}
            status => return Err(format!("{url} answered {status}").into()),
        }
        let pkginfo = read
            .transpose()?
            .flatten()
            .ok_or_else(|| format!("{url} ends before its .PKGINFO"))?;
        fs::write(&kept, &start)?;
        Ok(pkginfo)
    }

    /// Every page of a list that GitHub paginates, from `url` on.
    fn pages(&mut self, url: &str) -> Result<Vec<Vec<u8>>> {
        let mut pages = Vec::new();
        let mut next = Some(url.to_owned());
        while let Some(url) = next.take() {
            let (body, link) = self
                .request(&url)?
                .ok_or_else(|| format!("{url} is missing"))?;
            pages.push(body);
            next = link;
        }
        Ok(pages)
    }

    /// What is at `url`, and the address of the next page as GitHub's
    /// `Link` header gives it; none when there is nothing at `url`.
    fn request(&mut self, url: &str) -> Result<Option<(Vec<u8>, Option<String>)>> {
        let kept = self.kept("body", url);
        let link_kept = self.kept("next", url);
        if let Ok(body) = fs::read(&kept) {
            let next = fs::read_to_string(&link_kept)
                .ok()
                .filter(|next| !next.is_empty());
            return Ok(Some((body, next)));
        }
        if self.kept("missing", url).exists() {
            return Ok(None);
        }
        let easy = self.prepare(url)?;
        let mut body = Vec::new();
        let mut next = None;
        {
            let mut transfer = easy.transfer();
            transfer.write_function(|data| {
                body.extend_from_slice(data);
                Ok(data.len())
            })?;
            transfer.header_function(|line| {
                if let Some(link) = std::str::from_utf8(line).ok().and_then(next_link) {
                    next = Some(link);
                }
                true
            })?;
            transfer.perform()?;
        }
        match easy.response_code()? {
            200 => {
                fs::write(&link_kept, next.as_deref().unwrap_or_default())?;
                fs::write(&kept, &body)?;
                Ok(Some((body, next)))
            }
            404 => {
                fs::write(self.kept("missing", url), "")?;
                Ok(None)
            }
            status => Err(format!("{url} answered {status}").into()),
        }
    }

    fn prepare(&mut self, url: &str) -> Result<&mut Easy> {
        let easy = &mut self.easy;
        easy.reset();
        easy.url(url)?;
        easy.useragent("saferupdate-replay-corpus")?;
        let mut headers = List::new();
        headers.append("Accept: application/vnd.github+json")?;
        easy.http_headers(headers)?;
        Ok(easy)
    }

    /// Where the answer of `kind` for `url` is kept.
    fn kept(&self, kind: &str, url: &str) -> PathBuf {
        let name: String = url
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || ".-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        Path::new(&self.cache).join(format!("{name}.{kind}"))
    }
}

/// The next page's address in a `Link` header line.
fn next_link(header: &str) -> Option<String> {
    let (name, value) = header.split_once(':')?;
    if !name.trim().eq_ignore_ascii_case("link") {
        return None;
    }
    value.split(',').find_map(|link| {
        let (url, parameters) = link.trim().strip_prefix('<')?.split_once('>')?;
        parameters.contains("rel=\"next\"").then(|| url.to_owned())
    })
}

/// Writes JSON a record to a line, for a corpus whose changes read well in a
/// diff: an object four or more deep, and everything in it, goes on one
/// line, and what holds it is indented.
#[derive(Default)]
struct OneRecordPerLine {
    /// Whether each array or object open now holds anything yet.
    open: Vec<bool>,
    /// How deep the object on one line begins, while one is being written.
    record: Option<usize>,
}

impl OneRecordPerLine {
    const RECORD_DEPTH: usize = 4;

    fn begin<W: ?Sized + Write>(&mut self, writer: &mut W, bracket: &[u8]) -> io::Result<()> {
        self.open.push(false);
        writer.write_all(bracket)
    }

    fn end<W: ?Sized + Write>(&mut self, writer: &mut W, bracket: &[u8]) -> io::Result<()> {
        let held = self.open.pop().unwrap_or_default();
        if self.record == Some(self.open.len() + 1) {
            self.record = None;
        } else if self.record.is_none() && held {
            self.new_line(writer)?;
        }
        writer.write_all(bracket)
    }

    /// Before each element or key: a comma after the first, then a new line
    /// unless on a record's line.
    fn next<W: ?Sized + Write>(&mut self, writer: &mut W, first: bool) -> io::Result<()> {
        if !first {
            writer.write_all(b",")?;
        }
        if let Some(held) = self.open.last_mut() {
            *held = true;
        }
        if self.record.is_none() {
            self.new_line(writer)?;
        }
        Ok(())
    }

    fn new_line<W: ?Sized + Write>(&self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b"\n")?;
        writer.write_all(&b"  ".repeat(self.open.len()))
    }
}

impl Formatter for OneRecordPerLine {
    fn begin_array<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.begin(writer, b"[")
    }

    fn end_array<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.end(writer, b"]")
    }

    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.next(writer, first)
    }

    fn begin_object<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        if self.record.is_none() && self.open.len() + 1 >= Self::RECORD_DEPTH {
            self.record = Some(self.open.len() + 1);
        }
        self.begin(writer, b"{")
    }

    fn end_object<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.end(writer, b"}")
    }

    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.next(writer, first)
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(if self.record.is_some() { b":" } else { b": " })
    }
}
