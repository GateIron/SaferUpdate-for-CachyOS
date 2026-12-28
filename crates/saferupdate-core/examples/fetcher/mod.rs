// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the replays' tools read over the network, each answer kept.

// Each tool compiles this module, and none uses all of it.
#![allow(dead_code)]

use alpm::{Alpm, AlpmList, Dep, Pkg, SigLevel};
use curl::easy::{Easy, List};
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use saferupdate_core::planner::Relations;
use saferupdate_core::web::{PkgInfo, PkgInfoReader};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

pub const ARCH_ARCHIVE: &str = "https://archive.archlinux.org";

/// A version in Arch's archive.
pub struct Upload {
    pub version: String,
    /// When it was uploaded, in seconds since the Unix epoch.
    pub date: i64,
}

/// Reads over HTTPS and keeps each answer in a directory, so that it is
/// read only once.
pub struct Fetcher {
    easy: Easy,
    cache: PathBuf,
}

impl Fetcher {
    pub fn new(cache: PathBuf) -> Self {
        Self {
            easy: Easy::new(),
            cache,
        }
    }

    /// What is at `url`, or none when there is nothing there.
    pub fn get(&mut self, url: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.request(url)?.map(|(body, _)| body))
    }

    /// When the package at `url`, its compression left out, was built, and
    /// its relations.
    pub fn package(&mut self, url: &str) -> Result<(i64, Relations)> {
        if let Some(PkgInfo {
            built, relations, ..
        }) = self.pkginfo(&format!("{url}.zst"))?
        {
            return Ok((built, relations));
        }
        // Arch's older packages are compressed with xz, which the planner,
        // reading only CachyOS's archive, has no need to read.
        let url = format!("{url}.xz");
        let package = self.get(&url)?.ok_or_else(|| format!("{url} is missing"))?;
        relations_of(&package)
    }

    /// Every version of `package` in Arch's archive, each with when it was
    /// uploaded, in seconds since the Unix epoch.
    pub fn uploads(&mut self, package: &str) -> Result<Vec<Upload>> {
        let initial = package.chars().next().ok_or("a package with no name")?;
        let url = format!("{ARCH_ARCHIVE}/packages/{initial}/{package}/");
        let listing = self.get(&url)?.unwrap_or_default();
        Ok(uploads_in(&String::from_utf8_lossy(&listing), package))
    }

    /// The files of a build of `package` that Arch's archive has.
    pub fn files(&mut self, package: &str, version: &str) -> Result<Vec<String>> {
        let initial = package.chars().next().ok_or("a package with no name")?;
        for file in [
            "any.pkg.tar.zst",
            "x86_64.pkg.tar.zst",
            "any.pkg.tar.xz",
            "x86_64.pkg.tar.xz",
        ] {
            let version = version.replace(':', "%3A");
            let url =
                format!("{ARCH_ARCHIVE}/packages/{initial}/{package}/{package}-{version}-{file}");
            if let Some(contents) = self.get(&url)? {
                return with_package(&contents, |package| {
                    let files = package.files();
                    let names = files.files().iter().map(alpm::File::name);
                    names
                        .map(|name| String::from_utf8_lossy(name).into_owned())
                        .collect()
                });
            }
        }
        Err(format!("Arch's archive has no {package} {version}").into())
    }

    /// The `.PKGINFO` of the package file at `url`, read as the planner
    /// reads an archived build's, or none when there is no such file. The
    /// file is kept as far as `.PKGINFO`.
    fn pkginfo(&mut self, url: &str) -> Result<Option<PkgInfo>> {
        if self.kept("missing", url).exists() {
            return Ok(None);
        }
        let kept = self.kept("pkginfo", url);
        let mut reader = PkgInfoReader::new()?;
        if let Ok(start) = fs::read(&kept) {
            let pkginfo = reader
                .feed(&start)?
                .ok_or_else(|| format!("{} has no .PKGINFO", kept.display()))?;
            return Ok(Some(pkginfo));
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
            404 => {
                fs::write(self.kept("missing", url), "")?;
                return Ok(None);
            }
            status => return Err(format!("{url} answered {status}").into()),
        }
        let pkginfo = read
            .transpose()?
            .flatten()
            .ok_or_else(|| format!("{url} ends before its .PKGINFO"))?;
        fs::write(&kept, &start)?;
        Ok(Some(pkginfo))
    }

    /// Every page of a list that GitHub paginates, from `url` on.
    pub fn pages(&mut self, url: &str) -> Result<Vec<Vec<u8>>> {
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
        // Arch's archive sends older packages to archive.org.
        easy.follow_location(true)?;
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

/// The versions of `package` in its directory of Arch's archive, as nginx
/// lists it: a line for each file, its date in UTC after the link as
/// `13-Dec-2026 14:44`.
fn uploads_in(listing: &str, package: &str) -> Vec<Upload> {
    let upload = |line: &str| {
        let (href, rest) = line.split_once('"')?;
        let (name, compression) = href.split_once(".pkg.tar.")?;
        let mut fields = name
            .strip_prefix(package)?
            .strip_prefix('-')?
            .rsplitn(3, '-');
        let (_architecture, pkgrel, pkgver) = (fields.next()?, fields.next()?, fields.next()?);
        // A signature, or a longer name that starts with this one.
        if compression.contains('.') || pkgver.contains('-') {
            return None;
        }
        let (_, date) = rest.split_once("</a>")?;
        let date = DateTime::strptime("%d-%b-%Y %H:%M", date.trim_start().get(..17)?).ok()?;
        Some(Upload {
            version: format!("{pkgver}-{pkgrel}")
                .replace("%3A", ":")
                .replace("%2B", "+"),
            date: TimeZone::UTC.to_timestamp(date).ok()?.as_second(),
        })
    };
    listing
        .split("<a href=\"")
        .skip(1)
        .filter_map(upload)
        .collect()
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

/// When a package file was built and its relations, as libalpm reads them.
fn relations_of(package: &[u8]) -> Result<(i64, Relations)> {
    with_package(package, |package| {
        let strings = |list: AlpmList<'_, &Dep>| list.iter().map(ToString::to_string).collect();
        let relations = Relations {
            base: package.base().unwrap_or(package.name()).to_owned(),
            groups: package.groups().iter().map(str::to_owned).collect(),
            depends: strings(package.depends()),
            provides: strings(package.provides()),
        };
        (package.build_date(), relations)
    })
}

/// What `read` reads of a package file, as libalpm loads it.
fn with_package<T>(contents: &[u8], read: impl FnOnce(&Pkg) -> T) -> Result<T> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("package");
    fs::write(&file, contents)?;
    let utf8 = |path: &Path| {
        path.to_str()
            .map(str::to_owned)
            .ok_or("a temporary path that is not UTF-8")
    };
    let alpm = Alpm::new("/", utf8(dir.path())?.as_str())?;
    let package = alpm.pkg_load(utf8(&file)?, true, SigLevel::NONE)?;
    Ok(read(package.pkg()))
}
