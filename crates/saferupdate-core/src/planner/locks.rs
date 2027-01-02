// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a person may install though it waits. What is locked they install one
//! at a time, told what locks it; no automatic update ever does.

use super::{Choice, Needs, PackageManager, Planning, Settled};
use crate::Error;
use crate::plan::{Consequences, HoldReason};
use crate::rules::Locks;
use std::collections::{BTreeMap, BTreeSet};

/// Which updates a person may install, and how.
pub(super) struct Reach<'h> {
    /// Why each waits when nobody picks.
    waits: &'h BTreeMap<String, HoldReason>,
    /// Why each waits when a person picks all they can.
    never: &'h BTreeMap<String, HoldReason>,
    /// The same with what is locked, if anything is.
    unlocked: Option<&'h BTreeMap<String, HoldReason>>,
}

impl<'h> Reach<'h> {
    pub(super) fn new(
        waits: &'h BTreeMap<String, HoldReason>,
        never: &'h BTreeMap<String, HoldReason>,
        unlocked: Option<&'h BTreeMap<String, HoldReason>>,
    ) -> Self {
        Self {
            waits,
            never,
            unlocked,
        }
    }

    pub(super) fn may_be_picked(&self, name: &str) -> bool {
        !self.waits.contains_key(name) || !self.never.contains_key(name)
    }

    pub(super) fn may_be_unlocked(&self, name: &str) -> bool {
        !self.may_be_picked(name) && self.unlocked.is_some_and(|held| !held.contains_key(name))
    }

    /// Leaves of what `name` needs only what can install with it: one that can
    /// be picked needs none that cannot.
    pub(super) fn trim(&self, name: &str, needed: &mut BTreeSet<String>) {
        if self.may_be_picked(name) {
            needed.retain(|needed| self.may_be_picked(needed));
        } else if self.may_be_unlocked(name) {
            needed.retain(|needed| self.may_be_picked(needed) || self.may_be_unlocked(needed));
        }
    }
}

impl<'p, M: PackageManager> Planning<'p, '_, M> {
    pub(super) fn locks(&self, choice: &Choice) -> Locks<'p> {
        match choice {
            Choice::Unlocked | Choice::Everything { locked: true, .. } => Locks::Lifted,
            _ => Locks::Approved(self.local),
        }
    }

    /// Why each update that is locked in `recommended` would still wait, which
    /// its lock hides.
    pub(super) fn once_unlocked(&mut self, recommended: &Settled) -> BTreeMap<String, HoldReason> {
        let waits = recommended.held();
        let unlocked = self.settle(&Choice::Unlocked);
        let held = unlocked.map(|settled| settled.held()).unwrap_or_default();
        held.into_iter()
            .filter(|(name, _)| waits.get(name).is_some_and(HoldReason::is_lock))
            .collect()
    }

    /// What installing each locked update with all it `needs` changes besides,
    /// by its name.
    pub(super) fn consequences(
        &self,
        reach: &Reach<'_>,
        needs: &Needs,
    ) -> BTreeMap<String, Consequences> {
        let Some(unlocked) = &self.unlocked else {
            return BTreeMap::new();
        };
        let mut added = Needs::new();
        self.add_new(unlocked, &unlocked.held(), &mut added);
        let locked = self.versions().map(|(name, _)| name);
        locked
            .filter(|name| reach.may_be_unlocked(name))
            .map(|name| {
                let with = reached(name, |package| needs.get(package));
                let adds = with.iter().flat_map(|package| {
                    let mut new = reached(package, |package| added.get(package));
                    new.remove(package);
                    new
                });
                let removals = unlocked.resolution.removals.values();
                let removes = removals
                    .filter(|removing| !removing.removed_for.is_disjoint(&with))
                    .map(|removing| removing.removal.name.clone());
                let replacing = unlocked.installs.iter();
                let replaced = replacing
                    .filter(|install| with.contains(&install.name))
                    .flat_map(|install| install.replaces.iter().cloned());
                let consequences = Consequences {
                    adds: adds.collect(),
                    removes: removes.chain(replaced).collect(),
                };
                (name.to_owned(), consequences)
            })
            .collect()
    }

    /// Has the package manager's configuration ignore nothing that `choice`
    /// unlocks.
    pub(super) fn unlock(&mut self, choice: &Choice) -> Result<(), Error> {
        let locks = self.locks(choice);
        let unlocked = self
            .versions()
            .filter(|(name, version)| locks.are_lifted(name, version, &HoldReason::Ignored))
            .map(|(name, _)| name.to_owned())
            .collect();
        self.manager.unlock(&unlocked)
    }
}

/// `name`, and all that `next` leads to from it.
fn reached<'n>(
    name: &str,
    next: impl Fn(&str) -> Option<&'n BTreeSet<String>>,
) -> BTreeSet<String> {
    let mut found = BTreeSet::from([name.to_owned()]);
    let mut left = vec![name.to_owned()];
    while let Some(package) = left.pop() {
        for other in next(&package).into_iter().flatten() {
            if found.insert(other.clone()) {
                left.push(other.clone());
            }
        }
    }
    found
}
