// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sources, read live over HTTPS: CachyOS's kernel tracker through
//! GitHub's REST API, and CachyOS's and Arch's archives through their
//! directory listings. Each answer is read once a run.

use crate::plan::ArchivedBuild;
use crate::planner::Relations;
use crate::rules::Rules;
use crate::sources::{Archive, History, Issue, Published, Sources, Tracker, Unavailable};
use curl::easy::{Easy, List};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde::de::IgnoredAny;
use std::collections::HashMap;
use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

const USER_AGENT: &str = concat!("saferupdate/", env!("CARGO_PKG_VERSION"));

/// The most pages of open issues read. Stopping short could miss a report,
/// so a tracker with more counts as unreadable.
const MAX_ISSUE_PAGES: usize = 10;

/// How much of a package file holds its `.PKGINFO`, which makepkg writes
/// first.
const PKGINFO_BYTES: usize = 64 * 1024;

/// The most read of any other answer; the largest, a page of 100 issues,
/// is well under 1 MiB. The answers are read as root.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

const MAX_REDIRECTS: usize = 5;

/// The sources the rules read, live.
pub struct Web {
    tracker: GitHubTracker,
    archive: CachyArchive,
    history: ArchHistory,
}

impl Web {
    /// The sources where `rules` say they are.
    #[must_use]
    pub fn new(rules: &Rules) -> Self {
        Self {
            tracker: GitHubTracker {
                url: format!(
                    "https://api.github.com/repos/{}/issues?state=open&per_page=100",
                    rules.tracker_repository()
                ),
                http: Http::default(),
                read: None,
            },
            archive: CachyArchive {
                url: rules.archive_url().to_owned(),
                http: Http::default(),
                listings: HashMap::new(),
                relations: HashMap::new(),
            },
            history: ArchHistory {
                url: rules.history_url().to_owned(),
                http: Http::default(),
                read: HashMap::new(),
            },
        }
    }

    /// The sources, for planning.
    pub fn sources(&mut self) -> Sources<'_> {
        Sources {
            tracker: &mut self.tracker,
            archive: &mut self.archive,
            history: &mut self.history,
        }
    }

    /// What could not be read.
    #[must_use]
    pub fn unavailable(&self) -> Vec<&Unavailable> {
        let tracker = self.tracker.read.iter();
        let listings = self.archive.listings.values();
        let relations = self.archive.relations.values();
        let history = self.history.read.values();
        let mut failures: Vec<&Unavailable> = tracker
            .filter_map(|read| read.as_ref().err())
            .chain(listings.filter_map(|read| read.as_ref().err()))
            .chain(relations.filter_map(|read| read.as_ref().err()))
            .chain(history.filter_map(|read| read.as_ref().err()))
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
    read: Option<Result<Vec<Issue>, Unavailable>>,
}

impl Tracker for GitHubTracker {
    fn open_issues(&mut self) -> Result<Vec<Issue>, Unavailable> {
        let Self { url, http, read } = self;
        read.get_or_insert_with(|| {
            let mut issues = Vec::new();
            let mut next = Some(url.clone());
            for _ in 0..MAX_ISSUE_PAGES {
                let Some(page) = next.take() else {
                    return Ok(issues);
                };
                let response = http
                    .get(
                        &page,
                        &[
                            "Accept: application/vnd.github+json",
                            "X-GitHub-Api-Version: 2022-11-28",
                        ],
                    )
                    .map_err(|failure| failure.at(&page))?;
                issues.extend(
                    parse_issues(&response.body).map_err(|error| Unavailable::new(&page, error))?,
                );
                next = response.next;
            }
            match next {
                None => Ok(issues),
                Some(page) => Err(Unavailable::new(page, "more open issues than are read")),
            }
        })
        .clone()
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
                let response = http
                    .get_start(&build.url, PKGINFO_BYTES)
                    .map_err(|failure| failure.at(&build.url))?;
                pkginfo_relations(&response.body)
                    .map_err(|error| Unavailable::new(&build.url, error))
            })
            .clone()
    }
}

/// Arch's archive: a directory listing for each package.
struct ArchHistory {
    url: String,
    http: Http,
    read: HashMap<String, Result<Vec<Published>, Unavailable>>,
}

impl History for ArchHistory {
    fn published(&mut self, package: &str) -> Result<Vec<Published>, Unavailable> {
        let Some(initial) = package.chars().next() else {
            return Ok(Vec::new());
        };
        let directory = format!("{}{initial}/{package}/", self.url);
        let Self { http, read, .. } = self;
        read.entry(package.to_owned())
            .or_insert_with(|| match http.get(&directory, &[]) {
                Ok(response) => Ok(autoindex_listing(&String::from_utf8_lossy(&response.body))
                    .into_iter()
                    .filter_map(|listed| {
                        Some(Published {
                            version: version_of(&listed.file, package)?,
                            date: listed.date,
                        })
                    })
                    .collect()),
                Err(Failure::NotFound) => Ok(Vec::new()),
                Err(Failure::Unavailable(unavailable)) => Err(unavailable),
            })
            .clone()
    }
}

/// A package file in a directory listing.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    /// The link to it, as the listing gives it.
    href: String,
    /// Its name.
    file: String,
    /// When it was put there, in seconds since the Unix epoch.
    date: i64,
}

impl Listed {
    /// A package file listed with a link and a date in UTC in `format`.
    fn new(href: &str, date: &str, format: &str) -> Option<Self> {
        let file = percent_decode(href)?;
        if !file.ends_with(".pkg.tar.zst") {
            return None;
        }
        let date = DateTime::strptime(format, date.trim()).ok()?;
        Some(Self {
            href: href.to_owned(),
            file,
            date: TimeZone::UTC.to_timestamp(date).ok()?.as_second(),
        })
    }
}

/// The package files in a listing by nginx's fancyindex module, which
/// CachyOS's archive uses: a table row for each, its date in a cell of its
/// own as `2026-Dec-16 14:18`.
fn fancy_listing(html: &str) -> Vec<Listed> {
    html.split("<td colspan=\"2\" class=\"link\"><a href=\"")
        .skip(1)
        .filter_map(|row| {
            let (href, rest) = row.split_once('"')?;
            let (_, date) = rest.split_once("<td class=\"date\">")?;
            let (date, _) = date.split_once('<')?;
            Listed::new(href, date, "%Y-%b-%d %H:%M")
        })
        .collect()
}

/// The package files in a listing by nginx's own autoindex, which Arch's
/// archive uses: a line for each, its date after the link as
/// `13-Dec-2026 14:44`.
fn autoindex_listing(html: &str) -> Vec<Listed> {
    html.split("<a href=\"")
        .skip(1)
        .filter_map(|line| {
            let (href, rest) = line.split_once('"')?;
            let (_, after) = rest.split_once("</a>")?;
            Listed::new(href, after.trim_start().get(..17)?, "%d-%b-%Y %H:%M")
        })
        .collect()
}

/// The version in the name of a package file, `name-pkgver-pkgrel-arch`, if
/// it is a build of `package`.
fn version_of(file: &str, package: &str) -> Option<String> {
    let rest = file
        .strip_suffix(".pkg.tar.zst")?
        .strip_prefix(package)?
        .strip_prefix('-')?;
    let mut fields = rest.rsplitn(3, '-');
    let (_arch, pkgrel, pkgver) = (fields.next()?, fields.next()?, fields.next()?);
    // A longer name that starts with this one leaves a hyphen in pkgver.
    (!pkgver.is_empty() && !pkgver.contains('-')).then(|| format!("{pkgver}-{pkgrel}"))
}

/// A link with its `%XX` escapes decoded.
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
        pull_request: Option<IgnoredAny>,
    }
    let items: Vec<Item> = serde_json::from_slice(body)?;
    Ok(items
        .into_iter()
        .filter(|item| item.pull_request.is_none())
        .map(|item| Issue {
            number: item.number,
            title: item.title,
        })
        .collect())
}

/// How a package relates to others, from the start of its file, which
/// begins with its `.PKGINFO`.
fn pkginfo_relations(start: &[u8]) -> io::Result<Relations> {
    let mut archive = tar::Archive::new(zstd::stream::read::Decoder::new(start)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()? == Path::new(".PKGINFO") {
            let mut pkginfo = String::new();
            entry.read_to_string(&mut pkginfo)?;
            let mut relations = Relations::default();
            for (key, value) in pkginfo.lines().filter_map(|line| line.split_once(" = ")) {
                let value = value.to_owned();
                match key {
                    "pkgbase" => relations.base = value,
                    "group" => relations.groups.push(value),
                    "depend" => relations.depends.push(value),
                    "provides" => relations.provides.push(value),
                    _ => {}
                }
            }
            return Ok(relations);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "no .PKGINFO at the start of the package",
    ))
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

/// An HTTP client for plain requests, through libcurl.
struct Http(Easy);

impl Default for Http {
    fn default() -> Self {
        Self(Easy::new())
    }
}

/// What a request returned.
struct Response {
    body: Vec<u8>,
    /// The next page, when the server paginates.
    next: Option<String>,
}

/// What one request returned.
enum Fetched {
    Response(Response),
    /// Another address to ask.
    Redirect(String),
}

/// Why a request returned nothing.
enum Failure {
    /// The server has nothing at that address.
    NotFound,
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
            Self::Unavailable(unavailable) => unavailable,
        }
    }
}

impl Http {
    fn get(&mut self, url: &str, headers: &[&str]) -> Result<Response, Failure> {
        self.request(url, headers, None)
    }

    /// The first `bytes` of what is at `url`.
    fn get_start(&mut self, url: &str, bytes: usize) -> Result<Response, Failure> {
        self.request(url, &[], Some(bytes))
    }

    /// What is at `url`, following redirects to HTTPS addresses only.
    /// libcurl's own following would allow any protocol it was built with.
    fn request(
        &mut self,
        url: &str,
        headers: &[&str],
        limit: Option<usize>,
    ) -> Result<Response, Failure> {
        let mut url = url.to_owned();
        for _ in 0..=MAX_REDIRECTS {
            if !url.starts_with("https://") {
                return Err(Failure::unavailable(&url, "not an HTTPS address"));
            }
            match self.fetch(&url, headers, limit)? {
                Fetched::Response(response) => return Ok(response),
                Fetched::Redirect(to) => url = to,
            }
        }
        Err(Failure::unavailable(&url, "redirected too many times"))
    }

    fn fetch(
        &mut self,
        url: &str,
        headers: &[&str],
        limit: Option<usize>,
    ) -> Result<Fetched, Failure> {
        let unavailable = |error: curl::Error| Failure::unavailable(url, error);
        let easy = &mut self.0;
        easy.reset();
        easy.url(url).map_err(unavailable)?;
        easy.useragent(USER_AGENT).map_err(unavailable)?;
        easy.connect_timeout(Duration::from_secs(15))
            .map_err(unavailable)?;
        easy.timeout(Duration::from_secs(60)).map_err(unavailable)?;
        let mut list = List::new();
        for header in headers {
            list.append(header).map_err(unavailable)?;
        }
        easy.http_headers(list).map_err(unavailable)?;
        if let Some(limit) = limit {
            easy.range(&format!("0-{}", limit - 1))
                .map_err(unavailable)?;
        }
        let cap = limit.unwrap_or(MAX_BODY_BYTES);
        let mut body = Vec::new();
        let mut next = None;
        let performed = {
            let mut transfer = easy.transfer();
            transfer
                .write_function(|data| {
                    body.extend_from_slice(data);
                    // A short count makes libcurl stop: at the end of a
                    // range the server ignored, or at the cap.
                    Ok(if body.len() >= cap { 0 } else { data.len() })
                })
                .map_err(unavailable)?;
            transfer
                .header_function(|line| {
                    if let Some(link) = std::str::from_utf8(line).ok().and_then(next_link) {
                        next = Some(link);
                    }
                    true
                })
                .map_err(unavailable)?;
            transfer.perform()
        };
        match performed {
            Ok(()) => {}
            Err(error) if error.is_write_error() && body.len() >= cap => {
                if limit.is_none() {
                    return Err(Failure::unavailable(url, "the answer is too large"));
                }
            }
            Err(error) => return Err(unavailable(error)),
        }
        match easy.response_code().map_err(unavailable)? {
            200..=299 => Ok(Fetched::Response(Response { body, next })),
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

#[cfg(test)]
mod tests {
    use super::{
        Failure, Http, Listed, autoindex_listing, fancy_listing, next_link, parse_issues,
        percent_decode, pkginfo_relations, version_of,
    };
    use crate::planner::Relations;
    use crate::sources::Issue;
    use std::io::Write;

    const FANCY: &str = include_str!("../tests/fixtures/archive-cachyos-v3.html");
    const AUTOINDEX: &str = include_str!("../tests/fixtures/archlinux-kcoreaddons.html");
    const ISSUES: &[u8] = include_bytes!("../tests/fixtures/linux-cachyos-issues.json");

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
    fn arch_s_listing_gives_each_package_file_and_its_date() {
        let listed = autoindex_listing(AUTOINDEX);

        let versions: Vec<_> = listed
            .iter()
            .filter_map(|listed| version_of(&listed.file, "kcoreaddons"))
            .collect();
        assert_eq!(versions, ["6.32.0-1", "6.32.0-2", "6.33.0-1"]);
        // 13-Dec-2026 14:44 UTC
        assert_eq!(listed[2].date, 1_797_173_040);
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

    /// Only titles are read: a body that names the build and says it does
    /// not boot is dropped with the rest of the issue, and pull requests are
    /// not issues.
    #[test]
    fn issues_are_read_by_number_and_title_without_pull_requests() {
        assert_eq!(
            parse_issues(ISSUES).unwrap(),
            [
                Issue {
                    number: 1271,
                    title: "[BUG] Black screen / hang after login on 7.4.0-3-cachyos".to_owned(),
                },
                Issue {
                    number: 1266,
                    title: "[BUG] [Regression] Linux 7.4.0-2: 10GbE fails to establish link"
                        .to_owned(),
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

    /// The start of a package file: a zstd stream of a tar archive that
    /// begins with `.PKGINFO`, cut off where a range request would end.
    fn package_start(pkginfo: &str) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        for (name, contents) in [(".PKGINFO", pkginfo), (".BUILDINFO", "format = 2\n")] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive
                .append_data(&mut header, name, contents.as_bytes())
                .unwrap();
        }
        let filler = vec![7u8; 256 * 1024];
        let mut header = tar::Header::new_gnu();
        header.set_size(filler.len() as u64);
        header.set_cksum();
        archive
            .append_data(&mut header, "usr/lib/modules/blob", &filler[..])
            .unwrap();
        let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
        encoder.write_all(&archive.into_inner().unwrap()).unwrap();
        let mut compressed = encoder.finish().unwrap();
        compressed.truncate(4096);
        compressed
    }

    #[test]
    fn a_package_s_relations_come_from_the_start_of_its_file() {
        let start = package_start(
            "pkgname = linux-cachyos-nvidia-open\npkgbase = linux-cachyos\n\
             pkgver = 7.3.9-1\ngroup = cachyos-kernels\n\
             provides = NVIDIA-MODULE\ndepend = linux-cachyos=7.3.9-1\n\
             depend = nvidia-utils=620.85.02\ndepend = libglvnd\nmakedepend = bc\n",
        );

        assert_eq!(
            pkginfo_relations(&start).unwrap(),
            Relations {
                base: "linux-cachyos".to_owned(),
                groups: vec!["cachyos-kernels".to_owned()],
                depends: vec![
                    "linux-cachyos=7.3.9-1".to_owned(),
                    "nvidia-utils=620.85.02".to_owned(),
                    "libglvnd".to_owned(),
                ],
                provides: vec!["NVIDIA-MODULE".to_owned()],
            }
        );
    }

    /// Refused before anything is sent.
    #[test]
    fn only_https_addresses_are_asked() {
        let failure = Http::default().get("http://archive.example/", &[]);

        assert!(matches!(failure, Err(Failure::Unavailable(_))));
    }

    #[test]
    fn a_file_that_is_not_a_package_is_an_error() {
        assert!(pkginfo_relations(b"<html>not found</html>").is_err());
    }
}
