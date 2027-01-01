// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sources, read live over HTTPS, and the machine's hardware.
//! [`Web::keeping_in`] says what is kept between runs.

mod flaws;
pub(crate) mod reports;
mod upkeep;

use flaws::FlawLists;
use reports::ProblemReports;
use upkeep::Mirror;

use crate::hardware::Sysfs;
use crate::plan::ArchivedBuild;
use crate::planner::Relations;
use crate::rules::Rules;
use crate::sources::{
    Archive, Aur, AurPackage, Downloaded, Issue, News, NewsItem, Release, Releases, Sources,
    Tracker, Unavailable, Upkeep,
};
use curl::easy::{Easy, List};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const USER_AGENT: &str = concat!("saferupdate/", env!("CARGO_PKG_VERSION"));

/// The most pages of open issues read. Stopping short could miss a report,
/// so a tracker with more counts as unreadable.
const MAX_ISSUE_PAGES: usize = 10;

/// The most bytes read of any other answer; the largest, a page of 100 issues,
/// is well under 1 MiB.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

const MAX_REDIRECTS: usize = 5;

/// The most bytes read of a package from a release.
const MAX_PACKAGE_BYTES: usize = 256 * 1024 * 1024;

const TIMEOUT: Duration = Duration::from_secs(60);

const PACKAGE_TIMEOUT: Duration = Duration::from_secs(600);

/// The most bytes read of a news item's page; CachyOS's run to 50 KiB.
const MAX_PAGE_BYTES: usize = 1024 * 1024;

/// The longest a news item's page may take, which a plan waits for.
const PAGE_TIMEOUT: Duration = Duration::from_secs(20);

/// The longest a `.SRCINFO` may take, which a check waits for.
const SRCINFO_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a news item's page sent with no version is used again without
/// asking, in seconds: a post edited in its window is seen the next day.
const PAGE_FRESH_FOR: i64 = 24 * 3600;

const GITHUB_API: &str = "https://api.github.com/";

/// What GitHub's REST API asks to be sent.
const GITHUB_HEADERS: [&str; 2] = [
    "Accept: application/vnd.github+json",
    "X-GitHub-Api-Version: 2022-11-28",
];

/// The longest GitHub is left unasked when it stops answering, in seconds: its
/// limits reset within the hour, and a longer wait, kept between runs, could
/// keep a report unread for days.
const LONGEST_LIMIT: i64 = 3_600;

/// How long GitHub is left unasked after it refuses without saying how long,
/// in seconds: at least a minute, as it documents.
const UNNAMED_LIMIT: i64 = 60;

/// The sources the rules read, live.
pub struct Web {
    tracker: GitHubTracker,
    reports: ProblemReports,
    flaws: FlawLists,
    archive: CachyArchive,
    aur: AurRpc,
    news: Feeds,
    hardware: Sysfs,
    releases: GitHubReleases,
    /// The releases read in place of those, if any.
    given: Option<GivenReleases>,
}

impl Web {
    /// The sources where `rules` say they are.
    #[must_use]
    pub fn new(rules: &Rules) -> Self {
        Self {
            tracker: GitHubTracker {
                url: format!(
                    "{GITHUB_API}repos/{}/issues?state=open&per_page=100",
                    rules.tracker_repository()
                ),
                http: Http::default(),
                fresh_for: rules.tracker_fresh_for(),
                kept: None,
                read: None,
            },
            reports: ProblemReports::new(rules),
            flaws: FlawLists::new(rules),
            archive: CachyArchive {
                url: rules.archive_url().to_owned(),
                http: Http::default(),
                listings: HashMap::new(),
                relations: HashMap::new(),
            },
            aur: AurRpc {
                url: rules.aur_rpc_url().to_owned(),
                web: rules.aur_git().trim_end_matches('/').to_owned(),
                http: Http::default(),
                pages: Http {
                    timeout: SRCINFO_TIMEOUT,
                    ..Http::default()
                },
                mirror: Mirror::new(rules),
                failed: None,
            },
            news: Feeds {
                http: Http::default(),
                read: HashMap::new(),
                pages: Http {
                    timeout: PAGE_TIMEOUT,
                    max_body: MAX_PAGE_BYTES,
                    ..Http::default()
                },
                kept: None,
                last_run: None,
                texts: BTreeMap::new(),
            },
            hardware: Sysfs::default(),
            releases: GitHubReleases {
                asking: Http::default(),
                downloading: Http {
                    timeout: PACKAGE_TIMEOUT,
                    ..Http::default()
                },
                kept: None,
                scratch: None,
                failed: Vec::new(),
            },
            given: None,
        }
    }

    /// Reads GateIron's releases from `dir`, when one is given, in place of
    /// GitHub: each file as `DIR/TAG/FILE`, its signature beside it as
    /// `FILE.signature`.
    #[must_use]
    pub fn with_releases_in(mut self, dir: Option<&Path>) -> Self {
        self.given = dir.map(|dir| GivenReleases(dir.to_owned()));
        self
    }

    /// Keeps in `dir`, between runs, the tracker's pages, the reports, the
    /// flaws, what the AUR's maintainers did, the news items' pages and the
    /// releases downloaded.
    #[must_use]
    pub fn keeping_in(mut self, dir: &Path) -> Self {
        self.tracker.kept = Some(dir.join("tracker.json"));
        self.reports.keep_in(dir);
        self.flaws.keep_in(dir);
        self.aur.mirror.keep_in(dir);
        self.news.kept = Some(dir.join("news-pages.json"));
        self.releases.kept = Some(dir.join("gateiron"));
        self
    }

    /// The sources, for planning.
    pub fn sources(&mut self) -> Sources<'_> {
        Sources {
            tracker: &mut self.tracker,
            reports: &mut self.reports,
            flaws: &mut self.flaws,
            archive: &mut self.archive,
            aur: &mut self.aur,
            news: &mut self.news,
            hardware: &mut self.hardware,
            releases: match &mut self.given {
                Some(given) => given,
                None => &mut self.releases,
            },
        }
    }

    /// What could not be read, but for the reports and the flaws, whose
    /// answers say what they miss.
    #[must_use]
    pub fn unavailable(&self) -> Vec<&Unavailable> {
        let tracker = self.tracker.read.iter();
        let listings = self.archive.listings.values();
        let relations = self.archive.relations.values();
        let news = self.news.read.values();
        let pages = self.news.texts.values();
        let mut failures: Vec<&Unavailable> = tracker
            .filter_map(|read| read.as_ref().err())
            .chain(listings.filter_map(|read| read.as_ref().err()))
            .chain(relations.filter_map(|read| read.as_ref().err()))
            .chain(&self.aur.failed)
            .chain(news.filter_map(|read| read.as_ref().err()))
            .chain(pages.filter_map(|read| read.as_ref().err()))
            .chain(&self.releases.failed)
            .collect();
        failures.sort_by(|a, b| a.location.cmp(&b.location));
        failures
    }
}

/// CachyOS's kernel tracker, through GitHub's REST API, which allows 60
/// requests an hour without signing in.
struct GitHubTracker {
    url: String,
    http: Http,
    /// How long pages kept are used again without asking.
    fresh_for: Duration,
    /// Where the pages are kept between runs, if they are.
    kept: Option<PathBuf>,
    read: Option<Result<Vec<Issue>, Unavailable>>,
}

impl Tracker for GitHubTracker {
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
        let Self {
            url,
            http,
            fresh_for,
            kept,
            read,
        } = self;
        read.get_or_insert_with(|| {
            let mut pages = kept.as_deref().map(Pages::load).unwrap_or_default();
            let issues = pages.read(
                url,
                GITHUB_API,
                http,
                &GITHUB_HEADERS,
                *fresh_for,
                |_| true,
                parse_issues,
            );
            if let Some(path) = kept {
                // Losing the pages costs only their sending again.
                let _ = pages.save(path);
            }
            issues
        })
        .clone()
    }
}

/// A list's pages as last sent, kept between runs.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Pages<T> {
    by_address: BTreeMap<String, Page<T>>,
    /// When they were last read whole, in seconds since the Unix epoch.
    read_at: Option<i64>,
    /// When GitHub said it would answer again, in seconds since the Unix
    /// epoch, after it stopped answering.
    limited_until: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Page<T> {
    etag: Option<String>,
    issues: Vec<T>,
    /// The next page's address.
    next: Option<String>,
}

impl<T: Clone> Page<T> {
    /// Its issues up to the first that is not wanted, where the list ends, and
    /// the next page's address, if the list goes on.
    fn wanted(&self, is_wanted: impl Fn(&T) -> bool) -> (&[T], Option<&str>) {
        match self.issues.iter().position(|issue| !is_wanted(issue)) {
            Some(end) => (&self.issues[..end], None),
            None => (&self.issues, self.next.as_deref()),
        }
    }
}

/// What is kept of a list.
struct KeptIssues<T> {
    issues: Vec<T>,
    /// Whether that is all of it.
    is_whole: bool,
}

impl<T: Clone + Default + Serialize + DeserializeOwned> Pages<T> {
    /// The pages kept in `path`, or none when they cannot be read.
    fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec(self).map_err(io::Error::other)?;
        crate::atomic::write(path, &json, 0o644)
    }

    /// Every issue from `first` and the pages after it to the first that is
    /// not wanted: as kept, when they were read whole less than `fresh_for`
    /// before `now`, or else as `ask` gives them. `ask` is given a page's
    /// address and the version kept of it, if any, and returns none when it has
    /// not changed since. Once GitHub stops answering, it is not asked until it
    /// said it would again.
    fn open_issues(
        &mut self,
        first: &str,
        now: i64,
        fresh_for: Duration,
        is_wanted: impl Fn(&T) -> bool,
        mut ask: impl FnMut(&str, Option<&str>) -> Result<Option<Page<T>>, Failure>,
    ) -> Result<Vec<T>, Unavailable> {
        if let Some(issues) = self.fresh(first, now, fresh_for, &is_wanted) {
            return Ok(issues);
        }
        if let Some(until) = self.limited_until.filter(|&until| now < until) {
            return Err(Failure::Limited { until }.at(first));
        }
        self.limited_until = None;
        let mut read = BTreeMap::new();
        let mut issues = Vec::new();
        let mut next = Some(first.to_owned());
        for _ in 0..MAX_ISSUE_PAGES {
            let Some(url) = next.take() else {
                self.by_address = read;
                self.read_at = Some(now);
                return Ok(issues);
            };
            let kept = self.by_address.get(&url);
            let page = match ask(&url, kept.and_then(|page| page.etag.as_deref())) {
                Ok(Some(page)) => page,
                Ok(None) => kept
                    .cloned()
                    .ok_or_else(|| Unavailable::new(&url, "unchanged from a page never sent"))?,
                Err(Failure::Limited { until }) => {
                    self.limited_until = Some(until);
                    return Err(Failure::Limited { until }.at(&url));
                }
                Err(failure) => return Err(failure.at(&url)),
            };
            // Kept whole: more of it may be wanted when it is next read.
            let (wanted, after) = page.wanted(&is_wanted);
            issues.extend_from_slice(wanted);
            next = after.map(str::to_owned);
            read.insert(url, page);
        }
        match next {
            None => {
                self.by_address = read;
                self.read_at = Some(now);
                Ok(issues)
            }
            Some(page) => Err(Unavailable::new(page, "more open issues than are read")),
        }
    }

    /// Every wanted issue from `first` on as kept, if they were read whole less
    /// than `fresh_for` before `now`. A clock set back makes them stale.
    fn fresh(
        &self,
        first: &str,
        now: i64,
        fresh_for: Duration,
        is_wanted: impl Fn(&T) -> bool,
    ) -> Option<Vec<T>> {
        let age = u64::try_from(now - self.read_at?).ok()?;
        let kept = self.last(first, is_wanted);
        (age < fresh_for.as_secs() && kept.is_whole).then_some(kept.issues)
    }

    /// The wanted issues kept, from `first` on. They end early when more are
    /// wanted than at the last reading.
    fn last(&self, first: &str, is_wanted: impl Fn(&T) -> bool) -> KeptIssues<T> {
        let mut issues = Vec::new();
        let mut next = Some(first);
        for _ in 0..MAX_ISSUE_PAGES {
            let Some(page) = next.and_then(|url| self.by_address.get(url)) else {
                break;
            };
            let (wanted, after) = page.wanted(&is_wanted);
            issues.extend_from_slice(wanted);
            next = after;
        }
        KeptIssues {
            issues,
            is_whole: next.is_none(),
        }
    }

    /// Every issue from `first` to the first that is not wanted, as
    /// [`Self::open_issues`] says. The pages after the first must be on the
    /// same `api`.
    #[expect(clippy::too_many_arguments, reason = "each list has its own")]
    fn read(
        &mut self,
        first: &str,
        api: &str,
        http: &mut Http,
        headers: &[&str],
        fresh_for: Duration,
        is_wanted: impl Fn(&T) -> bool,
        parse: impl Fn(&[u8]) -> Result<Vec<T>, serde_json::Error>,
    ) -> Result<Vec<T>, Unavailable> {
        self.open_issues(first, now(), fresh_for, is_wanted, |page, etag| {
            let changed = etag.map(|etag| format!("If-None-Match: {etag}"));
            let headers: Vec<&str> = headers.iter().copied().chain(changed.as_deref()).collect();
            let Some(response) = http.get_if_changed(page, &headers)? else {
                return Ok(None);
            };
            let issues =
                parse(&response.body).map_err(|error| Failure::unavailable(page, error))?;
            if response
                .next
                .as_ref()
                .is_some_and(|next| !next.starts_with(api))
            {
                return Err(Failure::unavailable(
                    page,
                    "its next page is on another site",
                ));
            }
            Ok(Some(Page {
                etag: response.etag,
                issues,
                next: response.next,
            }))
        })
    }
}

/// CachyOS's archive: a directory listing for each repository.
struct CachyArchive {
    url: String,
    http: Http,
    listings: HashMap<String, Result<Vec<Listed>, Unavailable>>,
    relations: HashMap<String, Result<Relations, Unavailable>>,
}

impl Archive for CachyArchive {
    fn builds(
        &mut self,
        repository: &str,
        package: &str,
    ) -> Result<Vec<ArchivedBuild>, Unavailable> {
        let directory = format!("{}{repository}/", self.url);
        let Self { http, listings, .. } = self;
        let listing = listings
            .entry(repository.to_owned())
            .or_insert_with(|| {
                let response = http
                    .get(&directory, &[])
                    .map_err(|failure| failure.at(&directory))?;
                Ok(fancy_listing(&String::from_utf8_lossy(&response.body)))
            })
            .as_ref()
            .map_err(Clone::clone)?;
        Ok(listing
            .iter()
            .filter_map(|listed| {
                Some(ArchivedBuild {
                    name: package.to_owned(),
                    version: version_of(&listed.file, package)?,
                    repository: repository.to_owned(),
                    url: format!("{directory}{}", listed.href),
                    published: listed.date,
                    size: listed.size,
                })
            })
            .collect())
    }

    fn relations(&mut self, build: &ArchivedBuild) -> Result<Relations, Unavailable> {
        let Self {
            http, relations, ..
        } = self;
        relations
            .entry(build.url.clone())
            .or_insert_with(|| {
                http.pkginfo(&build.url)
                    .map(|pkginfo| pkginfo.relations)
                    .map_err(|failure| failure.at(&build.url))
            })
            .clone()
    }
}

/// The AUR's RPC interface, asked for every package at once: the AUR allows a
/// few thousand requests a day from one address. Each question is asked
/// afresh, since one asked again is asked to see what changed.
struct AurRpc {
    url: String,
    /// The AUR's web address.
    web: String,
    pages: Http,
    http: Http,
    mirror: Mirror,
    /// Why it could not be read, the last time it could not.
    failed: Option<Unavailable>,
}

impl AurRpc {
    /// Keeps why the AUR could not be read, should `answer` say it could not.
    fn noting<T>(&mut self, answer: Result<T, Unavailable>) -> Result<T, Unavailable> {
        if let Err(unavailable) = &answer {
            self.failed = Some(unavailable.clone());
        }
        answer
    }
}

impl Aur for AurRpc {
    fn info(&mut self, names: &[String]) -> Result<Vec<AurPackage>, Unavailable> {
        let url = format!("{}/info", self.url);
        let form: String = names
            .iter()
            .map(|name| format!("arg[]={}", percent_encode(name)))
            .collect::<Vec<_>>()
            .join("&");
        let answer = self
            .http
            .post(&url, &form)
            .map_err(|failure| failure.at(&url))
            .and_then(|response| {
                parse_aur_answer(&response.body, "multiinfo")
                    .map_err(|error| Unavailable::new(&url, error))
            });
        self.noting(answer)
    }

    /// The search's answer leaves out what the packages it finds depend on, so
    /// they are asked for again by name.
    fn providers(&mut self, name: &str) -> Result<Vec<AurPackage>, Unavailable> {
        let url = format!("{}/search/{}?by=provides", self.url, percent_encode(name));
        let found = self
            .http
            .get(&url, &[])
            .map_err(|failure| failure.at(&url))
            .and_then(|response| {
                parse_aur_answer(&response.body, "search")
                    .map_err(|error| Unavailable::new(&url, error))
            });
        let names: Vec<String> = self
            .noting(found)?
            .into_iter()
            .map(|found| found.name)
            .collect();
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let answers = self.info(&names)?;
        Ok(answers
            .into_iter()
            .filter(|answer| {
                answer
                    .provides
                    .iter()
                    .any(|provide| alpm::Depend::new(provide.as_str()).name() == name)
            })
            .collect())
    }

    fn srcinfo(&mut self, base: &str) -> Result<Option<String>, Unavailable> {
        let url = format!(
            "{}/cgit/aur.git/plain/.SRCINFO?h={}",
            self.web,
            percent_encode(base)
        );
        match self.pages.get(&url, &[]) {
            Ok(response) => Ok(Some(String::from_utf8_lossy(&response.body).into_owned())),
            Err(Failure::NotFound) => Ok(None),
            Err(failure) => Err(failure.at(&url)),
        }
    }

    fn upkeep(&mut self, package: &AurPackage, settled: i64) -> Upkeep {
        self.mirror.upkeep(package, settled)
    }
}

/// The packages in an answer of type `kind` from the AUR's RPC interface. One
/// that came in part is an error: a package missing from it is taken as gone
/// from the AUR.
fn parse_aur_answer(body: &[u8], kind: &str) -> Result<Vec<AurPackage>, String> {
    #[derive(Deserialize)]
    struct Answer {
        #[serde(rename = "type")]
        kind: String,
        #[serde(default)]
        error: Option<String>,
        #[serde(rename = "resultcount")]
        count: usize,
        #[serde(default)]
        results: Vec<AurPackage>,
    }
    let answer: Answer = serde_json::from_slice(body).map_err(|error| error.to_string())?;
    match (answer.kind.as_str(), answer.error) {
        (answered, _) if answered == kind && answer.results.len() == answer.count => {
            Ok(answer.results)
        }
        (answered, _) if answered == kind => Err(format!(
            "{} of the {} packages the AUR answered with",
            answer.results.len(),
            answer.count
        )),
        (_, Some(error)) => Err(format!("the AUR answered: {error}")),
        (answered, None) => Err(format!("an answer of type {answered:?}")),
    }
}

pub(crate) fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            byte => format!("%{byte:02X}"),
        })
        .collect()
}

/// GateIron's releases, read through the redirect GitHub answers
/// `releases/latest/download/` with. Temporary, with [`Releases`].
struct GitHubReleases {
    /// For where `releases/latest` leads.
    asking: Http,
    downloading: Http,
    /// Where downloads are kept between runs, if they are.
    kept: Option<PathBuf>,
    /// Where they are kept otherwise, for as long as this lives.
    scratch: Option<tempfile::TempDir>,
    failed: Vec<Unavailable>,
}

impl Releases for GitHubReleases {
    fn latest(&mut self, latest: &str) -> Result<Release, Unavailable> {
        let answer = self
            .asking
            .location(latest)
            .map_err(|failure| failure.at(latest))
            .and_then(|location| {
                Release::from_redirect(latest, &location).ok_or_else(|| {
                    Unavailable::new(
                        latest,
                        format!("it leads to {location}, which is not a release of it"),
                    )
                })
            });
        if let Err(unavailable) = &answer {
            self.failed.push(unavailable.clone());
        }
        answer
    }

    fn download(&mut self, release: &Release) -> Result<Downloaded, Unavailable> {
        let answer = self.fetch(release);
        if let Err(unavailable) = &answer {
            self.failed.push(unavailable.clone());
        }
        answer
    }

    fn keeps(&self, release: &Release) -> bool {
        let name = release.url.rsplit('/').next();
        let file = self.kept.iter().zip(name);
        file.map(|(kept, name)| kept.join(&release.tag).join(name))
            .any(|file| file.is_file())
    }
}

impl GitHubReleases {
    /// Downloads `release`'s file, unless it is kept already, and its
    /// signature afresh, as `DIR/TAG/FILE` and `FILE.signature`, and forgets
    /// the other releases of the file.
    fn fetch(&mut self, release: &Release) -> Result<Downloaded, Unavailable> {
        let failed = |error: io::Error| Unavailable::new(&release.url, error);
        let (_, name) = release
            .url
            .rsplit_once('/')
            .ok_or_else(|| Unavailable::new(&release.url, "it names no file"))?;
        let dir = match (&self.kept, &mut self.scratch) {
            (Some(kept), _) => kept.clone(),
            (None, Some(scratch)) => scratch.path().to_owned(),
            (None, scratch @ None) => scratch
                .insert(tempfile::tempdir().map_err(failed)?)
                .path()
                .to_owned(),
        };
        forget_other_releases(&dir, &release.tag, name);
        let file = dir.join(&release.tag).join(name);
        if !file.is_file() {
            self.downloading
                .download(&release.url, &file)
                .map_err(|failure| failure.at(&release.url))?;
        }
        // Not FILE.sig, which libalpm would check against pacman's keyring
        // as it loads the file, and refuse.
        let signature = dir.join(&release.tag).join(format!("{name}.signature"));
        let signature_url = format!("{}.sig", release.url);
        let signature = match self.downloading.download(&signature_url, &signature) {
            Ok(()) => Some(signature),
            Err(Failure::NotFound) => {
                let _ = fs::remove_file(&signature);
                None
            }
            Err(failure) => return Err(failure.at(&signature_url)),
        };
        Ok(Downloaded { file, signature })
    }
}

/// GateIron's releases in a directory, for tests.
struct GivenReleases(PathBuf);

impl Releases for GivenReleases {
    fn latest(&mut self, latest: &str) -> Result<Release, Unavailable> {
        let (repository, name) = latest
            .split_once("/releases/latest/download/")
            .ok_or_else(|| Unavailable::new(latest, "it names no release"))?;
        let tags = fs::read_dir(&self.0).map_err(|error| Unavailable::new(latest, error))?;
        tags.flatten()
            .filter(|tag| tag.path().join(name).exists())
            .filter_map(|tag| tag.file_name().into_string().ok())
            .max_by(|one, other| alpm::vercmp(one.as_str(), other.as_str()))
            .map(|tag| Release {
                url: format!("{repository}/releases/download/{tag}/{name}"),
                tag,
            })
            .ok_or_else(|| Unavailable::new(latest, "it has no release"))
    }

    fn download(&mut self, release: &Release) -> Result<Downloaded, Unavailable> {
        let (_, name) = release
            .url
            .rsplit_once('/')
            .ok_or_else(|| Unavailable::new(&release.url, "it names no file"))?;
        let dir = self.0.join(&release.tag);
        let signature = dir.join(format!("{name}.signature"));
        Ok(Downloaded {
            file: dir.join(name),
            signature: signature.exists().then_some(signature),
        })
    }

    fn keeps(&self, _: &Release) -> bool {
        false
    }
}

/// Removes every release of the file `name` kept in `dir` but `tag`.
fn forget_other_releases(dir: &Path, tag: &str, name: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name() == tag {
            continue;
        }
        let release = entry.path();
        for file in [name.to_owned(), format!("{name}.signature")] {
            let _ = fs::remove_file(release.join(file));
        }
        // Fails while it keeps another package's release.
        let _ = fs::remove_dir(&release);
    }
}

/// News feeds, in RSS, and their items' pages. The pages asked for in a run
/// are kept for the next, and no others.
struct Feeds {
    http: Http,
    read: HashMap<String, Result<Vec<NewsItem>, Unavailable>>,
    pages: Http,
    /// Where the pages are kept between runs.
    kept: Option<PathBuf>,
    /// The pages kept by the last run, once read.
    last_run: Option<BTreeMap<String, KeptPage>>,
    /// Each page asked for in this run, by its address.
    texts: BTreeMap<String, Result<KeptPage, Unavailable>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct KeptPage {
    etag: Option<String>,
    /// When it was sent, in seconds since the Unix epoch.
    sent: i64,
    text: String,
}

impl News for Feeds {
    fn items(&mut self, url: &str) -> Result<Vec<NewsItem>, Unavailable> {
        let Self { http, read, .. } = self;
        read.entry(url.to_owned())
            .or_insert_with(|| {
                let response = http.get(url, &[]).map_err(|failure| failure.at(url))?;
                parse_rss(&String::from_utf8_lossy(&response.body))
                    .map_err(|error| Unavailable::new(url, error))
            })
            .clone()
    }

    fn page(&mut self, url: &str) -> Result<String, Unavailable> {
        if let Some(read) = self.texts.get(url) {
            return read.clone().map(|page| page.text);
        }
        let kept_path = self.kept.as_deref();
        let kept = self
            .last_run
            .get_or_insert_with(|| {
                kept_path
                    .and_then(|path| fs::read(path).ok())
                    .and_then(|json| serde_json::from_slice(&json).ok())
                    .unwrap_or_default()
            })
            .remove(url);
        let pages = &mut self.pages;
        let read = KeptPage::read(url, kept, now(), |headers| {
            pages.get_if_changed(url, headers)
        });
        self.texts.insert(url.to_owned(), read.clone());
        read.map(|page| page.text)
    }
}

impl KeptPage {
    /// The page at `url`, its tags left out: `kept` while it is fresh, or when
    /// `ask`, given the headers that ask whether it has changed, returns none;
    /// otherwise as `ask` gives it. One kept with its version is always asked
    /// about.
    fn read(
        url: &str,
        kept: Option<Self>,
        now: i64,
        ask: impl FnOnce(&[&str]) -> Result<Option<Response>, Failure>,
    ) -> Result<Self, Unavailable> {
        let if_changed = match &kept {
            Some(page) => match &page.etag {
                Some(etag) => vec![format!("If-None-Match: {etag}")],
                None if now - page.sent < PAGE_FRESH_FOR => return Ok(page.clone()),
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        let headers: Vec<&str> = if_changed.iter().map(String::as_str).collect();
        match ask(&headers) {
            Ok(Some(response)) => Ok(Self {
                etag: response.etag,
                sent: now,
                text: without_tags(&String::from_utf8_lossy(&response.body)),
            }),
            Ok(None) => {
                kept.ok_or_else(|| Unavailable::new(url, "unchanged from a page never sent"))
            }
            Err(failure) => Err(failure.at(url)),
        }
    }
}

/// The planner asks for pages one at a time and never says it is done, so
/// the pages are kept as the run's sources are let go.
impl Drop for Feeds {
    fn drop(&mut self) {
        if let Some(path) = &self.kept
            && !self.texts.is_empty()
        {
            // A page that could not be kept is only asked for again.
            let _ = self.keep(path);
        }
    }
}

impl Feeds {
    fn keep(&self, path: &Path) -> io::Result<()> {
        let pages: BTreeMap<&String, &KeptPage> = self
            .texts
            .iter()
            .filter_map(|(url, read)| Some((url, read.as_ref().ok()?)))
            .collect();
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec(&pages).map_err(io::Error::other)?;
        crate::atomic::write(path, &json, 0o644)
    }
}

/// The items of an RSS feed. One with no date is left out, since it cannot be
/// told recent.
fn parse_rss(xml: &str) -> Result<Vec<NewsItem>, roxmltree::Error> {
    let document = roxmltree::Document::parse(xml)?;
    let parser = jiff::fmt::rfc2822::DateTimeParser::new();
    Ok(document
        .descendants()
        .filter(|node| node.has_tag_name("item"))
        .filter_map(|item| {
            let text = |tag: &str| {
                item.children()
                    .find(|child| child.has_tag_name(tag))
                    .and_then(|child| child.text())
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned()
            };
            let published = parser.parse_timestamp(text("pubDate")).ok()?.as_second();
            let link = text("link");
            let guid = text("guid");
            Some(NewsItem {
                id: if guid.is_empty() { link.clone() } else { guid },
                title: text("title"),
                link,
                published,
                body: without_tags(&text("description")),
            })
        })
        .collect())
}

/// HTML as text, a space in place of each tag.
fn without_tags(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                text.push(' ');
            }
            c if !in_tag => text.push(c),
            _ => {}
        }
    }
    text
}

/// A package file in a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    /// As the listing gives it, `%XX` escapes and all.
    href: String,
    file: String,
    /// When it was put there, in seconds since the Unix epoch.
    date: i64,
    /// In bytes, as closely as the listing says.
    size: Option<u64>,
}

impl Listed {
    /// `date` is in UTC, as `2026-Dec-16 14:18`, and `size` as `151.4 MiB`.
    fn new(href: &str, size: &str, date: &str) -> Option<Self> {
        let file = percent_decode(href)?;
        uncompressed(&file)?;
        let date = DateTime::strptime("%Y-%b-%d %H:%M", date.trim()).ok()?;
        Some(Self {
            href: href.to_owned(),
            file,
            date: TimeZone::UTC.to_timestamp(date).ok()?.as_second(),
            size: listed_size(size),
        })
    }
}

/// The bytes in a size such as `151.4 MiB` or `438 B`.
fn listed_size(size: &str) -> Option<u64> {
    let (number, unit) = size.trim().split_once(' ')?;
    let unit: u64 = match unit {
        "B" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        _ => return None,
    };
    let (whole, decimals) = number.split_once('.').unwrap_or((number, "0"));
    let ten_to = 10_u64.checked_pow(decimals.len().try_into().ok()?)?;
    let part = decimals.parse::<u64>().ok()?.checked_mul(unit)? / ten_to;
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(unit)?
        .checked_add(part)
}

/// The package files in a listing by nginx's fancyindex module, which
/// CachyOS's archive uses.
fn fancy_listing(html: &str) -> Vec<Listed> {
    html.split("<td colspan=\"2\" class=\"link\"><a href=\"")
        .skip(1)
        .filter_map(|row| {
            let (href, rest) = row.split_once('"')?;
            let size = rest
                .split_once("<td class=\"size\">")
                .and_then(|(_, size)| size.split_once('<'))
                .map_or("", |(size, _)| size);
            let (_, date) = rest.split_once("<td class=\"date\">")?;
            let (date, _) = date.split_once('<')?;
            Listed::new(href, size, date)
        })
        .collect()
}

/// A package file's name without `.pkg.tar.*`, or none for any other file, a
/// signature included.
fn uncompressed(file: &str) -> Option<&str> {
    let (name, compression) = file.split_once(".pkg.tar.")?;
    (compression != "sig" && !compression.contains('.')).then_some(name)
}

/// The version in the name of a package file, `name-pkgver-pkgrel-arch`, if
/// it is a build of `package`.
fn version_of(file: &str, package: &str) -> Option<String> {
    let rest = uncompressed(file)?
        .strip_prefix(package)?
        .strip_prefix('-')?;
    let mut fields = rest.rsplitn(3, '-');
    let (_arch, pkgrel, pkgver) = (fields.next()?, fields.next()?, fields.next()?);
    // A longer name that starts with this one leaves a hyphen in pkgver.
    (!pkgver.is_empty() && !pkgver.contains('-')).then(|| format!("{pkgver}-{pkgrel}"))
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

/// The open issues on a page of GitHub's issue list, which includes pull
/// requests.
fn parse_issues(body: &[u8]) -> Result<Vec<Issue>, serde_json::Error> {
    #[derive(Deserialize)]
    struct Item {
        number: u64,
        title: String,
        created_at: Timestamp,
        pull_request: Option<IgnoredAny>,
    }
    let items: Vec<Item> = serde_json::from_slice(body)?;
    Ok(items
        .into_iter()
        .filter(|item| item.pull_request.is_none())
        .map(|item| Issue {
            number: item.number,
            title: item.title,
            opened: item.created_at.as_second(),
        })
        .collect())
}

/// What a package file's `.PKGINFO` says that the rules read.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PkgInfo {
    /// The package's name.
    pub name: String,
    /// Its version.
    pub version: String,
    /// When it was built, in seconds since the Unix epoch.
    pub built: i64,
    /// How it relates to other packages.
    pub relations: Relations,
}

impl PkgInfo {
    fn parse(text: &str) -> Self {
        let mut pkginfo = Self::default();
        let relations = &mut pkginfo.relations;
        for (key, value) in text.lines().filter_map(|line| line.split_once(" = ")) {
            let value = value.to_owned();
            match key {
                "pkgname" => pkginfo.name = value,
                "pkgver" => pkginfo.version = value,
                "builddate" => pkginfo.built = value.parse().unwrap_or_default(),
                "pkgbase" => relations.base = value,
                "group" => relations.groups.push(value),
                "depend" => relations.depends.push(value),
                "provides" => relations.provides.push(value),
                _ => {}
            }
        }
        pkginfo
    }

    /// What the `.PKGINFO` of the package file at `path` says.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, or is not a package.
    pub fn read(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut reader = PkgInfoReader::new()?;
        let mut chunk = vec![0; 64 * 1024];
        loop {
            let read = io::Read::read(&mut file, &mut chunk)?;
            if read == 0 {
                return Err(missing());
            }
            if let Some(pkginfo) = reader.feed(&chunk[..read])? {
                return Ok(pkginfo);
            }
        }
    }
}

/// Reads a package file's `.PKGINFO` from its bytes as they arrive, so that no
/// more of the file is fetched than comes before it. makepkg puts it after
/// `.BUILDINFO` and `.MTREE`, and a kernel's `.MTREE` is over 350 KiB
/// compressed.
pub struct PkgInfoReader {
    decoder: zstd::stream::raw::Decoder<'static>,
    read: usize,
    /// The tar archive, decompressed so far.
    archive: Vec<u8>,
    /// Where the next entry's header begins in it.
    next: usize,
}

impl PkgInfoReader {
    /// The most of a package file read, and of the archive it decompresses
    /// to, before `.PKGINFO` counts as missing.
    pub const CAP: usize = 4 * 1024 * 1024;

    const BLOCK: usize = 512;

    /// # Errors
    ///
    /// When zstd cannot make a decoder.
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            decoder: zstd::stream::raw::Decoder::new()?,
            read: 0,
            archive: Vec::new(),
            next: 0,
        })
    }

    /// Takes the next bytes of the file: what `.PKGINFO` says once it is
    /// all read, until then none.
    ///
    /// # Errors
    ///
    /// When the file is not a zstd-compressed tar archive, or has no
    /// `.PKGINFO` within [`Self::CAP`].
    pub fn feed(&mut self, bytes: &[u8]) -> io::Result<Option<PkgInfo>> {
        use zstd::stream::raw::{InBuffer, Operation, OutBuffer};
        self.read = self.read.saturating_add(bytes.len());
        let mut input = InBuffer::around(bytes);
        let mut scratch = vec![0; 64 * 1024];
        loop {
            // The output is capped as it is produced: a small file can
            // decompress to far more than the cap.
            let room = (Self::CAP + 1 - self.archive.len()).min(scratch.len());
            let mut output = OutBuffer::around(&mut scratch[..room]);
            self.decoder.run(&mut input, &mut output)?;
            let written = output.pos();
            self.archive.extend_from_slice(&scratch[..written]);
            if let Some(pkginfo) = self.entries()? {
                return Ok(Some(pkginfo));
            }
            if self.archive.len() > Self::CAP {
                return Err(missing());
            }
            if input.pos == bytes.len() && written < room {
                return if self.read > Self::CAP {
                    Err(missing())
                } else {
                    Ok(None)
                };
            }
        }
    }

    /// Walks the entries whose headers have arrived, to `.PKGINFO`. Their
    /// sizes come from the file, so no sum of them may overflow.
    fn entries(&mut self) -> io::Result<Option<PkgInfo>> {
        loop {
            let end = self.next.checked_add(Self::BLOCK).ok_or_else(missing)?;
            let Some(block) = self.archive.get(self.next..end) else {
                return Ok(None);
            };
            if block.iter().all(|&byte| byte == 0) {
                return Err(missing());
            }
            let header = tar::Header::from_byte_slice(block);
            let size = usize::try_from(header.entry_size()?).map_err(|_| missing())?;
            if header.path()? == Path::new(".PKGINFO") {
                let text_end = end.checked_add(size).ok_or_else(missing)?;
                let Some(text) = self.archive.get(end..text_end) else {
                    return Ok(None);
                };
                return Ok(Some(PkgInfo::parse(&String::from_utf8_lossy(text))));
            }
            let padded = size
                .div_ceil(Self::BLOCK)
                .checked_mul(Self::BLOCK)
                .ok_or_else(missing)?;
            self.next = end.checked_add(padded).ok_or_else(missing)?;
        }
    }
}

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "no .PKGINFO in the package")
}

/// The next page's address from a `Link` header line, as GitHub paginates.
fn next_link(header: &str) -> Option<String> {
    let (name, value) = header.split_once(':')?;
    if !name.trim().eq_ignore_ascii_case("link") {
        return None;
    }
    value.split(',').find_map(|link| {
        let (url, parameters) = link.trim().strip_prefix('<')?.split_once('>')?;
        parameters
            .split(';')
            .any(|parameter| parameter.trim() == "rel=\"next\"")
            .then(|| url.to_owned())
    })
}

struct Http {
    easy: Easy,
    /// A form to send with the next requests, which are then posts.
    form: Option<String>,
    timeout: Duration,
    max_body: usize,
}

impl Default for Http {
    fn default() -> Self {
        Self {
            easy: Easy::new(),
            form: None,
            timeout: TIMEOUT,
            max_body: MAX_BODY_BYTES,
        }
    }
}

struct Response {
    body: Vec<u8>,
    /// The next page, when the server paginates.
    next: Option<String>,
    etag: Option<String>,
}

enum Fetched {
    /// The answer, given to the sink.
    Response {
        next: Option<String>,
        etag: Option<String>,
    },
    NotModified,
    Redirect(String),
}

enum Failure {
    NotFound,
    /// The server answers no more until this moment, in seconds since the
    /// Unix epoch.
    Limited {
        until: i64,
    },
    Unavailable(Unavailable),
}

impl Failure {
    fn unavailable(url: &str, source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self::Unavailable(Unavailable::new(url, source))
    }

    /// The failure as a source that could not answer from `url`.
    fn at(self, url: &str) -> Unavailable {
        match self {
            Self::NotFound => Unavailable::new(url, "the server has nothing there"),
            Self::Limited { until } => {
                Unavailable::new(url, "the server limits how often it is asked")
                    .readable_from(until)
            }
            Self::Unavailable(unavailable) => unavailable,
        }
    }
}

#[derive(Default)]
struct Headers {
    status: u32,
    next: Option<String>,
    etag: Option<String>,
    /// Requests left before the server stops answering.
    remaining: Option<u64>,
    /// When it answers again once they run out, in seconds since the Unix
    /// epoch.
    reset: Option<i64>,
    /// Seconds to wait before asking again.
    retry_after: Option<i64>,
}

impl Headers {
    /// Takes in one header line; a status line starts a new response.
    fn read(&mut self, line: &str) {
        if let Some(code) = line.strip_prefix("HTTP/") {
            *self = Self {
                status: code
                    .split_whitespace()
                    .nth(1)
                    .and_then(|code| code.parse().ok())
                    .unwrap_or_default(),
                ..Self::default()
            };
        } else if let Some(link) = next_link(line) {
            self.next = Some(link);
        } else if let Some((name, value)) = line.split_once(':') {
            let value = value.trim();
            match name.trim().to_ascii_lowercase().as_str() {
                "etag" => self.etag = Some(value.to_owned()),
                "x-ratelimit-remaining" => self.remaining = value.parse().ok(),
                "x-ratelimit-reset" => self.reset = value.parse().ok(),
                "retry-after" => self.retry_after = value.parse().ok(),
                _ => {}
            }
        }
    }

    /// When the server answers again, if it refuses for now with a 403 or 429:
    /// when it says, or else in a minute, as GitHub documents, and never more
    /// than an hour on.
    fn limited_until(&self, now: i64) -> Option<i64> {
        if !matches!(self.status, 403 | 429) {
            return None;
        }
        let until = match (self.remaining, self.reset, self.retry_after) {
            (_, _, Some(seconds)) => now.saturating_add(seconds),
            (Some(0), Some(reset), _) => reset,
            _ => now + UNNAMED_LIMIT,
        };
        Some(until.clamp(now, now + LONGEST_LIMIT))
    }
}

impl Http {
    fn get(&mut self, url: &str, headers: &[&str]) -> Result<Response, Failure> {
        self.get_if_changed(url, headers)?
            .ok_or_else(|| Failure::unavailable(url, "unchanged, though not asked whether it was"))
    }

    fn post(&mut self, url: &str, form: &str) -> Result<Response, Failure> {
        self.form = Some(form.to_owned());
        let response = self.get(url, &[]);
        self.form = None;
        response
    }

    /// What is at `url`, or none when `headers` ask whether it has changed
    /// and it has not.
    fn get_if_changed(&mut self, url: &str, headers: &[&str]) -> Result<Option<Response>, Failure> {
        let mut body = Vec::new();
        let max_body = self.max_body;
        let fetched = self.request(url, headers, None, &mut |data| {
            body.extend_from_slice(data);
            body.len() <= max_body
        })?;
        if body.len() > max_body {
            return Err(Failure::unavailable(url, "the answer is too large"));
        }
        Ok(match fetched {
            Fetched::Response { next, etag } => Some(Response { body, next, etag }),
            Fetched::NotModified | Fetched::Redirect(_) => None,
        })
    }

    /// Where `url` redirects to, asking only once and reading no answer.
    fn location(&mut self, url: &str) -> Result<String, Failure> {
        match self.fetch(url, &[], None, &mut |_| false)? {
            Fetched::Redirect(to) => Ok(to),
            _ => Err(Failure::unavailable(url, "it does not redirect")),
        }
    }

    /// Downloads what is at `url` to `path`, whole or not at all.
    fn download(&mut self, url: &str, path: &Path) -> Result<(), Failure> {
        let failed = |error: io::Error| Failure::unavailable(url, error);
        let mut partial = OsString::from(path.as_os_str());
        partial.push(".part");
        let partial = PathBuf::from(partial);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(failed)?;
        }
        let mut file = File::create(&partial).map_err(failed)?;
        let mut written = 0;
        let mut error = None;
        let fetched = self.request(url, &[], None, &mut |data| {
            written += data.len();
            if written > MAX_PACKAGE_BYTES {
                return false;
            }
            file.write_all(data).map_err(|e| error = Some(e)).is_ok()
        });
        let finished = fetched.and_then(|_| match error {
            Some(error) => Err(failed(error)),
            None if written > MAX_PACKAGE_BYTES => {
                Err(Failure::unavailable(url, "the file is too large"))
            }
            None => file
                .sync_all()
                .and_then(|()| fs::rename(&partial, path))
                .map_err(failed),
        });
        if finished.is_err() {
            let _ = fs::remove_file(&partial);
        }
        finished
    }

    /// The `.PKGINFO` of the package file at `url`, reading no further.
    fn pkginfo(&mut self, url: &str) -> Result<PkgInfo, Failure> {
        let mut reader = PkgInfoReader::new().map_err(|error| Failure::unavailable(url, error))?;
        let mut read = None;
        self.request(
            url,
            &[],
            Some(PkgInfoReader::CAP),
            &mut |data| match reader.feed(data) {
                Ok(None) => true,
                Ok(Some(pkginfo)) => {
                    read = Some(Ok(pkginfo));
                    false
                }
                Err(error) => {
                    read = Some(Err(error));
                    false
                }
            },
        )?;
        match read {
            Some(Ok(pkginfo)) => Ok(pkginfo),
            Some(Err(error)) => Err(Failure::unavailable(url, error)),
            None => Err(Failure::unavailable(url, missing())),
        }
    }

    /// Hands what is at `url` to `sink` as it arrives, until `sink` answers
    /// false. With `range`, only that many bytes from the start are asked for.
    /// Redirects are followed here, to HTTPS addresses only: libcurl would
    /// follow them to any protocol it was built with.
    fn request(
        &mut self,
        url: &str,
        headers: &[&str],
        range: Option<usize>,
        sink: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Fetched, Failure> {
        let mut url = url.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            if !url.starts_with("https://") {
                return Err(Failure::unavailable(&url, "not an HTTPS address"));
            }
            match self.fetch(&url, headers, range, sink)? {
                Fetched::Redirect(to) => url = to,
                fetched => return Ok(fetched),
            }
        }
        Err(Failure::unavailable(&url, "redirected too many times"))
    }

    fn fetch(
        &mut self,
        url: &str,
        headers: &[&str],
        range: Option<usize>,
        sink: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Fetched, Failure> {
        let unavailable = |error: curl::Error| Failure::unavailable(url, error);
        let easy = &mut self.easy;
        easy.reset();
        easy.url(url).map_err(unavailable)?;
        if let Some(form) = &self.form {
            easy.post_fields_copy(form.as_bytes())
                .map_err(unavailable)?;
        }
        easy.useragent(USER_AGENT).map_err(unavailable)?;
        easy.connect_timeout(Duration::from_secs(15))
            .map_err(unavailable)?;
        easy.timeout(self.timeout).map_err(unavailable)?;
        let mut list = List::new();
        for header in headers {
            list.append(header).map_err(unavailable)?;
        }
        easy.http_headers(list).map_err(unavailable)?;
        if let Some(range) = range {
            easy.range(&format!("0-{}", range - 1))
                .map_err(unavailable)?;
        }
        let read = RefCell::new(Headers::default());
        let mut stopped = false;
        let performed = {
            let mut transfer = easy.transfer();
            transfer
                .write_function(|data| {
                    // A redirect's body is not the answer, so it does not
                    // reach the sink.
                    if !(200..300).contains(&read.borrow().status) {
                        return Ok(data.len());
                    }
                    // A short count makes libcurl stop.
                    stopped = !sink(data);
                    Ok(if stopped { 0 } else { data.len() })
                })
                .map_err(unavailable)?;
            transfer
                .header_function(|line| {
                    read.borrow_mut()
                        .read(std::str::from_utf8(line).unwrap_or_default());
                    true
                })
                .map_err(unavailable)?;
            transfer.perform()
        };
        match performed {
            Ok(()) => {}
            Err(error) if error.is_write_error() && stopped => {}
            Err(error) => return Err(unavailable(error)),
        }
        let headers = read.into_inner();
        if let Some(until) = headers.limited_until(now()) {
            return Err(Failure::Limited { until });
        }
        match easy.response_code().map_err(unavailable)? {
            200..=299 => Ok(Fetched::Response {
                next: headers.next,
                etag: headers.etag,
            }),
            304 => Ok(Fetched::NotModified),
            300..=399 => match easy.redirect_url().map_err(unavailable)? {
                Some(to) => Ok(Fetched::Redirect(to.to_owned())),
                None => Err(Failure::unavailable(url, "a redirect with no address")),
            },
            404 => Err(Failure::NotFound),
            status => Err(Failure::unavailable(
                url,
                format!("the server answered {status}"),
            )),
        }
    }
}

/// Now, in seconds since the Unix epoch.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs().try_into().unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::{
        CachyArchive, Failure, Headers, Http, KeptPage, Listed, Page, Pages, PkgInfo,
        PkgInfoReader, Response, fancy_listing, forget_other_releases, listed_size, next_link,
        parse_aur_answer, parse_issues, parse_rss, percent_decode, percent_encode, uncompressed,
        version_of, without_tags,
    };
    use crate::planner::Relations;
    use crate::sources::{Archive as _, Issue};
    use std::collections::HashMap;
    use std::io::{self, Read as _};
    use std::time::Duration;

    const FANCY: &str = include_str!("../tests/fixtures/archive-cachyos-v3.html");
    const ISSUES: &[u8] = include_bytes!("../tests/fixtures/linux-cachyos-issues.json");
    const AUR_INFO: &[u8] = include_bytes!("../tests/fixtures/aur-info.json");
    const ARCH_NEWS: &str = include_str!("../tests/fixtures/arch-news.xml");
    const CACHYOS_RSS: &str = include_str!("../tests/fixtures/cachyos-rss.xml");

    #[test]
    fn a_new_release_forgets_the_file_s_other_releases_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = |tag: &str, name: &str| dir.path().join(tag).join(name);
        for (tag, name) in [
            ("v1", "lsp.pkg.tar.zst"),
            ("v1", "lsp.pkg.tar.zst.signature"),
            ("v1", "other.pkg.tar.zst"),
            ("v0", "lsp.pkg.tar.zst"),
            ("v2", "lsp.pkg.tar.zst"),
        ] {
            std::fs::create_dir_all(file(tag, "")).unwrap();
            std::fs::write(file(tag, name), name).unwrap();
        }

        forget_other_releases(dir.path(), "v2", "lsp.pkg.tar.zst");

        assert!(file("v2", "lsp.pkg.tar.zst").exists());
        assert!(file("v1", "other.pkg.tar.zst").exists());
        assert!(!file("v1", "lsp.pkg.tar.zst").exists());
        assert!(!file("v1", "lsp.pkg.tar.zst.signature").exists());
        assert!(!dir.path().join("v0").exists());
    }

    #[test]
    fn the_aur_answer_gives_each_package_with_what_building_it_needs() {
        let packages = parse_aur_answer(AUR_INFO, "multiinfo").unwrap();

        assert_eq!(packages.len(), 2);
        assert_eq!(packages[0].name, "paru");
        assert_eq!(packages[0].version, "2.2.1-1");
        assert_eq!(packages[0].make_depends, ["cargo"]);
        assert!(packages[0].depends.contains(&"pacman>=7.1".to_owned()));
        assert_eq!(packages[1].name, "paru-bin");
        assert_eq!(packages[1].make_depends, Vec::<String>::new());
        assert_eq!(packages[1].provides, ["paru"]);
        assert_eq!(packages[1].num_votes, 70);
        assert!((packages[1].popularity - 1.25).abs() < f64::EPSILON);
        assert_eq!(packages[1].out_of_date, Some(1_766_000_000));
        assert_eq!(packages[0].out_of_date, None);
    }

    #[test]
    fn a_search_answer_gives_each_package_by_name() {
        let answer = br#"{"resultcount":1,"results":[{"Name":"paru-bin","PackageBase":"paru-bin","Version":"2.2.1-1","Maintainer":null}],"type":"search","version":5}"#;

        let packages = parse_aur_answer(answer, "search").unwrap();

        assert_eq!(packages.len(), 1);
        assert_eq!(packages[0].name, "paru-bin");
        assert_eq!(packages[0].maintainer, None);
    }

    #[test]
    fn an_answer_with_fewer_packages_than_it_says_is_an_error() {
        let short = br#"{"resultcount":2,"results":[],"type":"multiinfo","version":5}"#;
        let bare = br#"{"type":"multiinfo","version":5}"#;

        assert!(parse_aur_answer(short, "multiinfo").is_err());
        assert!(parse_aur_answer(bare, "multiinfo").is_err());
    }

    #[test]
    fn an_aur_error_is_said() {
        let answer = br#"{"error":"Incorrect request type specified.","resultcount":0,"results":[],"type":"error","version":5}"#;

        assert_eq!(
            parse_aur_answer(answer, "multiinfo").unwrap_err(),
            "the AUR answered: Incorrect request type specified."
        );
    }

    #[test]
    fn form_values_are_escaped() {
        assert_eq!(percent_encode("libc++ abi/x~y"), "libc%2B%2B%20abi%2Fx~y");
    }

    #[test]
    fn arch_s_news_gives_each_item_by_its_guid() {
        let items = parse_rss(ARCH_NEWS).unwrap();

        assert_eq!(items.len(), 10);
        assert_eq!(
            items[0].title,
            "gcc-libs to be replaced by libgcc, libstdc++, etc. by next gcc release"
        );
        assert_eq!(
            items[0].id,
            "tag:archlinux.org,2026-12-24:/news/gcc-libs-to-be-replaced-by-libgcc-libstdc-etc-by-next-gcc-release/"
        );
        assert_eq!(items[0].published, 1_798_139_455);
        assert!(!items[0].body.contains('<'), "{}", items[0].body);
    }

    #[test]
    fn cachyos_s_feed_gives_each_item_with_its_link() {
        let items = parse_rss(CACHYOS_RSS).unwrap();

        assert_eq!(items.len(), 3);
        assert_eq!(items[0].title, "CachyOS Recap 2026 and Merry Christmas");
        assert_eq!(
            items[0].link,
            "https://cachyos.org/blog/2026-christmas-new-year/"
        );
        assert_eq!(items[0].published, 1_798_012_453);
    }

    #[test]
    fn an_item_without_a_date_is_left_out() {
        let feed = "<rss><channel><item><title>Undated</title><link>https://example.org/a</link></item>\
                    <item><title>Dated</title><link>https://example.org/b</link>\
                    <pubDate>Wed, 23 Dec 2026 07:54:13 GMT</pubDate></item></channel></rss>";

        let items = parse_rss(feed).unwrap();

        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].id, "https://example.org/b",
            "with no guid, its link"
        );
    }

    #[test]
    fn a_news_page_is_asked_for_again_with_its_version_or_once_stale() {
        let sent = |etag: Option<&str>, html: &str| {
            Ok(Some(Response {
                body: html.as_bytes().to_vec(),
                next: None,
                etag: etag.map(str::to_owned),
            }))
        };
        let url = "https://cachyos.org/blog/2611-november-release/";
        let day = 24 * 3600;
        let mut asked = Vec::new();

        let first = KeptPage::read(url, None, 0, |headers| {
            asked.push(headers.join(""));
            sent(Some("\"1\""), "<p>Manual changes</p>")
        })
        .unwrap();
        let unchanged = KeptPage::read(url, Some(first.clone()), 2 * day, |headers| {
            asked.push(headers.join(""));
            Ok(None)
        })
        .unwrap();
        let unversioned = KeptPage {
            etag: None,
            sent: 0,
            text: "kept".to_owned(),
        };
        let fresh = KeptPage::read(url, Some(unversioned.clone()), day - 1, |_| {
            panic!("a page kept with no version is not asked for while fresh")
        })
        .unwrap();
        let stale = KeptPage::read(url, Some(unversioned), day, |headers| {
            asked.push(headers.join(""));
            sent(None, "edited")
        })
        .unwrap();
        let failed = KeptPage::read(url, None, 0, |_| Err(Failure::NotFound));

        assert_eq!(first.text, " Manual changes ");
        assert_eq!(unchanged, first);
        assert_eq!(fresh.text, "kept");
        assert_eq!((stale.text.as_str(), stale.sent), ("edited", day));
        assert_eq!(asked, ["", "If-None-Match: \"1\"", ""]);
        assert!(failed.is_err());
    }

    #[test]
    fn html_is_read_as_its_text() {
        let text = without_tags("<p>Run <code>pacman -Syu</code> first.</p><p>Then</p>");

        assert_eq!(
            text.split_whitespace().collect::<Vec<_>>(),
            ["Run", "pacman", "-Syu", "first.", "Then"]
        );
    }

    #[test]
    fn the_archive_listing_gives_each_package_file_and_its_date() {
        let listed = fancy_listing(FANCY);

        assert_eq!(
            listed.first(),
            Some(&Listed {
                href: "linux-cachyos-7.3.9-1-x86_64_v3.pkg.tar.zst".to_owned(),
                file: "linux-cachyos-7.3.9-1-x86_64_v3.pkg.tar.zst".to_owned(),
                // 2026-Dec-16 14:18 UTC
                date: 1_797_430_680,
                // 151.1 MiB
                size: Some(158_439_833),
            })
        );
        assert!(
            listed
                .iter()
                .all(|listed| listed.file.ends_with(".pkg.tar.zst"))
        );
        assert_eq!(listed.len(), 9);
    }

    #[test]
    fn an_archived_build_has_the_size_listed() {
        let mut archive = CachyArchive {
            url: "https://archive.example/".to_owned(),
            http: Http::default(),
            listings: HashMap::from([("cachyos-v3".to_owned(), Ok(fancy_listing(FANCY)))]),
            relations: HashMap::new(),
        };

        let builds = archive.builds("cachyos-v3", "linux-cachyos").unwrap();

        assert_eq!(builds[0].version, "7.3.9-1");
        assert_eq!(builds[0].size, Some(158_439_833));
    }

    #[test]
    fn a_listing_without_sizes_gives_the_same_builds() {
        let without = fancy_listing(&FANCY.replace("class=\"size\"", "class=\"bytes\""));

        assert_eq!(without.len(), fancy_listing(FANCY).len());
        assert!(without.iter().all(|listed| listed.size.is_none()));
    }

    #[test]
    fn a_listed_size_is_read_in_its_unit() {
        assert_eq!(listed_size("438 B"), Some(438));
        assert_eq!(listed_size("1.5 KiB"), Some(1_536));
        assert_eq!(listed_size("2.0 GiB"), Some(2 << 30));
        assert_eq!(listed_size("-"), None);
        assert_eq!(listed_size("1.25 MiB"), Some(1_310_720));
        assert_eq!(listed_size("99999999999999999999 GiB"), None);
    }

    #[test]
    fn a_package_file_is_told_from_its_signature_however_it_is_compressed() {
        assert_eq!(
            uncompressed("mesa-1-1-any.pkg.tar.zst"),
            Some("mesa-1-1-any")
        );
        assert_eq!(
            uncompressed("mesa-1-1-any.pkg.tar.xz"),
            Some("mesa-1-1-any")
        );
        assert_eq!(uncompressed("mesa-1-1-any.pkg.tar.xz.sig"), None);
        assert_eq!(uncompressed("mesa-1-1-any.pkg.tar.sig"), None);
    }

    #[test]
    fn a_file_name_gives_its_version_only_for_its_own_package() {
        let file = "linux-cachyos-headers-7.4.0-2-x86_64_v3.pkg.tar.zst";

        assert_eq!(
            version_of(file, "linux-cachyos-headers").as_deref(),
            Some("7.4.0-2")
        );
        assert_eq!(version_of(file, "linux-cachyos"), None);
        assert_eq!(version_of(file, "linux-cachyos-headers-7.4.0"), None);
        assert_eq!(
            version_of(
                "linux-cachyos-7.4.0-2-x86_64_v3.pkg.tar.zst.sig",
                "linux-cachyos"
            ),
            None
        );
    }

    #[test]
    fn escapes_in_links_are_decoded() {
        assert_eq!(
            percent_decode("mesa-1%3A26.3.3-1-x86_64.pkg.tar.zst").as_deref(),
            Some("mesa-1:26.3.3-1-x86_64.pkg.tar.zst")
        );
        assert_eq!(percent_decode("bad%3"), None);
    }

    /// Bodies are not read: one here names the build and says it does not
    /// boot.
    #[test]
    fn issues_are_read_by_number_and_title_without_pull_requests() {
        assert_eq!(
            parse_issues(ISSUES).unwrap(),
            [
                Issue {
                    number: 1271,
                    title: "[BUG] Black screen / hang after login on 7.4.0-3-cachyos".to_owned(),
                    opened: 1_766_620_800,
                },
                Issue {
                    number: 1266,
                    title: "[BUG] [Regression] Linux 7.4.0-2: 10GbE fails to establish link"
                        .to_owned(),
                    opened: 1_766_448_000,
                },
            ]
        );
    }

    #[test]
    fn the_next_page_comes_from_the_link_header() {
        let header = "link: <https://api.github.com/repositories/1/issues?page=2>; rel=\"next\", \
                      <https://api.github.com/repositories/1/issues?page=3>; rel=\"last\"\r\n";

        assert_eq!(
            next_link(header).as_deref(),
            Some("https://api.github.com/repositories/1/issues?page=2")
        );
        assert_eq!(
            next_link("Link: <https://x/?page=1>; rel=\"prev\"\r\n"),
            None
        );
        assert_eq!(next_link("etag: W/\"1\"\r\n"), None);
    }

    fn issue(number: u64) -> Issue {
        Issue {
            number,
            title: format!("issue {number}"),
            opened: 0,
        }
    }

    fn page(etag: &str, numbers: &[u64], next: Option<&str>) -> Page<Issue> {
        Page {
            etag: Some(etag.to_owned()),
            issues: numbers.iter().copied().map(issue).collect(),
            next: next.map(str::to_owned),
        }
    }

    #[test]
    fn a_list_is_read_to_the_first_issue_not_wanted() {
        let hour = Duration::from_secs(3_600);
        let mut pages = Pages::default();
        let issues = pages
            .open_issues(
                "p1",
                0,
                hour,
                |issue: &Issue| issue.number > 8,
                |url, _| {
                    assert_eq!(url, "p1");
                    Ok(Some(page("a", &[9, 8], Some("p2"))))
                },
            )
            .unwrap();
        assert_eq!(issues, [issue(9)]);

        // More of it is wanted now than was read.
        let kept = pages.last("p1", |_| true);
        assert_eq!(
            (kept.issues, kept.is_whole),
            (vec![issue(9), issue(8)], false)
        );
        let issues = pages
            .open_issues(
                "p1",
                1,
                hour,
                |issue: &Issue| issue.number > 6,
                |url, _| Ok((url == "p2").then(|| page("b", &[7, 6], Some("p3")))),
            )
            .unwrap();
        assert_eq!(issues, [issue(9), issue(8), issue(7)]);
        let kept = pages.last("p1", |issue| issue.number > 6);
        assert_eq!((kept.issues, kept.is_whole), (issues, true));
    }

    #[test]
    fn a_page_unchanged_since_it_was_kept_is_read_from_the_copy() {
        let mut pages = Pages::default();
        pages
            .open_issues(
                "p1",
                0,
                Duration::ZERO,
                |_| true,
                |url, _| {
                    Ok(Some(match url {
                        "p1" => page("a", &[1], Some("p2")),
                        _ => page("b", &[2], None),
                    }))
                },
            )
            .unwrap();

        let mut asked = Vec::new();
        let issues = pages
            .open_issues(
                "p1",
                0,
                Duration::ZERO,
                |_| true,
                |url, etag| {
                    asked.push((url.to_owned(), etag.map(str::to_owned)));
                    Ok(match url {
                        "p1" => None,
                        _ => Some(page("c", &[3], None)),
                    })
                },
            )
            .unwrap();

        assert_eq!(issues, [issue(1), issue(3)]);
        assert_eq!(
            asked,
            [
                ("p1".to_owned(), Some("a".to_owned())),
                ("p2".to_owned(), Some("b".to_owned())),
            ]
        );
    }

    #[test]
    fn pages_read_less_than_the_window_ago_are_used_without_asking() {
        let hour = Duration::from_secs(3_600);
        let mut pages = Pages::default();
        pages
            .open_issues(
                "p1",
                1_000,
                hour,
                |_| true,
                |url, _| {
                    Ok(Some(match url {
                        "p1" => page("a", &[1], Some("p2")),
                        _ => page("b", &[2], None),
                    }))
                },
            )
            .unwrap();

        for now in [1_000, 4_599] {
            let issues = pages
                .open_issues(
                    "p1",
                    now,
                    hour,
                    |_| true,
                    |_, _| panic!("asked while fresh"),
                )
                .unwrap();
            assert_eq!(issues, [issue(1), issue(2)]);
        }

        for now in [4_600, 999] {
            let mut asked = 0;
            pages
                .open_issues(
                    "p1",
                    now,
                    hour,
                    |_| true,
                    |_, _| {
                        asked += 1;
                        Ok(None)
                    },
                )
                .unwrap();
            assert_eq!(asked, 2, "at {now}");
        }
    }

    #[test]
    fn once_limited_the_tracker_is_not_asked_until_it_said() {
        let mut pages = Pages::default();
        let refused = pages
            .open_issues(
                "p1",
                100,
                Duration::ZERO,
                |_| true,
                |_, _| Err(Failure::Limited { until: 500 }),
            )
            .unwrap_err();
        assert_eq!(refused.readable_from, Some(500));

        let waiting = pages
            .open_issues(
                "p1",
                499,
                Duration::ZERO,
                |_| true,
                |_, _| panic!("asked while limited"),
            )
            .unwrap_err();
        assert_eq!(waiting.readable_from, Some(500));

        let issues = pages
            .open_issues(
                "p1",
                500,
                Duration::ZERO,
                |_| true,
                |_, _| Ok(Some(page("a", &[1], None))),
            )
            .unwrap();
        assert_eq!(issues, [issue(1)]);
        assert_eq!(pages.limited_until, None);
    }

    #[test]
    fn the_limit_is_read_as_github_documents_it() {
        let read = |lines: &[&str]| {
            let mut headers = Headers::default();
            for line in lines {
                headers.read(line);
            }
            headers.limited_until(1_000)
        };

        assert_eq!(
            read(&[
                "HTTP/2 403\r\n",
                "x-ratelimit-remaining: 0\r\n",
                "x-ratelimit-reset: 1500\r\n",
            ]),
            Some(1_500)
        );
        assert_eq!(
            read(&[
                "HTTP/2 403\r\n",
                "x-ratelimit-remaining: 0\r\n",
                "x-ratelimit-reset: 1766620800\r\n",
            ]),
            Some(4_600),
            "an hour at most"
        );
        assert_eq!(
            read(&["HTTP/2 429\r\n", "Retry-After: 60\r\n"]),
            Some(1_060)
        );
        assert_eq!(
            read(&["HTTP/2 403\r\n", "x-ratelimit-remaining: 12\r\n"]),
            Some(1_060),
            "a refusal that names no time waits a minute"
        );
        assert_eq!(
            read(&[
                "HTTP/2 200\r\n",
                "x-ratelimit-remaining: 0\r\n",
                "x-ratelimit-reset: 1766620800\r\n",
            ]),
            None
        );
    }

    #[test]
    fn kept_pages_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache").join("tracker.json");
        let mut pages = Pages::default();
        pages
            .open_issues(
                "p1",
                0,
                Duration::ZERO,
                |_| true,
                |_, _| Ok(Some(page("a", &[1], None))),
            )
            .unwrap();
        pages.save(&path).unwrap();

        assert_eq!(Pages::load(&path), pages);
        assert_eq!(
            Pages::<Issue>::load(&dir.path().join("absent.json")),
            Pages::default()
        );
    }

    /// Bytes that zstd cannot make smaller, as gzipped data is.
    fn noise(length: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect()
    }

    /// A package file as makepkg writes it, its `.MTREE` as large as a
    /// kernel's.
    fn package(pkginfo: &str) -> Vec<u8> {
        let (mtree, modules) = (noise(400 * 1024), noise(1024 * 1024));
        let entries: [(&str, &[u8]); 4] = [
            (".BUILDINFO", b"format = 2\n"),
            (".MTREE", &mtree),
            (".PKGINFO", pkginfo.as_bytes()),
            ("usr/lib/modules/blob", &modules),
        ];
        tar_zst(&entries)
    }

    fn tar_zst(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        for (name, contents) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive.append_data(&mut header, name, *contents).unwrap();
        }
        zstd::stream::encode_all(&archive.into_inner().unwrap()[..], 3).unwrap()
    }

    /// Feeds `file` to a reader as a download would, in pieces: what it
    /// read, and how much of the file it took.
    fn read(file: &[u8]) -> (io::Result<Option<PkgInfo>>, usize) {
        let mut reader = PkgInfoReader::new().unwrap();
        let mut taken = 0;
        for piece in file.chunks(16 * 1024) {
            taken += piece.len();
            match reader.feed(piece) {
                Ok(None) => {}
                done => return (done, taken),
            }
        }
        (Ok(None), taken)
    }

    #[test]
    fn a_package_s_relations_come_from_its_pkginfo_after_its_mtree() {
        let file = package(
            "pkgname = linux-cachyos-nvidia-open\npkgbase = linux-cachyos\n\
             pkgver = 7.3.9-1\nbuilddate = 1797000000\ngroup = cachyos-kernels\n\
             provides = NVIDIA-MODULE\ndepend = linux-cachyos=7.3.9-1\n\
             depend = nvidia-utils=620.85.02\ndepend = libglvnd\nmakedepend = bc\n",
        );

        let (read, taken) = read(&file);

        assert_eq!(
            read.unwrap(),
            Some(PkgInfo {
                name: "linux-cachyos-nvidia-open".to_owned(),
                version: "7.3.9-1".to_owned(),
                built: 1_797_000_000,
                relations: Relations {
                    base: "linux-cachyos".to_owned(),
                    groups: vec!["cachyos-kernels".to_owned()],
                    depends: vec![
                        "linux-cachyos=7.3.9-1".to_owned(),
                        "nvidia-utils=620.85.02".to_owned(),
                        "libglvnd".to_owned(),
                    ],
                    provides: vec!["NVIDIA-MODULE".to_owned()],
                    conflicts: Vec::new(),
                },
            })
        );
        assert!(taken < file.len(), "the rest of the file is not read");
    }

    #[test]
    fn the_first_64_kib_of_a_package_do_not_hold_its_pkginfo() {
        let file = package("pkgname = linux-cachyos\n");

        assert!(matches!(read(&file[..64 * 1024]), (Ok(None), _)));
    }

    #[test]
    fn a_package_with_no_pkginfo_within_the_cap_is_an_error() {
        let mut state = 1_u32;
        let noise: Vec<u8> = (0..PkgInfoReader::CAP + 1024)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                state.to_le_bytes()[3]
            })
            .collect();
        let mut archive = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(noise.len() as u64);
        header.set_cksum();
        archive
            .append_data(&mut header, ".MTREE", &noise[..])
            .unwrap();
        let file = zstd::stream::encode_all(&archive.into_inner().unwrap()[..], 1).unwrap();

        let (read, taken) = read(&file);

        assert!(read.is_err());
        assert!(taken <= PkgInfoReader::CAP + 16 * 1024);
    }

    #[test]
    fn decompression_stops_at_the_cap() {
        let mut archive = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        let size = 64 * 1024 * 1024;
        header.set_size(size);
        header.set_cksum();
        archive
            .append_data(&mut header, ".MTREE", io::repeat(0).take(size))
            .unwrap();
        let file = zstd::stream::encode_all(&archive.into_inner().unwrap()[..], 19).unwrap();
        assert!(file.len() < PkgInfoReader::CAP);

        let mut reader = PkgInfoReader::new().unwrap();
        let result = reader.feed(&file);

        assert!(result.is_err());
        assert!(reader.archive.len() <= PkgInfoReader::CAP + 1);
    }

    #[test]
    fn an_entry_too_big_to_skip_is_an_error() {
        let mut header = tar::Header::new_gnu();
        header.set_path(".MTREE").unwrap();
        header.set_size(u64::MAX - 100);
        header.set_cksum();
        let file = zstd::stream::encode_all(header.as_bytes().as_slice(), 1).unwrap();

        assert!(PkgInfoReader::new().unwrap().feed(&file).is_err());
    }

    /// Refused before anything is sent.
    #[test]
    fn only_https_addresses_are_asked() {
        let failure = Http::default().get("http://archive.example/", &[]);

        assert!(matches!(failure, Err(Failure::Unavailable(_))));
    }

    #[test]
    fn a_file_that_is_not_a_package_is_an_error() {
        assert!(read(b"<html>not found</html>").0.is_err());
    }
}
