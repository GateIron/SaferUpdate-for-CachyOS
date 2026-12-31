// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Writes the corpus that the news replay in `tests/replay` runs on: every
//! item since 2018 in the news feeds the rules read, and what a CachyOS
//! desktop has installed.
//!
//! The items' text is their authors', so the corpus keeps, beside the title,
//! date and address, only the spans the rules in `data/rules.toml` match.
//! After adding a phrase to the rules, write the corpus again.
//!
//! Arch's feed has only the last ten items, so they are read from the archive
//! at `/news/`, each dated at the start of its day, UTC. CachyOS's feed has
//! every post, but only its subtitle, so a post's section of manual steps is
//! read from its page.
//!
//! Run it from the workspace with a directory to keep what it reads, so that
//! a second run reads nothing again:
//!
//! ```sh
//! cargo run -p saferupdate-core --example news-corpus -- ~/.cache/saferupdate-news
//! ```

// The replay's own types: an example cannot import from a test target.
#[path = "../tests/replay/news_corpus.rs"]
mod news_corpus;

use curl::easy::Easy;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use news_corpus::{Item, NewsCorpus};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::{env, fs};

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

const ARCH: &str = "https://archlinux.org";
const ARCH_FEED: &str = "https://archlinux.org/feeds/news/";
const CACHYOS_FEED: &str = "https://cachyos.org/rss.xml";
const DESKTOP: &str = "https://raw.githubusercontent.com/CachyOS/CachyOS-Live-ISO/master/archiso/packages_desktop.x86_64";
const BASE: &str = "https://archlinux.org/packages/core/any/base/json/";

const SINCE: &str = "2018-01-01";

/// How many words before a phrase the rules read for a negation.
const NEGATION_REACH: usize = 4;

#[derive(serde::Deserialize)]
struct Rules {
    news: NewsRules,
}

#[derive(serde::Deserialize)]
struct NewsRules {
    phrases: Vec<String>,
    pages: Vec<PageRules>,
}

#[derive(serde::Deserialize)]
struct PageRules {
    feed: String,
    section: String,
    section_end: String,
    phrases: Vec<String>,
}

fn main() -> Result<()> {
    let cache = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("usage: news-corpus <directory to keep what is read in>")?;
    fs::create_dir_all(&cache)?;
    let mut fetcher = Fetcher { cache };
    let rules: Rules = toml::from_str(&fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/rules.toml"
    ))?)?;
    let news = rules.news;
    let page = news
        .pages
        .iter()
        .find(|page| page.feed == CACHYOS_FEED)
        .ok_or("CachyOS's posts are not read on their pages")?;

    let mut items = arch_items(&mut fetcher, &news.phrases)?;
    items.extend(cachyos_items(&mut fetcher, &news.phrases, page)?);
    let corpus = NewsCorpus {
        desktop: desktop(&mut fetcher)?,
        items,
    };

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/replay/news-corpus.json");
    let mut json = serde_json::to_string_pretty(&corpus)?;
    json.push('\n');
    fs::write(path, json)?;
    eprintln!("wrote {path}");
    Ok(())
}

/// Newest first.
fn arch_items(fetcher: &mut Fetcher, phrases: &[String]) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    for page in 1.. {
        let list = fetcher.text(&format!("{ARCH}/news/?page={page}"))?;
        let mut rows = list.split("<td>").skip(1).peekable();
        if rows.peek().is_none() {
            break;
        }
        let mut older = false;
        for row in rows {
            // A row's first cell is its date, its second its link.
            let Some((day, rest)) = row.split_once("</td>") else {
                continue;
            };
            let Ok(date) = day.parse::<Date>() else {
                continue;
            };
            if day < SINCE {
                older = true;
                break;
            }
            let anchor = between(rest, "<a href=\"", "</a>").ok_or("a row with no link")?;
            let (href, _) = anchor.split_once('"').ok_or("a link with no end")?;
            let (_, title) = anchor.rsplit_once('>').ok_or("a link with no title")?;
            let page = fetcher.text(&format!("{ARCH}{href}"))?;
            let article = between(
                &page,
                "<div class=\"article-content\" itemprop=\"articleBody\">",
                "</div>",
            )
            .ok_or_else(|| format!("{href} has no article"))?;
            items.push(Item {
                feed: ARCH_FEED.to_owned(),
                id: format!("tag:archlinux.org,{day}:{href}"),
                title: unescaped(title),
                link: format!("{ARCH}{href}"),
                published: date.to_zoned_datetime(TimeZone::UTC)?.timestamp(),
                body: spans(&on_one_line(&without_tags(article)), phrases),
                page: None,
            });
        }
        if older {
            break;
        }
    }
    Ok(items)
}

fn cachyos_items(
    fetcher: &mut Fetcher,
    phrases: &[String],
    rules: &PageRules,
) -> Result<Vec<Item>> {
    let xml = fetcher.text(CACHYOS_FEED)?;
    let document = roxmltree::Document::parse(&xml)?;
    let parser = jiff::fmt::rfc2822::DateTimeParser::new();
    let mut items = Vec::new();
    for item in document
        .descendants()
        .filter(|node| node.has_tag_name("item"))
    {
        let text = |tag: &str| {
            item.children()
                .find(|child| child.has_tag_name(tag))
                .and_then(|child| child.text())
                .map(str::trim)
                .unwrap_or_default()
                .to_owned()
        };
        let link = text("link");
        let page = fetcher.text(&link)?;
        let article = between(&page, "<article>", "</article>")
            .ok_or_else(|| format!("{link} has no article"))?;
        items.push(Item {
            feed: CACHYOS_FEED.to_owned(),
            id: text("guid"),
            title: text("title"),
            published: parser.parse_timestamp(text("pubDate"))?,
            body: spans(&on_one_line(&without_tags(&text("description"))), phrases),
            page: Some(section(&without_tags(article), rules)),
            link,
        });
    }
    Ok(items)
}

/// What CachyOS's desktop installation medium installs on every machine,
/// and what `base` depends on, by name.
fn desktop(fetcher: &mut Fetcher) -> Result<Vec<String>> {
    let base: serde_json::Value = serde_json::from_str(&fetcher.text(BASE)?)?;
    let depends = base["depends"]
        .as_array()
        .ok_or("base lists no dependencies")?;
    let mut names: Vec<String> = fetcher
        .text(DESKTOP)?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        // The medium carries every card's driver, and an installed desktop
        // has NVIDIA's only on an NVIDIA card.
        .filter(|name| !name.contains("nvidia") && !name.contains("archiso"))
        .map(str::to_owned)
        .chain(
            depends
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(|relation| {
                    relation
                        .split(['<', '>', '='])
                        .next()
                        .unwrap_or(relation)
                        .to_owned()
                }),
        )
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// Each of `phrases` in `text`, one to a line, with the words before it in
/// its clause that a negation is read in.
fn spans(text: &str, phrases: &[String]) -> String {
    let mut spans: Vec<String> = Vec::new();
    for clause in text.split(['.', ',', ';', ':', '!', '?', '\n']) {
        // ASCII case keeps each byte where it was, and the phrases are ASCII.
        let lower = clause.to_ascii_lowercase();
        for phrase in phrases {
            for (start, _) in lower.match_indices(phrase.as_str()) {
                let end = start + phrase.len();
                let before = &clause[..start];
                if before.chars().next_back().is_some_and(in_word)
                    || clause[end..].chars().next().is_some_and(in_word)
                {
                    continue;
                }
                let from = before
                    .split_whitespace()
                    .rev()
                    .take(NEGATION_REACH)
                    .last()
                    .map_or(start, |word| {
                        word.as_ptr() as usize - clause.as_ptr() as usize
                    });
                let span = clause[from..end]
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !spans.contains(&span) {
                    spans.push(span);
                }
            }
        }
    }
    spans.join(".\n")
}

/// The heading of the section `rules` read, the spans in it that they match,
/// and its end; empty when the post has none.
fn section(text: &str, rules: &PageRules) -> String {
    let lower = text.to_ascii_lowercase();
    let Some(start) = lower.find(&rules.section) else {
        return String::new();
    };
    let heading = start + rules.section.len();
    let (end, closing) = match lower[heading..].find(&rules.section_end) {
        Some(end) => (
            heading + end,
            &text[heading + end..heading + end + rules.section_end.len()],
        ),
        None => (text.len(), ""),
    };
    let spans = spans(&text[heading..end], &rules.phrases);
    format!("{}\n{spans}\n{closing}", &text[start..heading])
}

/// Whether `c` is part of a word, as the rules read one.
fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn between<'t>(text: &'t str, start: &str, end: &str) -> Option<&'t str> {
    let (_, after) = text.split_once(start)?;
    Some(after.split_once(end)?.0)
}

/// HTML as the feed reader makes it text: each tag a space.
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

/// As the rules read an item's text, in which a line may end within a phrase.
fn on_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A title as its feed gives it, its HTML escapes undone, as XML does.
fn unescaped(html: &str) -> String {
    html.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Keeps each answer in a directory, so that it is read only once.
struct Fetcher {
    cache: PathBuf,
}

impl Fetcher {
    fn text(&mut self, url: &str) -> Result<String> {
        let kept = self.kept(url);
        if let Ok(text) = fs::read_to_string(&kept) {
            return Ok(text);
        }
        let mut easy = Easy::new();
        easy.url(url)?;
        easy.useragent("saferupdate-news-corpus")?;
        easy.follow_location(true)?;
        let mut body = Vec::new();
        {
            let mut transfer = easy.transfer();
            transfer.write_function(|data| {
                body.extend_from_slice(data);
                Ok(data.len())
            })?;
            transfer.perform()?;
        }
        match easy.response_code()? {
            200 => {}
            status => return Err(format!("{url} answered {status}").into()),
        }
        let text = String::from_utf8(body)?;
        fs::write(&kept, &text)?;
        Ok(text)
    }

    fn kept(&self, url: &str) -> PathBuf {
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
        Path::new(&self.cache).join(name)
    }
}
