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

/// `seconds` since the Unix epoch, as a person reads it.
pub(super) fn moment(seconds: i64) -> String {
    Timestamp::from_second(seconds).map_or_else(
        |_| format!("{seconds} seconds since the Unix epoch"),
        |moment| moment.strftime("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

/// From a snapshot's info.xml.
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

/// Whether the boot menu of the system under `root` offers the snapshot that
/// snap-pac, if it `is_installed`, takes of `/` as an update starts. What could
/// not be sure of that says no.
pub(super) fn are_offered(root: &Path, is_installed: impl Fn(&str) -> bool) -> bool {
    let text = |path: &str| fs::read_to_string(root.join(path)).unwrap_or_default();
    let hook = root.join("etc/pacman.d/hooks/05-snap-pac-pre.hook");
    is_installed("snap-pac")
        && hook.symlink_metadata().is_err()
        && takes(&text("etc/snap-pac.ini"))
        && root.join("etc/snapper/configs/root").is_file()
        && knows_root(&text("etc/conf.d/snapper"))
        && ["limine-snapper-sync.service", "grub-btrfsd.service"]
            .iter()
            .any(|unit| runs(root, unit))
}

/// Whether the system under `root` starts `unit`, which a package has.
fn runs(root: &Path, unit: &str) -> bool {
    let etc = root.join("etc/systemd/system");
    etc.join("multi-user.target.wants").join(unit).is_symlink()
        && root.join("usr/lib/systemd/system").join(unit).is_file()
        // A mask, or another unit in its place.
        && etc.join(unit).symlink_metadata().is_err()
}

/// Whether snapper's `settings`, its /etc/conf.d/snapper, list the
/// configuration of `/`.
fn knows_root(settings: &str) -> bool {
    let mut lines = settings.lines();
    let listed = lines.find_map(|line| line.strip_prefix("SNAPPER_CONFIGS="));
    listed.is_some_and(|names| {
        names
            .trim_matches('"')
            .split(' ')
            .any(|name| name == "root")
    })
}

/// Whether snap-pac takes snapshots of `/` by `settings`, its snap-pac.ini, as
/// Python's configparser reads it: it does unless told otherwise.
fn takes(settings: &str) -> bool {
    let mut section = "";
    settings.lines().map(str::trim).all(|line| {
        if line.starts_with('[') {
            section = line;
        }
        let Some((key, value)) = line.split_once(['=', ':']) else {
            return true;
        };
        let is_it = section.starts_with("[root]") && key.trim().eq_ignore_ascii_case("snapshot");
        let value = value.trim().to_lowercase();
        !is_it || matches!(value.as_str(), "true" | "yes" | "on" | "1")
    })
}

/// snapper writes the date in UTC.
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
    use super::{Snapshot, are_offered, before};
    use std::fs;
    use std::os::unix::fs::symlink;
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
    #[test]
    fn they_are_offered_when_taken_and_listed() {
        let root = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let offered = || are_offered(root.path(), |package| package == "snap-pac");
        write("etc/snapper/configs/root", "");
        write(
            "etc/conf.d/snapper",
            "# Names\nSNAPPER_CONFIGS=\"home root\"\n",
        );
        let etc = root.path().join("etc/systemd/system");
        let unit = "limine-snapper-sync.service";
        fs::create_dir_all(etc.join("multi-user.target.wants")).unwrap();
        symlink("/unit", etc.join("multi-user.target.wants").join(unit)).unwrap();
        assert!(!offered(), "its package is gone");
        write("usr/lib/systemd/system/limine-snapper-sync.service", "");
        assert!(offered());
        assert!(!are_offered(root.path(), |_| false));

        symlink("/dev/null", etc.join(unit)).unwrap();
        assert!(!offered(), "masked");
        fs::remove_file(etc.join(unit)).unwrap();

        write("etc/conf.d/snapper", "SNAPPER_CONFIGS=\"home\"\n");
        assert!(!offered());
        write("etc/conf.d/snapper", "SNAPPER_CONFIGS=\"root\"\n");

        write("etc/snap-pac.ini", "[home]\nsnapshot = False\n");
        assert!(offered());
        for off in ["snapshot = False", "snapshot: no", "Snapshot=0"] {
            write("etc/snap-pac.ini", &format!("[root]\n# no\n{off}\n"));
            assert!(!offered(), "{off}");
        }
        fs::remove_file(root.path().join("etc/snap-pac.ini")).unwrap();

        write("etc/pacman.d/hooks/05-snap-pac-pre.hook", "");
        assert!(!offered());
    }
}
