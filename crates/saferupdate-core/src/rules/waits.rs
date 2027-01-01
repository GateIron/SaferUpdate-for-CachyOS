// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The waits a person may set, each of which is one key of the rules: how long
//! each is, and the change to `/etc/saferupdate.conf` that sets one.

use super::{BUILT_IN, Rules, read};
use crate::Error;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use toml_edit::{DocumentMut, Item, TomlError, Value};

/// What a wait is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitFor {
    /// Kernels and graphics drivers.
    Kernels,
    /// A new series of what the system runs on.
    Foundation,
    /// A new series of the desktop or of its libraries.
    Desktop,
    /// AUR packages that are new here, or whose maintainers changed.
    Aur,
    /// Security fixes to what starts the machine.
    SecurityFixes,
    /// The version after one with a reported problem.
    LaterVersions,
}

/// A wait, as it is set now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Wait {
    /// What waits.
    pub name: WaitFor,
    /// The days it waits.
    pub days: u32,
    /// The days it waits with no settings changed.
    pub recommended: u32,
    /// The fewest days it can wait, whatever is set.
    pub least: u32,
    /// The most days it can be set to.
    pub most: u32,
}

impl Wait {
    /// The most days a wait may be set to.
    pub const MOST_DAYS: u32 = 60;
}

impl WaitFor {
    const ALL: [Self; 6] = [
        Self::Kernels,
        Self::Foundation,
        Self::Desktop,
        Self::Aur,
        Self::SecurityFixes,
        Self::LaterVersions,
    ];

    /// The table and the key that set it.
    fn key(self) -> (&'static str, &'static str) {
        match self {
            Self::Kernels => ("boot", "wait_days"),
            Self::Foundation => ("releases", "foundation_wait_days"),
            Self::Desktop => ("releases", "series_wait_days"),
            Self::Aur => ("aur", "wait_days"),
            Self::SecurityFixes => ("boot", "urgent_wait_days"),
            Self::LaterVersions => ("reports", "later_version_days"),
        }
    }

    fn set_in(self, rules: &Rules) -> u32 {
        match self {
            Self::Kernels => rules.boot.wait_days,
            Self::Foundation => rules.releases.foundation_wait_days(),
            Self::Desktop => rules.releases.series_wait_days,
            Self::Aur => rules.aur.wait_days,
            Self::SecurityFixes => rules.boot.urgent_wait_days,
            Self::LaterVersions => rules.reports.later_version_days,
        }
    }
}

impl Rules {
    /// The waits a person may set.
    #[must_use]
    pub fn waits(&self) -> Vec<Wait> {
        let shipped = Self::default();
        WaitFor::ALL
            .into_iter()
            .map(|name| {
                let set = name.set_in(self);
                let (least, most) = match name {
                    // Any new build of these waits that long.
                    WaitFor::Foundation | WaitFor::Desktop => {
                        (self.releases.build_wait_days, Wait::MOST_DAYS)
                    }
                    // A security fix never waits longer than another build.
                    WaitFor::SecurityFixes => (0, Wait::MOST_DAYS.min(self.boot.wait_days)),
                    _ => (0, Wait::MOST_DAYS),
                };
                let days = match name {
                    WaitFor::SecurityFixes => set.min(self.boot.wait_days),
                    _ => set.max(least),
                };
                Wait {
                    name,
                    days,
                    recommended: name.set_in(&shipped),
                    least,
                    most: most.max(days),
                }
            })
            .collect()
    }
}

/// The text of the settings at `path` with each wait in `wanted` set to its
/// days, and all else as it was. The key of a wait set to the recommended days
/// is left out, so that it follows what is recommended.
///
/// # Errors
///
/// When the settings are not valid.
pub fn set_waits(path: &Path, wanted: &BTreeMap<WaitFor, u32>) -> Result<String, Error> {
    let invalid = |why: String| Error::RulesInvalid {
        path: path.to_owned(),
        why,
    };
    let text = read(path)?.unwrap_or_default();
    let (shipped, before) = (Rules::default(), Rules::reading(BUILT_IN, path, &text)?);
    let mut document: DocumentMut = text
        .parse()
        .map_err(|error: TomlError| invalid(error.message().to_owned()))?;
    let days = |wait: WaitFor| {
        let kept = wait.set_in(&before);
        wanted.get(&wait).copied().unwrap_or(kept)
    };
    for wait in WaitFor::ALL {
        // One set to what it has already may still be written in the file.
        if wanted.get(&wait) == Some(&wait.set_in(&shipped)) {
            leave_out(&mut document, wait, days(wait));
        } else if days(wait) != wait.set_in(&before) {
            write(&mut document, wait, days(wait));
        }
    }
    // The foundation waits as the desktop does until it has days of its own,
    // so a change to the desktop's can move it.
    let after = Rules::reading(BUILT_IN, path, &document.to_string())?;
    for wait in WaitFor::ALL {
        if days(wait) != wait.set_in(&after) {
            write(&mut document, wait, days(wait));
        }
    }
    Ok(document.to_string())
}

fn write(document: &mut DocumentMut, wait: WaitFor, days: u32) {
    let (table, key) = wait.key();
    let item = &mut document
        .as_table_mut()
        .entry(table)
        .or_insert_with(toml_edit::table)[key];
    let mut days = Value::from(i64::from(days));
    if let Some(old) = item.as_value() {
        *days.decor_mut() = old.decor().clone();
    }
    *item = Item::Value(days);
}

/// Takes out the key of `wait`, or sets it to `days` when a comment would go
/// with it.
fn leave_out(document: &mut DocumentMut, wait: WaitFor, days: u32) {
    let (table, key) = wait.key();
    let comments = |document: &DocumentMut| document.to_string().matches('#').count();
    let mut without = document.clone();
    if let Some(table) = without.get_mut(table).and_then(Item::as_table_like_mut) {
        table.remove(key);
    }
    if comments(&without) == comments(document) {
        *document = without;
    } else {
        write(document, wait, days);
    }
}

#[cfg(test)]
mod tests {
    use super::WaitFor::{self, Aur, Desktop, Foundation, Kernels, SecurityFixes};
    use super::set_waits;
    use crate::rules::Rules;
    use std::collections::BTreeMap;
    use std::fs;

    /// The settings `text` once `wanted` is set in them, and the waits then.
    fn set(text: &str, wanted: &[(WaitFor, u32)]) -> (String, BTreeMap<WaitFor, u32>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saferupdate.conf");
        fs::write(&path, text).unwrap();
        let text = set_waits(&path, &wanted.iter().copied().collect()).unwrap();
        fs::write(&path, &text).unwrap();
        let rules = Rules::with_overrides(&path).unwrap();
        let waits = rules.waits().into_iter();
        (text, waits.map(|wait| (wait.name, wait.days)).collect())
    }

    #[test]
    fn setting_a_wait_keeps_all_else_a_person_wrote() {
        for (before, wanted, after) in [
            ("", &[(Kernels, 21)][..], "[boot]\nwait_days = 21\n"),
            (
                "# Mine.\n[boot]\nwait_days = 21 # as 620 froze\npackages = []\n",
                &[(Kernels, 28), (Aur, 3)],
                "# Mine.\n[boot]\nwait_days = 28 # as 620 froze\npackages = []\n\n\
                 [aur]\nwait_days = 3\n",
            ),
            (
                "[boot]\nwait_days = 21\npackages = []\n\n[news]\nrecent_days = 9\n",
                &[(Kernels, 14)],
                "[boot]\npackages = []\n\n[news]\nrecent_days = 9\n",
            ),
            (
                "# As 620 froze.\nboot.wait_days = 21\n",
                &[(Kernels, 14)],
                "# As 620 froze.\nboot.wait_days = 14\n",
            ),
            (
                "boot = { wait_days = 21, urgent_wait_days = 3 }\n",
                &[(Kernels, 14)],
                "boot = { urgent_wait_days = 3 }\n",
            ),
            (
                "[boot.archive]\nrepositories = []\n",
                &[(Kernels, 21)],
                "[boot]\nwait_days = 21\n[boot.archive]\nrepositories = []\n",
            ),
        ] {
            assert_eq!(set(before, wanted).0, after, "{before}");
        }
    }

    #[test]
    fn the_desktop_and_the_foundation_are_set_apart() {
        let both = "[releases]\nseries_wait_days = 10\n";
        for (wanted, desktop, foundation) in [
            (&[][..], 10, 10),
            (&[(Desktop, 21)], 21, 10),
            (&[(Desktop, 7)], 7, 10),
            (&[(Foundation, 3)], 10, 3),
            (&[(Desktop, 7), (Foundation, 7)], 7, 7),
        ] {
            let waits = set(both, wanted).1;
            assert_eq!(
                (waits[&Desktop], waits[&Foundation]),
                (desktop, foundation),
                "{wanted:?}"
            );
        }

        let (text, _) = set("", &[(Desktop, 3)]);
        assert!(text.contains("foundation_wait_days = 7"), "{text}");
        let (text, _) = set(&text, &[(Desktop, 7), (Foundation, 7)]);
        assert!(!text.contains("wait_days"), "{text}");
    }

    #[test]
    fn a_security_fix_never_waits_longer_than_another_build() {
        assert_eq!(set("", &[(Kernels, 3)]).1[&SecurityFixes], 3);
        assert_eq!(set("", &[(SecurityFixes, 21)]).1[&SecurityFixes], 14);
    }
}
