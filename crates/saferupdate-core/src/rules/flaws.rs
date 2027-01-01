// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The flaw rule: a build that fixes a security flaw under attack does not
//! wait for time, and one that fixes a serious flaw waits less.

use super::graph::{Graph, Node};
use super::pkgver;
use super::release::is_prerelease;
use super::values::{DirectoryUrl, FreshMinutes, HttpsUrl};
use crate::sources::{Flaws, KnownFlaws};
use alpm::vercmp;
use serde::Deserialize;
use std::cmp::Ordering;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FlawRules {
    pub(crate) tracker: HttpsUrl,
    /// The ratings there of a serious flaw.
    pub(crate) severities: Vec<String>,
    /// CISA's catalog of the flaws under attack.
    pub(crate) exploited: HttpsUrl,
    /// Days a flaw of the kernel's in the catalog counts, from when it was
    /// added.
    pub(crate) exploited_days: u32,
    /// Where a flaw's record is, once its CVE number is added.
    pub(crate) records: DirectoryUrl,
    pub(crate) fresh_minutes: FreshMinutes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Urgency {
    Serious,
    /// A flaw under attack.
    Exploited,
}

/// Read only when a build waits for time.
pub(super) struct Fixes(KnownFlaws);

impl Fixes {
    pub(super) fn none() -> Self {
        Self(KnownFlaws::default())
    }

    pub(super) fn read(source: &mut dyn Flaws, warnings: &mut Vec<String>) -> Self {
        let known = source.known_flaws();
        warnings.extend(known.missing.iter().map(|missing| {
            format!(
                "The security fixes could not be updated. Only those read before count: {missing}"
            )
        }));
        Self(known)
    }

    /// The most pressing flaw that `version` of the package `node` offers
    /// fixes and the one installed has, by its CVE number.
    pub(super) fn of(&self, node: &Node<'_>, version: &str) -> Option<(Urgency, &str)> {
        let installed = node.installed_version()?;
        let kernel = node.offer().kernel;
        let name = if kernel {
            arch_kernel(node.name())
        } else {
            node.name()
        };
        let compared = |version: &str| {
            if kernel {
                kernel_version(version)
            } else {
                Some(version.to_owned())
            }
        };
        let (installed, version) = (compared(installed)?, compared(version)?);
        let is_before = |a: &str, b: &str| vercmp(a, b) == Ordering::Less;
        let listed = self.0.flaws.iter().filter_map(|flaw| {
            let (affected, fixed) = (compared(&flaw.affected)?, compared(&flaw.fixed)?);
            let is_fixed = flaw.packages.iter().any(|package| package == name)
                && !is_before(&installed, &affected)
                && is_before(&installed, &fixed)
                && !is_before(&version, &fixed);
            let urgency = if flaw.exploited {
                Urgency::Exploited
            } else {
                Urgency::Serious
            };
            is_fixed.then_some((urgency, flaw.id.as_str()))
        });
        let in_kernel = self.0.kernel.iter().filter_map(|flaw| {
            let lacks = |version: &str| {
                flaw.fixed.iter().any(|(from, before)| {
                    !is_before(version, from)
                        && before
                            .as_ref()
                            .is_none_or(|before| is_before(version, before))
                })
            };
            (kernel && lacks(&version) && !lacks(&installed))
                .then_some((Urgency::Exploited, flaw.id.as_str()))
        });
        listed.chain(in_kernel).max_by_key(|(urgency, _)| *urgency)
    }

    /// The flaw under attack that `version` of the package `node` offers
    /// fixes, by its CVE number.
    pub(super) fn under_attack(&self, node: &Node<'_>, version: &str) -> Option<&str> {
        self.of(node, version)
            .filter(|(urgency, _)| *urgency == Urgency::Exploited)
            .map(|(_, id)| id)
    }
}

/// The updates `graph` offers that fix a flaw under attack, by name.
pub(crate) fn fixing_attacked(
    graph: &Graph<'_>,
    flaws: &mut dyn Flaws,
    warnings: &mut Vec<String>,
) -> BTreeSet<String> {
    let fixes = Fixes::read(flaws, warnings);
    graph
        .nodes()
        .filter(|node| {
            let version = &node.offer().package.version;
            fixes.under_attack(node, version).is_some()
        })
        .map(|node| node.name().to_owned())
        .collect()
}

/// Arch's kernel that follows the same releases as `name`: the long-term one
/// or the newest one.
fn arch_kernel(name: &str) -> &str {
    if name.ends_with("-lts") {
        "linux-lts"
    } else {
        "linux"
    }
}

/// The kernel release a build is of, such as `7.4.2`, or none for a release
/// candidate, whose fixes no list gives.
fn kernel_version(version: &str) -> Option<String> {
    let (pkgver, _) = pkgver(version);
    let release: Vec<&str> = pkgver
        .split('.')
        .take_while(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
        .collect();
    (!is_prerelease(version) && !release.is_empty()).then(|| release.join("."))
}

#[cfg(test)]
mod tests {
    use super::kernel_version;

    #[test]
    fn a_kernel_s_version_is_its_release_whoever_builds_it() {
        let release = |version| kernel_version(version);

        assert_eq!(release("7.4.2-1.1").as_deref(), Some("7.4.2"));
        assert_eq!(release("7.4.1.arch1-1").as_deref(), Some("7.4.1"));
        assert_eq!(release("5.19.15.hardened2-1").as_deref(), Some("5.19.15"));
        assert_eq!(release("7.5rc3-1"), None);
        assert_eq!(release("7.5.rc3-1"), None);
    }
}
