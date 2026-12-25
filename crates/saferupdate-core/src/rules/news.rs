// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The news rule: a recent item in the news that asks for manual steps
//! with a package on the machine holds the whole update until a person
//! acknowledges it. Arch's titles name the package an item is about.

use super::boot::has_word;
use super::days;
use super::values::{HttpsUrl, Phrase};
use crate::sources::{News, NewsItem};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewsRules {
    /// The RSS feeds read.
    pub(super) feeds: Vec<HttpsUrl>,
    /// How many days an item counts after it is published.
    recent_days: u32,
    /// What an item's title or text says when it asks for manual steps.
    phrases: Vec<Phrase>,
}

impl NewsRules {
    /// How long an item is read for after it is published, in seconds.
    pub(super) fn window(&self) -> i64 {
        days(self.recent_days)
    }

    /// The recent items that ask for manual steps, whose titles name one of
    /// `packages`, and are not in `acknowledged`, oldest first, with a
    /// warning for each feed that cannot be read.
    pub(super) fn unread(
        &self,
        news: &mut dyn News,
        now: i64,
        acknowledged: &BTreeSet<String>,
        packages: &BTreeSet<&str>,
    ) -> (Vec<NewsItem>, Vec<String>) {
        let mut items = Vec::new();
        let mut warnings = Vec::new();
        for feed in &self.feeds {
            match news.items(feed) {
                Ok(read) => items.extend(read.into_iter().filter(|item| {
                    item.published + days(self.recent_days) >= now
                        && !acknowledged.contains(&item.id)
                        && self.asks_for_steps(item)
                        && names_one_of(&item.title, packages)
                })),
                Err(unavailable) => warnings.push(format!(
                    "the news could not be read, so it was not checked for manual steps: \
                     {unavailable}: {}",
                    unavailable.source
                )),
            }
        }
        items.sort_by_key(|item| item.published);
        (items, warnings)
    }

    fn asks_for_steps(&self, item: &NewsItem) -> bool {
        let text = format!("{}\n{}", item.title, item.body).to_lowercase();
        self.phrases.iter().any(|phrase| has_word(&text, phrase))
    }
}

/// Whether a title names one of `packages`: as a word made of what a
/// package's name can hold, in any case.
fn names_one_of(title: &str, packages: &BTreeSet<&str>) -> bool {
    title
        .to_lowercase()
        .split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '+' | '-')))
        .map(|word| word.trim_matches(|c| matches!(c, '.' | '-')))
        .any(|word| packages.contains(word))
}

#[cfg(test)]
mod tests {
    use super::names_one_of;
    use std::collections::BTreeSet;

    #[test]
    fn a_title_names_a_package_as_a_word_of_its_own() {
        let packages = BTreeSet::from(["mkinitcpio", "kea", "varnish", "linux"]);

        assert!(names_one_of(
            "Mkinitcpio >=42 requires manual intervention for TPM2-based unlocking",
            &packages
        ));
        assert!(names_one_of(
            "kea >= 1:3.0.3-6 update requires manual intervention",
            &packages
        ));
        assert!(names_one_of(
            "Breaking changes for all users of `varnish`.",
            &packages
        ));
        assert!(!names_one_of(
            "virtualbox-ext-vnc >= 7.2.12-2 requires manual intervention",
            &packages
        ));
        assert!(!names_one_of(
            "linux-firmware upgrade requires manual intervention",
            &packages
        ));
    }
}
