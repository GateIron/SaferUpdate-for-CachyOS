// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The record of the last run, written as JSON for the update window to show.
//! `schema/last-run.schema.json` describes it.

use crate::apply::boot_time;
use crate::atomic;
use crate::plan::{ArchivedBuild, HoldReason, InTheWay};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

/// The version of the record's format, which goes up only for a change
/// that breaks readers, as the plan's does. A new `outcome` would.
pub const FORMAT_VERSION: u32 = 1;

/// What the last run did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(title = "SaferUpdate last run")]
pub struct LastRun {
    /// The version of this format, which changes only when a reader would
    /// misread it.
    #[schemars(schema_with = "format_version_schema")]
    pub format_version: u32,
    /// When the run started, in seconds since the Unix epoch.
    pub started: u64,
    /// When it finished, in seconds since the Unix epoch.
    pub finished: u64,
    /// How it ended.
    pub outcome: Outcome,
    /// What it installed, by name, as pacman's log records it.
    pub installed: Vec<Installed>,
    /// What it removed, by name, as pacman's log records it: packages
    /// replaced by others, or that conflicted with what installed.
    pub removed: Vec<Removed>,
    /// What waited, by name, and why.
    pub held: Vec<Held>,
    /// The older builds from CachyOS's archive that it installed.
    pub archived: Vec<ArchivedBuild>,
    /// Why it stopped, refused or failed, or what it found of a run cut
    /// short, for a person to read.
    pub errors: Vec<String>,
    /// Those of `errors` that the next start may need put right: what the
    /// install itself, a package's script or a hook failed at. None in a
    /// record of a version before 0.12.
    #[serde(default)]
    pub faults: Option<Vec<String>>,
    /// The services that stopped while their files were replaced, and could
    /// not be started again. What installed may need a restart to run them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped: Vec<String>,
    /// Whether the machine must restart for what installed to take effect:
    /// the running kernel's package, or a package the rules name as starting
    /// the machine, changed, or a kernel installed by hand still lacks a
    /// module that failed to build.
    pub restart: bool,
    /// What changed in the build of each update from the AUR it installed, for
    /// a person to review.
    #[serde(default)]
    pub reviews: Vec<Review>,
    /// What failed in runs before it that the machine has not restarted since:
    /// the next start may need it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<Earlier>,
}

/// What failed in an earlier run that installed what needs a restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Earlier {
    /// When that run started, in seconds since the Unix epoch.
    pub started: u64,
    /// The errors it recorded.
    pub errors: Vec<String>,
}

/// What changed in the build of an update from the AUR since the last one
/// built, or in all of it when none was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Review {
    /// The package's name.
    pub name: String,
    /// The version built.
    pub version: String,
    /// The file that has the changes, as a diff.
    pub changes: PathBuf,
}

fn format_version_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "const": FORMAT_VERSION })
}

/// How a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It installed what the plan installs.
    Installed,
    /// The plan installs nothing; anything held is listed.
    NothingToInstall,
    /// It was asked to stop, before anything installed or while the updates
    /// from the AUR built. What installed is listed.
    Cancelled,
    /// A check refused it before anything installed.
    Refused,
    /// It failed. What installed before it failed is listed.
    Failed,
    /// It finished a run cut short while it installed: what that run was
    /// installing installed again, as listed, and the hooks that follow an
    /// install ran.
    Finished,
    /// A run was cut short while it installed, before it changed anything, so
    /// nothing needed finishing. Nothing installed.
    Interrupted,
}

/// A package a run installed, upgraded or downgraded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Installed {
    /// Its name.
    pub name: String,
    /// The version it had before, unless it was new to the machine.
    pub from: Option<String>,
    /// The version it has now.
    pub version: String,
}

/// A package a run removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Removed {
    /// Its name.
    pub name: String,
    /// The version it had.
    pub version: String,
    /// How it was in the way of what installed. None when a package that
    /// installed replaces it, and in older records.
    #[serde(default)]
    pub because: Option<InTheWay>,
}

/// A package that waited.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Held {
    /// Its name.
    pub name: String,
    /// The version that waited.
    pub version: String,
    /// Why, and what it waits on.
    pub reason: HoldReason,
}

impl LastRun {
    /// The record of a run refused at `at`, in seconds since the Unix epoch,
    /// before it planned or changed anything.
    #[must_use]
    pub fn refused(at: u64, why: String) -> Self {
        Self::stopped(at, Outcome::Refused, why)
    }

    /// The record of a run at `at`, in seconds since the Unix epoch, that
    /// could make no plan.
    #[must_use]
    pub fn unplanned(at: u64, why: String) -> Self {
        Self::stopped(at, Outcome::Failed, why)
    }

    fn stopped(at: u64, outcome: Outcome, why: String) -> Self {
        Self {
            format_version: FORMAT_VERSION,
            started: at,
            finished: at,
            outcome,
            installed: Vec::new(),
            removed: Vec::new(),
            held: Vec::new(),
            archived: Vec::new(),
            errors: vec![why],
            faults: Some(Vec::new()),
            stopped: Vec::new(),
            restart: false,
            reviews: Vec::new(),
            earlier: Vec::new(),
        }
    }

    /// What of this record the next one keeps, on a machine last started at
    /// `booted`: not what failed of a package that has installed again since.
    fn unsettled(self, booted: u64) -> Vec<Earlier> {
        if self.finished < booted {
            return Vec::new();
        }
        let mut earlier = self.earlier;
        for run in &mut earlier {
            run.errors.retain(|error| {
                let about = error.split_once(": ").map_or("", |(subject, _)| subject);
                self.installed.iter().all(|package| package.name != about)
            });
        }
        earlier.retain(|run| !run.errors.is_empty());
        let errors = self.faults.unwrap_or(self.errors);
        if self.restart && !errors.is_empty() {
            earlier.push(Earlier {
                started: self.started,
                errors,
            });
        }
        earlier
    }

    /// What a person may install though it waited.
    #[must_use]
    pub fn set_aside(&self) -> Vec<Held> {
        self.held
            .iter()
            .filter(|held| held.reason.may_be_approved())
            .cloned()
            .collect()
    }

    /// Writes the record to `path`, whole or not at all, in place of the one
    /// before, whose errors it keeps until the machine restarts.
    ///
    /// # Errors
    ///
    /// When it cannot be written.
    pub fn write(&self, path: &Path) -> io::Result<()> {
        let before = std::fs::read(path).ok();
        let before = before.and_then(|json| serde_json::from_slice::<Self>(&json).ok());
        let before = before.filter(|before| before.started != self.started);
        let booted = boot_time().and_then(|at| u64::try_from(at).ok());
        let record = Self {
            earlier: before.map_or_else(Vec::new, |before| before.unsettled(booted.unwrap_or(0))),
            ..self.clone()
        };
        let mut json = serde_json::to_vec_pretty(&record).map_err(io::Error::other)?;
        json.push(b'\n');
        atomic::write(path, &json, 0o644)
    }
}

/// What pacman's log says a run changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Changes {
    pub(crate) installed: Vec<Installed>,
    pub(crate) removed: Vec<Removed>,
}

impl Changes {
    /// The changes in these lines of pacman's log: each package from the first
    /// version it had to the last it was given.
    pub(crate) fn from_log(log: &str) -> Self {
        let mut installed: BTreeMap<String, Installed> = BTreeMap::new();
        let mut removed: BTreeMap<String, Removed> = BTreeMap::new();
        for line in log.lines() {
            match change(line) {
                Some(Change::Removed { name, version }) => {
                    removed.entry(name.to_owned()).or_insert_with(|| Removed {
                        name: name.to_owned(),
                        version: version.to_owned(),
                        because: None,
                    });
                }
                Some(Change::Installed {
                    name,
                    from,
                    version,
                }) => {
                    installed
                        .entry(name.to_owned())
                        .and_modify(|entry| version.clone_into(&mut entry.version))
                        .or_insert_with(|| Installed {
                            name: name.to_owned(),
                            from: from.map(str::to_owned),
                            version: version.to_owned(),
                        });
                }
                None => {}
            }
        }
        Self {
            installed: installed.into_values().collect(),
            removed: removed.into_values().collect(),
        }
    }
}

enum Change<'a> {
    Installed {
        name: &'a str,
        from: Option<&'a str>,
        version: &'a str,
    },
    Removed {
        name: &'a str,
        version: &'a str,
    },
}

/// The change in a line of libalpm's own, `[time] [ALPM] upgraded name (old
/// -> new)`, `installed name (version)` or `removed name (version)`, and
/// not in what a scriptlet printed.
fn change(line: &str) -> Option<Change<'_>> {
    let (_, rest) = line.strip_prefix('[')?.split_once("] ")?;
    let action = rest.strip_prefix("[ALPM] ")?;
    let (verb, rest) = action.split_once(' ')?;
    let (name, versions) = rest.split_once(" (")?;
    let versions = versions.strip_suffix(')')?;
    match verb {
        "installed" => Some(Change::Installed {
            name,
            from: None,
            version: versions,
        }),
        "removed" => Some(Change::Removed {
            name,
            version: versions,
        }),
        "upgraded" | "downgraded" | "reinstalled" => {
            let (from, version) = versions.split_once(" -> ").unwrap_or((versions, versions));
            Some(Change::Installed {
                name,
                from: Some(from),
                version,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Changes, Installed, LastRun, Outcome, Removed};
    use crate::apply::boot_time;

    #[test]
    fn each_package_goes_from_its_first_old_version_to_its_last_new_one() {
        let log = "\
[2026-12-25T03:00:01+0000] [ALPM] transaction started
[2026-12-25T03:00:02+0000] [ALPM] upgraded archlinux-keyring (20261101-1 -> 20261201-1)
[2026-12-25T03:00:03+0000] [ALPM] installed libnew (1.0-1)
[2026-12-25T03:00:04+0000] [ALPM] upgraded editor (1.0-1 -> 2.0-1)
[2026-12-25T03:00:05+0000] [ALPM] removed libold (0.9-1)
[2026-12-25T03:00:06+0000] [ALPM-SCRIPTLET] upgraded nothing (a -> b)
[2026-12-25T03:00:06+0000] [ALPM-SCRIPTLET] echo ] [ALPM] upgraded fake (a -> b)
[2026-12-25T03:00:07+0000] [ALPM] downgraded linux-cachyos (7.3.8-1 -> 7.3.6-1)
[2026-12-25T03:00:08+0000] [ALPM] upgraded editor (2.0-1 -> 2.0-2)
";
        let changes = Changes::from_log(log);
        let entry = |name: &str, from: Option<&str>, version: &str| Installed {
            name: name.to_owned(),
            from: from.map(str::to_owned),
            version: version.to_owned(),
        };
        assert_eq!(
            changes.removed,
            [Removed {
                name: "libold".to_owned(),
                version: "0.9-1".to_owned(),
                because: None,
            }]
        );
        assert_eq!(
            changes.installed,
            [
                entry("archlinux-keyring", Some("20261101-1"), "20261201-1"),
                entry("editor", Some("1.0-1"), "2.0-2"),
                entry("libnew", None, "1.0-1"),
                entry("linux-cachyos", Some("7.3.8-1"), "7.3.6-1"),
            ]
        );
    }

    #[test]
    fn what_failed_stays_in_the_record_until_the_machine_restarts() {
        let night = |started: u64, restart, error: Option<&str>| LastRun {
            outcome: Outcome::Installed,
            restart,
            errors: vec!["a build failed".to_owned()],
            faults: Some(error.map(str::to_owned).into_iter().collect()),
            ..LastRun::refused(started, String::new())
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last-run.json");
        let now = boot_time().unwrap().unsigned_abs() + 10;
        let written = |record: LastRun| -> LastRun {
            record.write(&path).unwrap();
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
        };

        written(night(now, true, Some("no boot image")));
        for later in [1, 2] {
            let kept = written(night(now + later, false, Some("a font cache")));
            assert_eq!(kept.earlier.len(), 1);
            assert_eq!(kept.earlier[0].errors, ["no boot image"]);
        }

        written(night(now + 3, true, Some("mesa: its script failed")));
        let installed = vec![Installed {
            name: "mesa".to_owned(),
            from: Some("1-1".to_owned()),
            version: "1-2".to_owned(),
        }];
        let again = LastRun {
            installed,
            ..night(now + 4, false, None)
        };
        written(again);
        let kept = written(night(now + 5, false, None));
        assert_eq!(kept.earlier.len(), 1, "a newer mesa installed");
        assert_eq!(kept.earlier[0].errors, ["no boot image"]);

        written(night(now + 6, true, None));
        assert_eq!(written(night(now + 7, false, None)).earlier.len(), 1);

        written(night(now - 20, true, Some("no boot image")));
        assert_eq!(written(night(now, false, None)).earlier, []);
    }
}
