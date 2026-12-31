// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which installed kernels a package has ready-built modules for, and which
//! it had them for and has no more: a kernel replaced without a build of the
//! package for the new one leaves its modules behind, where nothing loads
//! them.

use crate::pacman::{kernel_release, module_release};
use std::collections::{BTreeMap, BTreeSet};

/// The installed kernels: each one's package, by its release.
pub(crate) type Kernels = BTreeMap<String, String>;

/// The releases of `kernels` that a package with `files` should have modules
/// for and has not. Those are of the same line as one it has modules for that
/// is gone. A package need not serve every kernel installed, and says nowhere
/// which it does.
pub(crate) fn lacking<'k>(files: &[String], kernels: &'k Kernels) -> BTreeSet<&'k str> {
    // A kernel's own modules are of its release alone.
    if files.iter().any(|file| kernel_release(file).is_some()) {
        return BTreeSet::new();
    }
    let served = served(files);
    let gone: BTreeSet<Vec<&str>> = served
        .iter()
        .filter(|&&release| !kernels.contains_key(release))
        .map(|release| line(release))
        .collect();
    kernels
        .keys()
        .map(String::as_str)
        .filter(|release| !served.contains(release) && gone.contains(&line(release)))
        .collect()
}

/// The releases that `files` have modules for.
pub(crate) fn served(files: &[String]) -> BTreeSet<&str> {
    files
        .iter()
        .filter_map(|file| module_release(file))
        .collect()
}

/// What stays the same in a kernel's `release` from one build to the next:
/// `cachyos-lts` of `6.18.3-2-cachyos-lts`, and `arch` of `7.3.8-arch1-1`. A
/// number after the build's own is the kernel's name: `lts66` is not `lts`.
fn line(release: &str) -> Vec<&str> {
    let is_number = |part: &str| part.chars().all(|c| c.is_ascii_digit() || c == '.');
    let is_candidate = |part: &str| part.strip_prefix("rc").is_some_and(is_number);
    let parts: Vec<&str> = release.split('-').skip(1).collect();
    let build = parts.iter().rposition(|part| is_number(part)).unwrap_or(0);
    let (before, name) = parts.split_at(build);
    before
        .iter()
        .filter(|part| !is_candidate(part))
        .map(|part| part.trim_end_matches(|c: char| c.is_ascii_digit()))
        .chain(name.iter().copied().filter(|part| !is_number(part)))
        .filter(|part| !part.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Kernels, lacking};

    #[test]
    fn a_kernel_lacks_the_modules_its_last_build_had() {
        let own = "7.3.0-1-cachyos/pkgbase";
        for (files, installed, lacks) in [
            (
                &["7.3.8-arch1-1/a.ko.zst"][..],
                &["7.4.1-arch1-2", "6.18.3-1-lts"][..],
                &["7.4.1-arch1-2"][..],
            ),
            (&["7.3.8-arch1-1/a.ko"], &["7.3.8-arch1-1"], &[]),
            // Its kernel was removed.
            (
                &["6.18.3-1-cachyos-lts/a.ko"],
                &["7.4.0-3-cachyos", "6.18.4-1-lts"],
                &[],
            ),
            (
                &["7.3.0-rc7-1-mainline/a.ko"],
                &["7.3.0-1-mainline"],
                &["7.3.0-1-mainline"],
            ),
            (
                &["7.3.8-1/a.ko", "6.18.3-1-lts/a.ko"],
                &["7.4.1-1", "6.18.3-1-lts"],
                &["7.4.1-1"],
            ),
            // Another kernel, whose name differs by a number alone.
            (
                &["6.6.11-1-lts66/a.ko"],
                &["6.6.12-1-lts66", "6.18.4-1-lts"],
                &["6.6.12-1-lts66"],
            ),
            (&["7.3.8-1.1-zen/a.ko"], &["7.4.1-2-zen"], &["7.4.1-2-zen"]),
            (&[own, "7.3.0-1-cachyos/a.ko"], &["7.4.0-1-cachyos"], &[]),
        ] {
            let files: Vec<String> = files
                .iter()
                .map(|file| format!("usr/lib/modules/{file}"))
                .collect();
            let kernels: Kernels = installed
                .iter()
                .map(|release| ((*release).to_owned(), "linux".to_owned()))
                .collect();

            let found: Vec<&str> = lacking(&files, &kernels).into_iter().collect();

            assert_eq!(found, lacks, "{files:?} with {installed:?}");
        }
    }
}
