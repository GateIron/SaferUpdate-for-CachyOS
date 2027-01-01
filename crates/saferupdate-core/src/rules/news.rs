// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The news rule: a recent item in the news that asks for manual steps
//! with a package on the machine holds that package until a person
//! acknowledges it. Arch's titles name the packages an item is about.
//! CachyOS's posts give their steps on their pages, under a heading, with
//! nothing to say which packages those are for, and hold everything.

use super::boot::in_word;
use super::days;
use super::values::{HttpsUrl, Phrase};
use crate::sources::{Acknowledged, News, NewsItem};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// How many words before a phrase are read for a negation.
const NEGATION_REACH: usize = 4;

/// The kinds of apostrophe a negation may be written with, read as one.
const APOSTROPHES: [char; 2] = ['\u{2019}', '\u{2018}'];

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewsRules {
    pub(super) feeds: Vec<HttpsUrl>,
    recent_days: u32,
    /// What an item's title or text says when it asks for manual steps.
    phrases: Vec<Phrase>,
    /// Words that, shortly before a phrase in the same clause, say it is
    /// not needed: "no need for manual intervention".
    negations: Vec<Phrase>,
    /// Words that, between a negation and a phrase, say it is needed after
    /// all: "no upgrade works without manual intervention".
    negations_undone_by: Vec<Phrase>,
    /// Words that name every package whose name starts with what each is
    /// mapped to and a hyphen: "NVIDIA" names nvidia-utils.
    families: BTreeMap<Phrase, Phrase>,
    /// The feeds whose items are read on their pages.
    pages: Vec<PageRules>,
}

/// How the items of a feed are read on their pages: the text from
/// `section` to `section_end` has one of `phrases`. Such a feed is a
/// distribution's own, so each item concerns every machine.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageRules {
    feed: HttpsUrl,
    section: Phrase,
    section_end: Phrase,
    phrases: Vec<Phrase>,
}

/// An item that asks for manual steps, with the packages on the machine it is
/// about, or none when it does not say.
pub(crate) type Asking = (NewsItem, Option<BTreeSet<String>>);

impl NewsRules {
    /// How long an item is read for after it is published, in seconds.
    pub(super) fn window(&self) -> i64 {
        days(self.recent_days)
    }

    /// The recent items that ask for manual steps and are not in
    /// `acknowledged`, oldest first, with a warning for each feed or page that
    /// cannot be read. An item counts only when its title names one of
    /// `packages`, unless its feed is read on its pages.
    pub(super) fn unread(
        &self,
        news: &mut dyn News,
        now: i64,
        acknowledged: &mut Acknowledged,
        packages: &BTreeSet<&str>,
    ) -> (Vec<Asking>, Vec<String>) {
        let mut items = Vec::new();
        let mut warnings = Vec::new();
        for feed in &self.feeds {
            let read = match news.items(feed) {
                Ok(read) => read,
                Err(unavailable) => {
                    warnings.push(format!(
                        "the news could not be read, so it was not checked for manual steps: \
                         {unavailable}: {}",
                        unavailable.source
                    ));
                    continue;
                }
            };
            let pages = self.pages.iter().find(|pages| *pages.feed == **feed);
            for item in read {
                if item.published + self.window() < now || acknowledged.covers(&item) {
                    continue;
                }
                match pages {
                    None => {
                        let about = named(&item.title, packages, &self.families);
                        if !about.is_empty() && self.asks_for_steps(&item) {
                            items.push((item, Some(about)));
                        }
                    }
                    Some(pages) => match pages.asks_for_steps(news, &item, &self.negation()) {
                        Ok(true) => items.push((item, None)),
                        Ok(false) => {}
                        Err(warning) => warnings.push(warning),
                    },
                }
            }
        }
        items.sort_by_key(|(item, _)| item.published);
        (items, warnings)
    }

    fn negation(&self) -> Negation<'_> {
        Negation {
            words: &self.negations,
            undone_by: &self.negations_undone_by,
        }
    }

    /// Whether `item` asks in its title or text for manual steps.
    fn asks_for_steps(&self, item: &NewsItem) -> bool {
        // A phrase may go on in the next line of the text.
        let body: Vec<&str> = item.body.split_whitespace().collect();
        let text = format!("{}\n{}", item.title, body.join(" ")).to_lowercase();
        has_phrase(&text, &self.phrases, &self.negation())
    }
}

impl PageRules {
    /// Whether the section of `item`'s page asks for manual steps; a page
    /// with no section asks for none. A page that cannot be read gives the
    /// warning to show.
    fn asks_for_steps(
        &self,
        news: &mut dyn News,
        item: &NewsItem,
        negation: &Negation<'_>,
    ) -> Result<bool, String> {
        let unread = |why: &dyn std::fmt::Display| {
            format!(
                "\"{}\" could not be read, so it was not checked for manual steps: {why}",
                item.title
            )
        };
        // A feed could give another site's address, or a local file's.
        let origin = self.feed.origin();
        if !item.link.starts_with(&origin) {
            return Err(unread(&format!("{} is not on {origin}", item.link)));
        }
        let page = news
            .page(&item.link)
            .map_err(|unavailable| unread(&format!("{unavailable}: {}", unavailable.source)))?
            .to_lowercase();
        let Some((_, after)) = page.split_once(&*self.section) else {
            return Ok(false);
        };
        let section = after
            .split_once(&*self.section_end)
            .map_or(after, |(section, _)| section);
        Ok(has_phrase(section, &self.phrases, negation))
    }
}

struct Negation<'r> {
    words: &'r [Phrase],
    undone_by: &'r [Phrase],
}

impl Negation<'_> {
    /// Whether the words before a phrase in its clause say it is not
    /// needed: one of the negations among the last few, with none of the
    /// words undoing it after it.
    fn cancels(&self, before: &str) -> bool {
        let normal = before.replace(APOSTROPHES, "'");
        let mut words: Vec<&str> = normal
            .split_whitespace()
            .rev()
            .take(NEGATION_REACH)
            .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\''))
            .collect();
        words.reverse();
        let Some(negated) = (0..words.len()).rev().find_map(|at| {
            self.words.iter().find_map(|negation| {
                let said: Vec<&str> = negation.split_whitespace().collect();
                words[at..].starts_with(&said).then_some(at + said.len())
            })
        }) else {
            return false;
        };
        !words[negated..]
            .iter()
            .any(|word| self.undone_by.iter().any(|undoing| *word == &**undoing))
    }
}

/// Whether `text`, in lower case, has one of `phrases` as words of their
/// own, not said by `negation` to be unneeded in the same clause.
fn has_phrase(text: &str, phrases: &[Phrase], negation: &Negation<'_>) -> bool {
    text.split(['.', ',', ';', ':', '!', '?', '\n'])
        .any(|clause| {
            phrases.iter().any(|phrase| {
                clause.match_indices(&**phrase).any(|(start, _)| {
                    let before = &clause[..start];
                    let after = &clause[start + phrase.len()..];
                    !before.chars().next_back().is_some_and(in_word)
                        && !after.chars().next().is_some_and(in_word)
                        && !negation.cancels(before)
                })
            })
        })
}

/// Those of `packages` that `text` names, in any case: as a word made of
/// what a package's name can hold, a full stop after it left out; with a
/// version after a hyphen, as `openssh-9.8p1`; or as one of `families`,
/// mapped to what starts its name before a hyphen.
fn named(
    text: &str,
    packages: &BTreeSet<&str>,
    families: &BTreeMap<Phrase, Phrase>,
) -> BTreeSet<String> {
    let text = text.to_lowercase();
    let words: Vec<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '+' | '-')))
        .map(|word| word.trim_end_matches('.').trim_matches('-'))
        .filter(|word| !word.is_empty())
        .collect();
    let is_named = |package: &str| {
        words.iter().any(|word| {
            let unversioned = word
                .rsplit_once('-')
                .filter(|(_, version)| version.starts_with(|c: char| c.is_ascii_digit()))
                .map_or(*word, |(name, _)| name);
            let family = families.iter().find(|(family, _)| ***family == **word);
            package == *word
                || package == unversioned
                || family
                    .and_then(|(_, start)| package.strip_prefix(&**start))
                    .is_some_and(|rest| rest.starts_with('-'))
        })
    };
    packages
        .iter()
        .filter(|package| is_named(package))
        .map(|&package| package.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Negation, Phrase, has_phrase, named};
    use std::collections::{BTreeMap, BTreeSet};

    fn phrases(words: &[&str]) -> Vec<Phrase> {
        words
            .iter()
            .map(|word| Phrase::try_from((*word).to_owned()).unwrap())
            .collect()
    }

    #[test]
    fn a_title_names_a_package_as_a_word_of_its_own() {
        let packages = BTreeSet::from(["mkinitcpio", "kea", "varnish", "linux"]);
        let names = |title: &str| !named(title, &packages, &BTreeMap::new()).is_empty();

        assert!(names(
            "Mkinitcpio >=42 requires manual intervention for TPM2-based unlocking"
        ));
        assert!(names(
            "kea >= 1:3.0.3-6 update requires manual intervention"
        ));
        assert!(names("Breaking changes for all users of `varnish`."));
        assert!(!names(
            "virtualbox-ext-vnc >= 7.2.12-2 requires manual intervention"
        ));
        assert!(!names(
            "linux-firmware upgrade requires manual intervention"
        ));
    }

    #[test]
    fn a_title_names_a_package_with_its_version_or_by_its_family() {
        let packages = BTreeSet::from([
            "openssh",
            "nvidia-utils",
            "jdk-openjdk",
            "nss-mdns",
            "dotnet-runtime",
        ]);
        let families: BTreeMap<Phrase, Phrase> = phrases(&["nvidia", "jdk", ".net"])
            .into_iter()
            .zip(phrases(&["nvidia", "jdk", "dotnet"]))
            .collect();
        let names = |title: &str| !named(title, &packages, &families).is_empty();

        assert!(names(
            "sshd needs restarting after upgrading to openssh-8.2p1"
        ));
        assert!(names("NVIDIA 590 driver drops Pascal and lower support"));
        assert!(names("Incoming changes in JDK / JRE 21 packages"));
        assert!(!names("openssh-askpass is renamed"));
        assert!(!names("nvidia-utils-beta is new"));
        assert!(!names("nss>=3.51.1-1 updates require manual intervention"));
        assert!(names(".NET packages may require manual intervention"));
        assert!(named(".NET packages", &BTreeSet::from(["net-tools"]), &families).is_empty());
    }

    #[test]
    fn a_phrase_counts_unless_its_clause_says_it_is_not_needed() {
        let asks = phrases(&["manual intervention", "intervention required"]);
        let negations = phrases(&["no", "no need", "not require", "doesn't require"]);
        let undone_by = phrases(&["without", "unless"]);
        let negation = Negation {
            words: &negations,
            undone_by: &undone_by,
        };
        let has = |text: &str| has_phrase(text, &asks, &negation);

        assert!(has("the update requires manual intervention"));
        assert!(!has("there is no need for any manual intervention."));
        assert!(!has("this should not require any manual intervention"));
        assert!(!has("this doesn\u{2019}t require manual intervention"));
        assert!(!has("as an end-user no manual intervention is required"));
        assert!(has(
            "turing cards require no manual intervention. intervention required for pascal users"
        ));
        assert!(has("if you do not do this, manual intervention is needed"));
        assert!(has(
            "the old configuration will not work without manual intervention"
        ));
        assert!(has("do not forget that manual intervention is required"));
        assert!(has("no upgrade completes without manual intervention"));
    }
}
