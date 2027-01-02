// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What only a person installs, by hand and told what locks it.

use crate::plan::HoldReason;
use crate::planner::Local;

/// Which of what is locked installs.
#[derive(Clone, Copy)]
pub(crate) enum Locks<'p> {
    /// None.
    Kept,
    /// All of it, to find out what could.
    Lifted,
    /// What a person approved, as it was shown to them.
    Approved(&'p Local),
}

impl Locks<'_> {
    /// Whether `package` installs at `version` though `reason` locks it.
    pub(crate) fn are_lifted(self, package: &str, version: &str, reason: &HoldReason) -> bool {
        reason.is_lock()
            && match self {
                Self::Kept => false,
                Self::Lifted => true,
                Self::Approved(local) => local.approves(package, version, reason),
            }
    }
}
