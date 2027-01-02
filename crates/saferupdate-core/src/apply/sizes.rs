// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! How much each update from the AUR downloads to build, for a person to see
//! first. A package's `.SRCINFO` in the AUR names its sources, and the server
//! of each says how large it is. The answers are kept, so each build is asked
//! about once.

use super::aur::Srcinfo;
use crate::atomic;
use crate::plan::ForeignUpdate;
use crate::sources::Unavailable;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// The most sources one build is asked about. Once this many are to be asked
/// about at once, the other builds are left to the next time.
const MOST_SOURCES: usize = 50;

/// The longest address asked, in bytes. A build with a longer one would fail
/// the command that asks for them all.
const LONGEST_ADDRESS: usize = 2048;

/// How long a size not known is not asked for again, in seconds: a server
/// that never answers keeps one check a day waiting, not each.
const UNKNOWN_FOR: u64 = 24 * 3600;

/// What each build downloads, by its source package's name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Sizes(BTreeMap<String, Asked>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Asked {
    /// When the build last changed in the AUR, in seconds since the Unix
    /// epoch: a later change is asked about again.
    last_modified: i64,
    /// Bytes it downloads, or none when its sources do not all say.
    size: Option<u64>,
    /// When that was asked, in seconds since the Unix epoch.
    at: u64,
}

impl Sizes {
    /// Empty when it cannot be read: each build is asked about again.
    pub(super) fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(&self, path: &Path) -> io::Result<()> {
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        atomic::write(path, &json, 0o644)
    }

    /// Bytes `update` downloads to build, where that is known.
    pub(super) fn of(&self, update: &ForeignUpdate) -> Option<u64> {
        self.known(update)?.size
    }

    fn known(&self, update: &ForeignUpdate) -> Option<&Asked> {
        self.0
            .get(&update.base)
            .filter(|asked| asked.last_modified == update.last_modified)
    }

    /// Finds what each of `updates` downloads, unless it is known, and forgets
    /// every other build.
    ///
    /// `srcinfo` gives a source package's `.SRCINFO`. Once it fails it is
    /// asked for no more, as each failure would keep a check waiting. `ask`
    /// gives how large the file at each address is, where its server says, or
    /// none when they could not be asked: those builds are asked about again
    /// the next time.
    pub(super) fn learn(
        &mut self,
        updates: &[&ForeignUpdate],
        now: u64,
        srcinfo: &mut dyn FnMut(&str) -> Result<Option<String>, Unavailable>,
        ask: impl FnOnce(&[String]) -> Option<Vec<Option<u64>>>,
    ) {
        let mut next = BTreeMap::new();
        let mut asking: Vec<(&str, i64, usize)> = Vec::new();
        let mut urls = Vec::new();
        let mut readable = true;
        for update in updates {
            if let Some(known) = self.known(update)
                && (known.size.is_some() || now.abs_diff(known.at) < UNKNOWN_FOR)
            {
                next.insert(update.base.clone(), known.clone());
                continue;
            }
            if asking.iter().any(|(base, ..)| *base == update.base)
                || next.contains_key(&update.base)
                || urls.len() >= MOST_SOURCES
                || !readable
            {
                continue;
            }
            let text = srcinfo(&update.base);
            readable = text.is_ok();
            let Ok(Some(text)) = text else {
                continue;
            };
            let info = Srcinfo::parse(&text);
            // Changed since the plan: the next one knows the change.
            if info.version() != update.version {
                continue;
            }
            match addresses(&info.sources) {
                Some(of_build) => {
                    asking.push((&update.base, update.last_modified, of_build.len()));
                    urls.extend(of_build);
                }
                None => {
                    next.insert(
                        update.base.clone(),
                        Asked {
                            last_modified: update.last_modified,
                            size: None,
                            at: now,
                        },
                    );
                }
            }
        }
        if !urls.is_empty()
            && let Some(sizes) = ask(&urls)
        {
            let mut sizes = sizes.as_slice();
            for (base, last_modified, count) in asking {
                let Some((of_build, rest)) = sizes.split_at_checked(count) else {
                    break;
                };
                sizes = rest;
                let size = of_build
                    .iter()
                    .try_fold(0_u64, |sum, &size| sum.checked_add(size?));
                next.insert(
                    base.to_owned(),
                    Asked {
                        last_modified,
                        size,
                        at: now,
                    },
                );
            }
        }
        self.0 = next;
    }
}

/// The addresses among a build's `sources`: none when there are none, or when
/// their sizes cannot all be asked for, as a git repository's is known only by
/// cloning it. A source with no address comes with the build.
fn addresses(sources: &[String]) -> Option<Vec<String>> {
    let mut urls = Vec::new();
    for source in sources {
        let address = source
            .split_once("::")
            .map_or(source.as_str(), |(_, url)| url);
        if !address.contains("://") {
            continue;
        }
        // Only HTTPS, so that no address leads to a device on this network.
        if !address.starts_with("https://")
            || address.len() > LONGEST_ADDRESS
            || address.contains(char::is_control)
        {
            return None;
        }
        if !urls.iter().any(|url| url == address) {
            urls.push(address.to_owned());
        }
    }
    (!urls.is_empty() && urls.len() <= MOST_SOURCES).then_some(urls)
}

#[cfg(test)]
mod tests {
    use super::{LONGEST_ADDRESS, MOST_SOURCES, Sizes, addresses};
    use crate::plan::{Built, ForeignChange, ForeignUpdate, Origin};
    use crate::sources::Unavailable;
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    fn update(base: &str, version: &str, last_modified: i64) -> ForeignUpdate {
        ForeignUpdate {
            name: base.to_owned(),
            base: base.to_owned(),
            version: version.to_owned(),
            change: ForeignChange::Upgrade {
                from: "1-1".to_owned(),
            },
            origin: Origin::Aur,
            built: Built::Prebuilt,
            depends: Vec::new(),
            make_depends: Vec::new(),
            provides: Vec::new(),
            rebuild: None,
            also_for: Vec::new(),
            against: BTreeMap::new(),
            maintainer: None,
            comaintainers: BTreeSet::new(),
            last_modified,
            out_of_date: None,
            size: None,
            downloaded: false,
            build_changes: Vec::new(),
            file: None,
        }
    }

    fn srcinfo(sources: &[&str]) -> String {
        let sources = sources.join("\n\tsource = ");
        format!(
            "pkgbase = tool\n\tpkgver = 2\n\tpkgrel = 1\n\tsource = {sources}\n\npkgname = tool\n"
        )
    }

    const NOW: u64 = 1_800_000_000;

    /// What `sizes` finds `update` downloads, where each address answers as
    /// `answers` says, and the addresses it asked.
    fn learn_at(
        now: u64,
        sizes: &mut Sizes,
        update: &ForeignUpdate,
        info: &str,
        answers: Option<&[Option<u64>]>,
    ) -> (Option<u64>, Vec<String>) {
        let asked = RefCell::new(Vec::new());
        sizes.learn(&[update], now, &mut |_| Ok(Some(info.to_owned())), |urls| {
            asked.borrow_mut().extend_from_slice(urls);
            answers.map(<[_]>::to_vec)
        });
        (sizes.of(update), asked.into_inner())
    }

    fn learn(
        sizes: &mut Sizes,
        update: &ForeignUpdate,
        info: &str,
        answers: Option<&[Option<u64>]>,
    ) -> (Option<u64>, Vec<String>) {
        learn_at(NOW, sizes, update, info, answers)
    }

    #[test]
    fn a_build_downloads_the_sum_of_its_sources() {
        let info = srcinfo(&[
            "tool.desktop",
            "tool-2.deb::https://example.com/tool.deb",
            "https://example.com/LICENSE",
        ]);

        let (size, asked) = learn(
            &mut Sizes::default(),
            &update("tool", "2-1", 5),
            &info,
            Some(&[Some(1_000), Some(24)]),
        );

        assert_eq!(size, Some(1_024));
        assert_eq!(
            asked,
            [
                "https://example.com/tool.deb",
                "https://example.com/LICENSE"
            ]
        );
    }

    #[test]
    fn a_source_with_no_size_leaves_the_build_with_none() {
        let info = srcinfo(&["https://example.com/a", "https://example.com/b"]);

        let (size, _) = learn(
            &mut Sizes::default(),
            &update("tool", "2-1", 5),
            &info,
            Some(&[Some(1_000), None]),
        );

        assert_eq!(size, None);
    }

    #[test]
    fn a_build_is_asked_about_once_until_it_changes() {
        let info = srcinfo(&["https://example.com/a"]);
        let mut sizes = Sizes::default();
        learn(
            &mut sizes,
            &update("tool", "2-1", 5),
            &info,
            Some(&[Some(7)]),
        );

        let again = learn(&mut sizes, &update("tool", "2-1", 5), &info, None);
        let changed = learn(
            &mut sizes,
            &update("tool", "2-1", 6),
            &info,
            Some(&[Some(8)]),
        );

        assert_eq!(again, (Some(7), Vec::new()));
        assert_eq!(changed.0, Some(8));
        assert_eq!(changed.1.len(), 1);
    }

    #[test]
    fn a_build_that_could_not_be_asked_about_is_the_next_time() {
        let info = srcinfo(&["https://example.com/a"]);
        let mut sizes = Sizes::default();
        let tool = update("tool", "2-1", 5);

        let unasked = learn(&mut sizes, &tool, &info, None);
        let asked = learn(&mut sizes, &tool, &info, Some(&[Some(7)]));

        assert_eq!(unasked.0, None);
        assert_eq!(asked.0, Some(7));
    }

    #[test]
    fn a_size_not_known_is_asked_for_again_a_day_later() {
        let info = srcinfo(&["https://example.com/a"]);
        let mut sizes = Sizes::default();
        let tool = update("tool", "2-1", 5);
        learn(&mut sizes, &tool, &info, Some(&[None]));

        let mut after = |hours: u64| {
            learn_at(
                NOW + hours * 3_600,
                &mut sizes,
                &tool,
                &info,
                Some(&[Some(7)]),
            )
        };

        assert_eq!(after(23), (None, Vec::new()));
        assert_eq!(after(24).0, Some(7));
        assert_eq!(after(72), (Some(7), Vec::new()));
    }

    #[test]
    fn a_size_unknown_leaves_the_other_builds_theirs() {
        let updates = [update("a", "2-1", 5), update("b", "2-1", 5)];
        let mut sizes = Sizes::default();

        sizes.learn(
            &updates.iter().collect::<Vec<_>>(),
            NOW,
            &mut |base| {
                Ok(Some(srcinfo(&[
                    &format!("https://example.com/{base}1"),
                    &format!("https://example.com/{base}2"),
                ])))
            },
            |urls| {
                assert_eq!(urls.len(), 4);
                Some(vec![None, Some(1), Some(2), Some(3)])
            },
        );

        assert_eq!(sizes.of(&updates[0]), None);
        assert_eq!(sizes.of(&updates[1]), Some(5));
    }

    #[test]
    fn builds_past_the_most_asked_at_once_are_asked_about_the_next_time() {
        let updates: Vec<_> = (0..=MOST_SOURCES)
            .map(|number| update(&format!("tool{number}"), "2-1", 5))
            .collect();
        let updates: Vec<_> = updates.iter().collect();
        let mut sizes = Sizes::default();
        let mut learn = || {
            let asked = RefCell::new(0);
            sizes.learn(
                &updates,
                NOW,
                &mut |base| Ok(Some(srcinfo(&[&format!("https://example.com/{base}")]))),
                |urls| {
                    *asked.borrow_mut() = urls.len();
                    Some(vec![Some(7); urls.len()])
                },
            );
            asked.into_inner()
        };

        assert_eq!([learn(), learn(), learn()], [MOST_SOURCES, 1, 0]);
    }

    #[test]
    fn the_aur_is_read_no_more_once_it_cannot_be() {
        let updates = [update("a", "2-1", 5), update("b", "2-1", 5)];
        let mut read = Vec::new();

        Sizes::default().learn(
            &updates.iter().collect::<Vec<_>>(),
            NOW,
            &mut |base| {
                read.push(base.to_owned());
                Err(Unavailable::new(base, "offline"))
            },
            |_| None,
        );

        assert_eq!(read, ["a"]);
    }

    #[test]
    fn a_build_changed_since_the_plan_has_no_size() {
        let info = srcinfo(&["https://example.com/a"]);

        let (size, asked) = learn(
            &mut Sizes::default(),
            &update("tool", "1.9-1", 5),
            &info,
            Some(&[Some(7)]),
        );

        assert_eq!(size, None);
        assert_eq!(asked, Vec::<String>::new());
    }

    #[test]
    fn only_files_on_https_are_asked_for() {
        let addresses = |sources: &[&str]| {
            addresses(&sources.iter().map(|&s| s.to_owned()).collect::<Vec<_>>())
        };

        assert_eq!(addresses(&["git+https://example.com/tool.git"]), None);
        assert_eq!(addresses(&["http://192.168.1.1/reboot"]), None);
        assert_eq!(addresses(&["file://tool.zip"]), None);
        assert_eq!(addresses(&["tool.patch"]), None);
        assert_eq!(addresses(&["https://example.com/\0"]), None);
        let long = format!("https://example.com/{}", "a".repeat(LONGEST_ADDRESS));
        assert_eq!(addresses(&[&long]), None);
        assert_eq!(
            addresses(&["https://example.com/a", "b::https://example.com/a"]),
            Some(vec!["https://example.com/a".to_owned()])
        );
    }
}
