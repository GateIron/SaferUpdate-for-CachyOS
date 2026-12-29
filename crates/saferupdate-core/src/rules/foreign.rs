// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Updates to packages no repository offers, judged on what waits once the
//! upgrade is settled.

use super::graph::{Graph, Keeps, Ties};
use crate::plan::{Built, ForeignEntry, ForeignUpdate, HoldReason, Origin, Picking, Status};
use crate::sources::NewsItem;
use alpm::{Dep, Depend};
use alpm_utils::depends::satisfies_dep;
use std::collections::BTreeMap;

/// Whether each foreign update installs, given what waits: `holds` names
/// repository packages, and foreign updates that wait already. Each waits
/// with what it needs that waits, as [`needs`] says it is tied to it. An
/// unread item of `news` holds them all. By `ties`, one built elsewhere
/// may need only what its dependency says.
pub(crate) fn foreign(
    graph: &Graph<'_>,
    holds: &BTreeMap<String, HoldReason>,
    updates: Vec<ForeignUpdate>,
    news: &[NewsItem],
    ties: Ties,
) -> Vec<ForeignEntry> {
    let held: Vec<_> = graph
        .nodes()
        .filter(|node| holds.contains_key(node.name()))
        .collect();
    let mut entries: Vec<ForeignEntry> = updates
        .into_iter()
        .map(|update| {
            let reason = news
                .first()
                .map(|item| HoldReason::UnreadNews {
                    title: item.title.clone(),
                    link: item.link.clone(),
                })
                .or_else(|| holds.get(&update.name).cloned())
                .or_else(|| {
                    needs(&update, ties).find_map(|(need, tie)| {
                        let dependency = Depend::new(need.as_str());
                        let node = held.iter().find(|node| match tie {
                            Tie::Built => graph.ties(node, &dependency, holds, &Keeps::new()),
                            Tie::Needs | Tie::Builds => {
                                graph.needs_new_build(node, &dependency, holds, &Keeps::new())
                            }
                        })?;
                        Some(tie.reason(node.name(), need))
                    })
                });
            ForeignEntry {
                update,
                status: reason.map_or(Status::Install, |reason| Status::Hold { reason }),
                picking: Picking::default(),
            }
        })
        .collect();
    while let Some((index, reason)) = waits_on_foreign(&entries, ties) {
        entries[index].status = Status::Hold { reason };
    }
    entries
}

/// The updates `update` was built on elsewhere, among `updates` and those
/// `graph` offers, but for those that wait in `holds`.
pub(super) fn built_on<'u>(
    graph: &Graph<'u>,
    update: &'u ForeignUpdate,
    updates: &'u [ForeignUpdate],
    holds: &BTreeMap<String, HoldReason>,
) -> Vec<&'u str> {
    needs(update, Ties::BuiltOn)
        .filter(|(_, tie)| *tie == Tie::Built)
        .flat_map(|(need, _)| {
            let dependency = Depend::new(need.as_str());
            let mut names: Vec<&str> = graph.built_on(&dependency, holds).collect();
            let foreign = updates.iter().filter(|other| {
                other.goes_by(dependency.name()) && !holds.contains_key(&other.name)
            });
            names.extend(foreign.map(|other| other.name.as_str()));
            names
        })
        .collect()
}

/// How an update is tied to something it needs that waits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tie {
    /// It was built elsewhere, against whatever build that was, so it needs
    /// the new one.
    Built,
    /// It needs only what its dependency says.
    Needs,
    /// Building it here needs only what its dependency says, as it is built
    /// against the build installed.
    Builds,
}

impl Tie {
    /// Why an update with `need` waits for `waits_for`.
    fn reason(self, waits_for: &str, need: &str) -> HoldReason {
        let waits_for = waits_for.to_owned();
        let dependency = need.to_owned();
        match self {
            Self::Built | Self::Needs => HoldReason::DependsOnHeld {
                waits_for,
                dependency,
            },
            Self::Builds => HoldReason::BuildNeedsHeld {
                waits_for,
                dependency,
            },
        }
    }
}

/// What installing `update` needs, building it here included, each with how
/// it is tied to it. GateIron's own releases are read before they install,
/// and what they need besides is learned then.
fn needs(update: &ForeignUpdate, ties: Ties) -> impl Iterator<Item = (&String, Tie)> {
    let depends = match (update.built, update.origin) {
        (Built::Here, _) => Tie::Builds,
        (Built::Prebuilt, Origin::GateIron) => Tie::Needs,
        (Built::Prebuilt, Origin::Aur) if ties == Ties::Needing => Tie::Needs,
        (Built::Prebuilt, Origin::Aur) => Tie::Built,
    };
    let make_depends = update.make_depends.iter().map(|need| (need, Tie::Builds));
    let depends = update.depends.iter().map(move |need| (need, depends));
    depends.chain(make_depends)
}

/// A foreign update that installs and waits with another that waits, with
/// the reason: one built against that one's new build waits with it, any
/// other when its build installed, if there is one, does not do.
fn waits_on_foreign(entries: &[ForeignEntry], ties: Ties) -> Option<(usize, HoldReason)> {
    let waiting: Vec<&ForeignUpdate> = entries
        .iter()
        .filter(|entry| entry.status != Status::Install)
        .map(|entry| &entry.update)
        .collect();
    entries.iter().enumerate().find_map(|(index, entry)| {
        if entry.status != Status::Install {
            return None;
        }
        needs(&entry.update, ties).find_map(|(need, tie)| {
            let dependency = Depend::new(need.as_str());
            let dependency: &Dep = &dependency;
            let held = waiting.iter().find(|held| {
                let installed_fits = held.installed().is_some_and(|installed| {
                    satisfies_dep(dependency, &held.name, alpm::Version::new(installed))
                });
                held.goes_by(dependency.name()) && (tie == Tie::Built || !installed_fits)
            })?;
            Some((index, tie.reason(&held.name, need)))
        })
    })
}
