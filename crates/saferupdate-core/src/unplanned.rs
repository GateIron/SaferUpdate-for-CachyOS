// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! On how many days no plan could be made since the last one that could.

use crate::atomic;
use crate::failed_build::is_another_day;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Unplanned {
    /// When it was last counted, in seconds since the Unix epoch.
    at: i64,
    days: u32,
}

/// Counts a failure to plan `at`, in seconds since the Unix epoch, in the file
/// at `path`, and returns on how many days there was one. Several in a day
/// count once.
///
/// # Errors
///
/// When the count cannot be written.
pub fn count(path: &Path, at: i64) -> io::Result<u32> {
    let kept = std::fs::read(path).ok();
    let kept = kept.and_then(|json| serde_json::from_slice::<Unplanned>(&json).ok());
    let counted = match kept {
        // A clock put back since would otherwise stop the count.
        Some(kept) if kept.at <= at && !is_another_day(kept.at, at) => return Ok(kept.days),
        kept => Unplanned {
            at,
            days: kept.map_or(0, |kept| kept.days).saturating_add(1),
        },
    };
    let json = serde_json::to_vec(&counted).map_err(io::Error::other)?;
    atomic::write(path, &json, 0o644)?;
    Ok(counted.days)
}

/// Starts the count at `path` afresh, as a plan could be made.
///
/// # Errors
///
/// When the file cannot be deleted.
pub fn clear(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::{clear, count};

    #[test]
    fn failures_count_once_a_day_until_a_plan_is_made() {
        const HOUR: i64 = 3_600;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unplanned.json");
        let counted = [0, 1, 24, 25, 240].map(|hour| count(&path, hour * HOUR).unwrap());
        assert_eq!(counted, [1, 1, 2, 2, 3]);

        clear(&path).unwrap();
        clear(&path).unwrap();
        assert_eq!(count(&path, 241 * HOUR).unwrap(), 1);
    }
}
