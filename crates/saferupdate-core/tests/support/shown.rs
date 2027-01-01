// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the window sends of what it shows.

// The replay picks only.
#![allow(dead_code)]

use saferupdate_core::plan::{Plan, Status};
use saferupdate_core::planner::{ChosenRemoval, Pick};
use std::iter;

/// What a person who was shown `plan` picks of it: `name` at `version`, with
/// every reason they were given for it to wait.
pub fn pick_from(plan: &Plan, name: &str, version: &str) -> Pick {
    let packages = plan.packages().iter();
    let packages = packages.map(|e| (&e.package.name, &e.package.version, &e.status, &e.picking));
    let foreign = plan.foreign().iter();
    let foreign = foreign.map(|e| (&e.update.name, &e.update.version, &e.status, &e.picking));
    let offered = packages
        .chain(foreign)
        .filter_map(|(offered, at, status, picking)| match status {
            Status::Hold { reason } if offered == name && at == version => {
                Some(iter::once(reason).chain(&picking.also))
            }
            _ => None,
        })
        .flatten();
    let older = plan.upcoming().iter().flat_map(|group| &group.builds);
    let older = older
        .filter(|entry| entry.build.name == name && entry.build.version == version)
        .map(|entry| &entry.reason);
    Pick {
        name: name.to_owned(),
        version: version.to_owned(),
        reasons: offered.chain(older).cloned().collect(),
        provider: None,
    }
}

/// The choice to remove `name`, as `plan` offers it.
pub fn chosen_from(plan: &Plan, name: &str) -> ChosenRemoval {
    let (conflict, _) = plan
        .offered_choice(|_, choice| choice.removes == name)
        .expect("removing it is offered");
    ChosenRemoval {
        removes: name.to_owned(),
        conflict: conflict.clone(),
    }
}
