// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Updates to packages no repository offers, judged on what waits once the
//! upgrade is settled.

use super::graph::{Graph, Keeps};
use crate::plan::{Built, ForeignEntry, ForeignUpdate, HoldReason, Status};
use crate::sources::NewsItem;
use alpm::{Dep, Depend};
use alpm_utils::depends::satisfies_dep;
use std::collections::BTreeMap;

/// Whether each foreign update installs, given what waits: `holds` names
/// repository packages, and foreign updates that wait already. One built
/// here waits when building it needs the new build of one that waits; one
/// built elsewhere waits when it is built on one that waits. An unread
/// item of `news` holds them all.
pub(crate) fn foreign(
    graph: &Graph<'_>,
    holds: &BTreeMap<String, HoldReason>,
    updates: Vec<ForeignUpdate>,
    news: &[NewsItem],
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
                    needs(&update).find_map(|(need, ties)| {
                        let dependency = Depend::new(need.as_str());
                        held.iter().find_map(|node| {
                            let waits_for = node.name().to_owned();
                            let dependency_ = need.clone();
                            if ties {
                                graph
                                    .ties(node, &dependency, holds, &Keeps::new())
                                    .then_some(HoldReason::DependsOnHeld {
                                        waits_for,
                                        dependency: dependency_,
                                    })
                            } else {
                                graph.needs_new_build(node, &dependency, holds).then_some(
                                    HoldReason::BuildNeedsHeld {
                                        waits_for,
                                        dependency: dependency_,
                                    },
                                )
                            }
                        })
                    })
                });
            ForeignEntry {
                update,
                status: reason.map_or(Status::Install, |reason| Status::Hold { reason }),
            }
        })
        .collect();
    while let Some((index, reason)) = waits_on_foreign(&entries) {
        entries[index].status = Status::Hold { reason };
    }
    entries
}

/// What building `update` needs, each with whether what is built is tied to
/// it: a build made elsewhere is tied to what it depends on, being built
/// against whatever build that was, while one built here is built against
/// the build installed, and so needs only what that build is.
fn needs(update: &ForeignUpdate) -> impl Iterator<Item = (&String, bool)> {
    let prebuilt = update.built == Built::Prebuilt;
    let depends = update.depends.iter().map(move |depend| (depend, prebuilt));
    depends.chain(update.make_depends.iter().map(|need| (need, false)))
}

/// A foreign update that installs and waits with another that waits, with
/// the reason: one built elsewhere waits with any it depends on, one built
/// here with one whose build installed, if there is one, does not do.
fn waits_on_foreign(entries: &[ForeignEntry]) -> Option<(usize, HoldReason)> {
    let waiting: Vec<&ForeignUpdate> = entries
        .iter()
        .filter(|entry| entry.status != Status::Install)
        .map(|entry| &entry.update)
        .collect();
    entries.iter().enumerate().find_map(|(index, entry)| {
        if entry.status != Status::Install {
            return None;
        }
        needs(&entry.update).find_map(|(need, ties)| {
            let here = !ties;
            let dependency = Depend::new(need.as_str());
            let dependency: &Dep = &dependency;
            let waits_for = waiting.iter().find(|held| {
                let installed_fits = held.installed().is_some_and(|installed| {
                    satisfies_dep(dependency, &held.name, alpm::Version::new(installed))
                });
                held.goes_by(dependency.name()) && !(here && installed_fits)
            })?;
            let reason = if here {
                HoldReason::BuildNeedsHeld {
                    waits_for: waits_for.name.clone(),
                    dependency: need.clone(),
                }
            } else {
                HoldReason::DependsOnHeld {
                    waits_for: waits_for.name.clone(),
                    dependency: need.clone(),
                }
            };
            Some((index, reason))
        })
    })
}
