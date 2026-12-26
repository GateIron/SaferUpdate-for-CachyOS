// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The snapshots snapper keeps of `/`, which limine-snapper-sync offers in
//! the boot menu: the one to start from when a run cut short cannot be
//! finished. snap-pac takes a pre snapshot as each commit starts, and a
//! post snapshot naming it as the commit ends, so a commit cut short left a
//! pre snapshot that no post snapshot names.

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use std::fmt;
use std::fs;
use std::path::Path;

/// A snapshot of `/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Its number, as the boot menu lists it.
    pub number: u64,
    /// When it was taken, in seconds since the Unix epoch.
    pub taken: i64,
}

impl fmt::Display for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "snapshot {}, of {}", self.number, moment(self.taken))
    }
}

/// A moment, in seconds since the Unix epoch, as a person reads it.
pub(super) fn moment(seconds: i64) -> String {
    Timestamp::from_second(seconds).map_or_else(
        |_| format!("{seconds} seconds since the Unix epoch"),
        |moment| moment.strftime("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

/// What snapper records of one snapshot, in its info.xml.
struct Info {
    number: u64,
    kind: String,
    pre: Option<u64>,
    taken: i64,
}

/// The snapshot of `/` under `root` to start from in place of what a commit
/// started at `started` left: snap-pac's pre snapshot of it, or else the
/// newest from before it. None without snapper's snapshots.
pub(super) fn before(root: &Path, started: i64) -> Option<Snapshot> {
    let infos: Vec<Info> = fs::read_dir(root.join(".snapshots"))
        .ok()?
        .filter_map(|entry| read(&entry.ok()?.path().join("info.xml")))
        .collect();
    let answered = |number: u64| infos.iter().any(|info| info.pre == Some(number));
    let pre_of_it = infos
        .iter()
        .filter(|info| info.kind == "pre" && info.taken >= started && !answered(info.number))
        .min_by_key(|info| info.number);
    let newest_before = || {
        infos
            .iter()
            .filter(|info| info.number > 0 && info.taken < started)
            .max_by_key(|info| info.number)
    };
    pre_of_it.or_else(newest_before).map(|info| Snapshot {
        number: info.number,
        taken: info.taken,
    })
}

/// snapper's record of a snapshot, if it reads as one: its date is in UTC.
fn read(path: &Path) -> Option<Info> {
    let text = fs::read_to_string(path).ok()?;
    let document = roxmltree::Document::parse(&text).ok()?;
    let field = |name: &str| {
        document
            .descendants()
            .find(|node| node.has_tag_name(name))
            .and_then(|node| node.text())
            .map(str::trim)
    };
    let date = field("date")?.parse::<DateTime>().ok()?;
    let taken = TimeZone::UTC.to_timestamp(date).ok()?.as_second();
    Some(Info {
        number: field("num")?.parse().ok()?,
        kind: field("type")?.to_owned(),
        pre: field("pre_num").and_then(|number| number.parse().ok()),
        taken,
    })
}

#[cfg(test)]
mod tests {
    use super::{Snapshot, before};
    use std::fs;
    use std::path::Path;

    /// 2026-12-26 03:00:00 UTC.
    const STARTED: i64 = 1_798_254_000;

    fn snapshot(root: &Path, number: u64, kind: &str, pre: Option<u64>, date: &str) {
        let dir = root.join(".snapshots").join(number.to_string());
        fs::create_dir_all(&dir).unwrap();
        let pre = pre
            .map(|pre| format!("<pre_num>{pre}</pre_num>"))
            .unwrap_or_default();
        fs::write(
            dir.join("info.xml"),
            format!(
                "<?xml version=\"1.0\"?>\n<snapshot>\n  <type>{kind}</type>\n  <num>{number}</num>\n  \
                 {pre}<date>{date}</date>\n  <description>saferupdated</description>\n</snapshot>\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn the_pre_snapshot_no_post_snapshot_names_is_the_commit_s() {
        let root = tempfile::tempdir().unwrap();
        snapshot(root.path(), 40, "pre", None, "2026-12-25 03:00:01");
        snapshot(root.path(), 41, "post", Some(40), "2026-12-25 03:02:00");
        snapshot(root.path(), 42, "pre", None, "2026-12-26 03:00:02");

        assert_eq!(
            before(root.path(), STARTED),
            Some(Snapshot {
                number: 42,
                taken: STARTED + 2
            })
        );
        assert_eq!(
            before(root.path(), STARTED).unwrap().to_string(),
            "snapshot 42, of 2026-12-26 03:00 UTC"
        );
    }

    #[test]
    fn without_one_the_newest_from_before_the_commit_is_named() {
        let root = tempfile::tempdir().unwrap();
        snapshot(root.path(), 40, "pre", None, "2026-12-25 03:00:01");
        snapshot(root.path(), 41, "post", Some(40), "2026-12-25 03:02:00");

        assert_eq!(
            before(root.path(), STARTED).map(|found| found.number),
            Some(41)
        );
    }

    #[test]
    fn without_snapper_none_is_named() {
        let root = tempfile::tempdir().unwrap();

        assert_eq!(before(root.path(), STARTED), None);
    }
}
