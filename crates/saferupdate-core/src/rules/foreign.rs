// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Updates to packages no repository offers, judged on what waits once the
//! upgrade is settled.

use super::graph::Graph;
use crate::plan::{ForeignBuild, ForeignEntry, ForeignUpdate, HoldReason, Status};
use alpm::Depend;
use std::collections::BTreeMap;

/// Whether each foreign update installs, given what waits. One built here
/// waits only when building it needs the new build of one that waits; one
/// built elsewhere waits when it is built on one that waits.
pub(crate) fn foreign(
    graph: &Graph<'_>,
    holds: &BTreeMap<String, HoldReason>,
    updates: Vec<ForeignUpdate>,
) -> Vec<ForeignEntry> {
    let held: Vec<_> = graph
        .nodes()
        .filter(|node| holds.contains_key(node.name()))
        .collect();
    updates
        .into_iter()
        .map(|update| {
            let reason = match &update.build {
                ForeignBuild::Here { needs } => needs.iter().find_map(|need| {
                    let dependency = Depend::new(need.as_str());
                    held.iter()
                        .find(|node| graph.needs_new_build(node, &dependency, holds))
                        .map(|node| HoldReason::BuildNeedsHeld {
                            waits_for: node.name().to_owned(),
                            dependency: need.clone(),
                        })
                }),
                ForeignBuild::Prebuilt { depends } => depends.iter().find_map(|depend| {
                    let dependency = Depend::new(depend.as_str());
                    held.iter()
                        .find(|node| graph.ties(node, &dependency, holds))
                        .map(|node| HoldReason::DependsOnHeld {
                            waits_for: node.name().to_owned(),
                            dependency: depend.clone(),
                        })
                }),
            };
            ForeignEntry {
                update,
                status: reason.map_or(Status::Install, |reason| Status::Hold { reason }),
            }
        })
        .collect()
}
