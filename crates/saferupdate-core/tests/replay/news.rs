// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every item in Arch's news since 2018 and in CachyOS's blog, read by the
//! news rule through the planner the night after it was published, on a
//! CachyOS desktop that has what the item is about, each package offered a
//! new build. The items are in `news-corpus.json`, written by
//! `examples/news-corpus.rs`; whether each truly asks for manual steps,
//! read by hand, is in `news-verdicts.toml`.
//!
//! `news-table.txt` records what the rule held, what it missed, and what
//! it held that asks for nothing, each with why. After changing the rules
//! or the corpus, regenerate it as `decisions.txt` is and read the
//! difference.

use crate::machine::plan_with_news;
use crate::news_corpus::{Item, NewsCorpus};
use crate::{DIR, as_recorded};
use jiff::Timestamp;
use saferupdate_core::rules::Rules;
use saferupdate_core::sources::{News, NewsItem, Unavailable};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::sync::LazyLock;

static NEWS: LazyLock<NewsCorpus> = LazyLock::new(|| {
    let json = fs::read_to_string(format!("{DIR}/news-corpus.json")).expect("the corpus is there");
    serde_json::from_str(&json).expect("the corpus reads")
});

static VERDICTS: LazyLock<Vec<Verdict>> = LazyLock::new(|| {
    let toml =
        fs::read_to_string(format!("{DIR}/news-verdicts.toml")).expect("the verdicts are there");
    toml::from_str::<Verdicts>(&toml)
        .expect("the verdicts read")
        .item
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verdicts {
    item: Vec<Verdict>,
}

/// Whether an item asks for manual steps, as a person reads it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verdict {
    title: String,
    id: String,
    asks: bool,
    /// What a machine it concerns has besides the desktop.
    packages: Vec<String>,
    why: String,
}

#[test]
fn every_item_has_a_verdict() {
    let items: Vec<(&str, &str)> = NEWS
        .items
        .iter()
        .map(|item| (item.id.as_str(), item.title.as_str()))
        .collect();
    let verdicts: Vec<(&str, &str)> = VERDICTS
        .iter()
        .map(|verdict| (verdict.id.as_str(), verdict.title.as_str()))
        .collect();
    assert_eq!(items, verdicts);
}

#[test]
fn the_news_is_held_as_recorded() {
    as_recorded("news-table.txt", &table(&Rules::default()));
}

/// What the rule makes of each item, as one line for each item it holds
/// or that asks for steps, below a count for each feed. An item that asks
/// for steps with packages a desktop lacks is read on a desktop without
/// them too, where holding it is as wrong as holding one that asks nothing.
fn table(rules: &Rules) -> String {
    let mut counts = String::new();
    let mut lines = String::new();
    for (feed, name) in [
        ("https://archlinux.org/feeds/news/", "Arch's news"),
        ("https://cachyos.org/rss.xml", "CachyOS's blog"),
    ] {
        let mut count = Count::default();
        let mut line = |said: &str, item: &Item, why: &str| {
            let day = item.published.strftime("%Y-%m-%d");
            writeln!(lines, "{said:<12} {day} {}: {why}", item.title).unwrap();
        };
        for (item, verdict) in NEWS.items.iter().zip(VERDICTS.iter()) {
            if item.feed != feed {
                continue;
            }
            let held_where_it_concerns = held(rules, item, &verdict.packages);
            match (verdict.asks, held_where_it_concerns) {
                (true, true) => {
                    count.held += 1;
                    line("held", item, &verdict.why);
                }
                (true, false) => {
                    count.missed += 1;
                    line("missed", item, &verdict.why);
                }
                (false, true) => {
                    count.wrongly_held += 1;
                    line("wrongly held", item, &verdict.why);
                }
                (false, false) => count.asking_none += 1,
            }
            let elsewhere = verdict.asks
                && !verdict.packages.is_empty()
                && !verdict
                    .packages
                    .iter()
                    .any(|name| NEWS.desktop.contains(name));
            if elsewhere {
                count.elsewhere += 1;
                if held(rules, item, &[]) {
                    count.held_elsewhere += 1;
                    let without = verdict.packages.join(", ");
                    line(
                        "wrongly held",
                        item,
                        &format!("on a desktop without {without}"),
                    );
                }
            }
        }
        let asking = count.held + count.missed;
        let asking_none = count.wrongly_held + count.asking_none;
        writeln!(
            counts,
            "{name}: of {asking} items asking for steps, {} held and {} missed; of \
             {asking_none} asking for none, {} held; of {} asking for steps with packages \
             a desktop lacks, {} held on a desktop without them",
            count.held, count.missed, count.wrongly_held, count.elsewhere, count.held_elsewhere
        )
        .unwrap();
    }
    format!("{counts}\n{lines}")
}

#[derive(Default)]
struct Count {
    held: usize,
    missed: usize,
    wrongly_held: usize,
    asking_none: usize,
    elsewhere: usize,
    held_elsewhere: usize,
}

/// Whether the plan made the night after `item` was published holds
/// everything for it, on a desktop with `packages` besides.
fn held(rules: &Rules, item: &Item, packages: &[String]) -> bool {
    let packages: BTreeSet<String> = NEWS.desktop.iter().chain(packages).cloned().collect();
    let night = Timestamp::from_second(item.published.as_second() + 86_400).unwrap();
    !plan_with_news(rules, &packages, &mut OneItem(item), night)
        .news()
        .is_empty()
}

/// News with `item` alone in it.
struct OneItem<'c>(&'c Item);

impl News for OneItem<'_> {
    fn items(&mut self, url: &str) -> Result<Vec<NewsItem>, Unavailable> {
        let item = self.0;
        Ok(if url == item.feed {
            vec![NewsItem {
                id: item.id.clone(),
                title: item.title.clone(),
                link: item.link.clone(),
                published: item.published.as_second(),
                body: item.body.clone(),
            }]
        } else {
            Vec::new()
        })
    }

    fn page(&mut self, url: &str) -> Result<String, Unavailable> {
        self.0
            .page
            .clone()
            .filter(|_| url == self.0.link)
            .ok_or_else(|| Unavailable::new(url, "not in the corpus"))
    }
}
