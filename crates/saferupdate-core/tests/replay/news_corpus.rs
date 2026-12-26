// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The record of the news that the news replay runs on, written by
//! `examples/news-corpus.rs` to `news-corpus.json` beside this file.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewsCorpus {
    /// What a CachyOS desktop has installed, by name.
    pub desktop: Vec<String>,
    /// Every item, newest first in each feed.
    pub items: Vec<Item>,
}

/// A news item, as its feed would have given it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    /// The feed it came from.
    pub feed: String,
    pub id: String,
    pub title: String,
    pub link: String,
    pub published: Timestamp,
    /// The spans of its text in the feed that the rules match, tags left
    /// out, one to a line, each quoted from the item at `link`.
    pub body: String,
    /// The heading of the section of the post on its page that gives its
    /// manual steps, the spans in it that the rules match and its end, one
    /// to a line, for a feed whose items are read on their pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
}
