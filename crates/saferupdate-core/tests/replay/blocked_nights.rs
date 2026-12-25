// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! A count made without the planner: the nights on which the whole update
//! would wait if a release of any of eight packages held it, which is how
//! the waits in the rules were first weighed. A night is blocked while a
//! new series of one of them is under 7 days old by Arch's archive, or any
//! build of them under a day, and the update installs on every other
//! night. Every upload counts, testing and unstable ones included.

use crate::corpus::Corpus;
use jiff::Timestamp;
use std::collections::HashSet;

/// KDE Frameworks are counted by kconfig alone.
const WATCHED: [&str; 8] = [
    "qt6-base",
    "plasma-workspace",
    "kwin",
    "kconfig",
    "systemd",
    "glibc",
    "mesa",
    "mkinitcpio",
];

#[derive(Debug, PartialEq)]
pub struct Measured {
    pub blocked: usize,
    pub longest_blocked: usize,
    pub gaps: Vec<i64>,
}

pub fn measure(corpus: &Corpus, nights: &[Timestamp]) -> Measured {
    let mut builds: Vec<(Timestamp, bool)> = Vec::new();
    for package in corpus
        .packages
        .iter()
        .filter(|package| WATCHED.contains(&package.name.as_str()))
    {
        let mut seen = HashSet::new();
        for uploaded in &package.uploaded {
            if let Some(series) = series(&package.name, &uploaded.version) {
                builds.push((uploaded.at, seen.insert(series)));
            }
        }
    }
    let blocked: Vec<bool> = nights
        .iter()
        .map(|&night| {
            builds.iter().any(|&(at, new_series)| {
                let age = night.as_second() - at.as_second();
                age >= 0 && (age < 86_400 || (new_series && age < 7 * 86_400))
            })
        })
        .collect();
    let mut longest_blocked = 0;
    let mut run = 0;
    for &blocked in &blocked {
        run = if blocked { run + 1 } else { 0 };
        longest_blocked = longest_blocked.max(run);
    }
    let installs: Vec<i64> = nights
        .iter()
        .zip(&blocked)
        .filter(|&(_, &blocked)| !blocked)
        .map(|(night, _)| night.as_second())
        .collect();
    Measured {
        blocked: blocked.iter().filter(|&&blocked| blocked).count(),
        longest_blocked,
        gaps: installs
            .windows(2)
            .map(|pair| (pair[1] - pair[0]) / 86_400)
            .collect(),
    }
}

/// The series a version begins, or none for a pre-release: Plasma numbers
/// its betas x.y.80 and up.
fn series(package: &str, version: &str) -> Option<String> {
    let version = version
        .rsplit_once(':')
        .map_or(version, |(_, version)| version);
    let pkgver = version
        .rsplit_once('-')
        .map_or(version, |(pkgver, _)| pkgver);
    if ["alpha", "beta", "rc"]
        .iter()
        .any(|tag| pkgver.contains(tag))
    {
        return None;
    }
    let parts: Vec<&str> = pkgver.split(['.', '+']).collect();
    let beta = |part: &&str| part.parse::<u32>().is_ok_and(|minor| minor >= 80);
    if ["plasma-workspace", "kwin"].contains(&package) && parts.get(2).is_some_and(beta) {
        return None;
    }
    let length = if ["systemd", "mkinitcpio"].contains(&package) {
        1
    } else {
        2
    };
    Some(
        parts
            .iter()
            .take(length)
            .copied()
            .collect::<Vec<_>>()
            .join("."),
    )
}
