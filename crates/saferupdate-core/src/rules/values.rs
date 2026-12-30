// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Values in the rules that their type alone does not make valid, checked as
//! they are read, so that a mistake is refused with its place in the file.

use serde::Deserialize;
use std::ops::Deref;

/// The HTTPS address of a directory, ending in a slash, which is added when
/// it is left off. The sources are read as root, over HTTPS only.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(super) struct DirectoryUrl(String);

impl TryFrom<String> for DirectoryUrl {
    type Error = String;

    fn try_from(url: String) -> Result<Self, String> {
        let HttpsUrl(mut url) = HttpsUrl::try_from(url)?;
        if !url.ends_with('/') {
            url.push('/');
        }
        Ok(Self(url))
    }
}

impl Deref for DirectoryUrl {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// An HTTPS address.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct HttpsUrl(String);

impl TryFrom<String> for HttpsUrl {
    type Error = String;

    fn try_from(url: String) -> Result<Self, String> {
        let host = url
            .strip_prefix("https://")
            .and_then(|rest| rest.split('/').next())
            .filter(|host| !host.is_empty());
        if host.is_none() {
            return Err(format!("{url:?} is not an HTTPS address"));
        }
        Ok(Self(url))
    }
}

impl HttpsUrl {
    /// Its scheme and host, and the slash after them, which an address on
    /// the same site starts with: `https://cachyos.org/`.
    pub(super) fn origin(&self) -> String {
        let rest = &self.0["https://".len()..];
        let host = rest.split('/').next().unwrap_or(rest);
        format!("https://{host}/")
    }
}

impl Deref for HttpsUrl {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// A package's name, as pacman allows it: letters in lower case, digits and
/// `@._+-`, not starting with a hyphen or a dot.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(super) struct PackageName(String);

impl TryFrom<String> for PackageName {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        let allowed = name.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '@' | '.' | '_' | '+' | '-')
        });
        if allowed && !name.is_empty() && !name.starts_with(['-', '.']) {
            Ok(Self(name))
        } else {
            Err(format!("{name:?} is not a package name"))
        }
    }
}

impl Deref for PackageName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// A repository on GitHub, as `owner/name`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(super) struct GitHubRepository(String);

impl TryFrom<String> for GitHubRepository {
    type Error = String;

    fn try_from(repository: String) -> Result<Self, String> {
        let part = |part: &str| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        };
        match repository.split_once('/') {
            Some((owner, name)) if part(owner) && part(name) => Ok(Self(repository)),
            _ => Err(format!("{repository:?} is not a repository as owner/name")),
        }
    }
}

impl Deref for GitHubRepository {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// How long an answer from the tracker is used again without asking, in
/// minutes: at most a day, since a report that is not seen for longer could
/// let a build through that does not boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "u32")]
pub(crate) struct FreshMinutes(u32);

impl FreshMinutes {
    const MOST: u32 = 24 * 60;

    pub(crate) fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for FreshMinutes {
    type Error = String;

    fn try_from(minutes: u32) -> Result<Self, String> {
        if minutes <= Self::MOST {
            Ok(Self(minutes))
        } else {
            Err(format!(
                "{minutes} minutes is longer than a day, {} minutes",
                Self::MOST
            ))
        }
    }
}

/// Words a title is searched for, in lower case. An empty one would be
/// found in every title, and one with space at either end would miss a
/// title's start or end, or never sit flush against a build.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub(super) struct Phrase(String);

impl TryFrom<String> for Phrase {
    type Error = String;

    fn try_from(phrase: String) -> Result<Self, String> {
        if phrase.trim().is_empty() {
            return Err("a phrase cannot be empty".to_owned());
        }
        if phrase.trim() != phrase {
            return Err(format!("{phrase:?} has space at its start or end"));
        }
        Ok(Self(phrase.to_lowercase()))
    }
}

impl Deref for Phrase {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// A group's name, or the start of names followed by `*`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(super) struct GroupPattern {
    name: String,
    prefix: bool,
}

impl GroupPattern {
    pub(super) fn matches(&self, group: &str) -> bool {
        if self.prefix {
            group.starts_with(&self.name)
        } else {
            group == self.name
        }
    }
}

impl TryFrom<String> for GroupPattern {
    type Error = String;

    fn try_from(pattern: String) -> Result<Self, String> {
        let (name, prefix) = match pattern.strip_suffix('*') {
            Some(name) => (name, true),
            None => (pattern.as_str(), false),
        };
        if name.is_empty() {
            return Err(format!(
                "{pattern:?} names no group: a * only ends the start of a name"
            ));
        }
        if name.contains('*') {
            return Err(format!("{pattern:?} has a * that does not end it"));
        }
        Ok(Self {
            name: name.to_owned(),
            prefix,
        })
    }
}

/// The address GitHub serves a file of a repository's newest release at:
/// `https://github.com/OWNER/NAME/releases/latest/download/FILE`.
/// Temporary, with the rules' `[gateiron]`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(super) struct LatestDownload(String);

impl TryFrom<String> for LatestDownload {
    type Error = String;

    fn try_from(url: String) -> Result<Self, String> {
        let file = url
            .strip_prefix("https://github.com/")
            .and_then(|rest| rest.split_once("/releases/latest/download/"))
            .filter(|(repository, _)| GitHubRepository::try_from((*repository).to_owned()).is_ok())
            .map(|(_, file)| file);
        match file {
            Some(file) if crate::foreign::is_component(file) => Ok(Self(url)),
            _ => Err(format!(
                "{url:?} is not https://github.com/OWNER/NAME/releases/latest/download/FILE"
            )),
        }
    }
}

impl Deref for LatestDownload {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// OpenPGP public keys, as `gpg --armor --export` writes them, kept as the
/// packets they armor, which is how gpgv reads a keyring. Empty, there are
/// none. Temporary, with the rules' `[gateiron]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(super) struct PublicKeys(Vec<u8>);

impl PublicKeys {
    const BEGIN: &str = "-----BEGIN PGP PUBLIC KEY BLOCK-----";
    const END: &str = "-----END PGP PUBLIC KEY BLOCK-----";

    pub(super) fn packets(&self) -> &[u8] {
        &self.0
    }
}

impl TryFrom<String> for PublicKeys {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        let mut packets = Vec::new();
        let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
        while let Some(line) = lines.next() {
            if line != Self::BEGIN {
                return Err(format!("expected {}, found {line:?}", Self::BEGIN));
            }
            let mut body = String::new();
            for line in lines.by_ref() {
                if line == Self::END {
                    break;
                }
                // Armor headers name themselves before a colon, which base64
                // never holds. The checksum after "=" readers may ignore
                // (RFC 9580, 6.1), as gpg does.
                if !line.contains(':') && !line.starts_with('=') {
                    body.push_str(line);
                }
            }
            let block = data_encoding::BASE64
                .decode(body.as_bytes())
                .map_err(|error| format!("a key block is not base64: {error}"))?;
            // A public key packet, in either packet format (RFC 9580, 4.2):
            // anything else, a private key or a signature, is a mistake.
            if !matches!(block.first(), Some(0x98..=0x9b | 0xc6)) {
                return Err("a key block does not start with a public key".to_owned());
            }
            packets.extend(block);
        }
        Ok(Self(packets))
    }
}
