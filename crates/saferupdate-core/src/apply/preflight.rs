// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What is checked before anything is downloaded or changed: that the
//! system is not a snapshot started from the boot menu, that the battery
//! will last, and that there is room for the update.

use super::Refusal;
use rustix::fs::{StatVfsMountFlags, statfs, statvfs};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The snapshot this system was started from, if it was started from one,
/// from the subvolume mounted as `/` in `mountinfo`: limine-snapper-sync
/// boots a snapshot from `…/.snapshots/<number>/snapshot`. The kernel's
/// command line says only what was asked for, not what was mounted.
pub(super) fn booted_snapshot(mountinfo: &str) -> Option<u64> {
    let root = mountinfo.lines().rev().find_map(|line| {
        let mut fields = line.split_whitespace().skip(3);
        let subvolume = fields.next()?;
        (fields.next()? == "/").then_some(subvolume)
    })?;
    let (rest, _) = root.trim_end_matches('/').rsplit_once("/snapshot")?;
    let (_, number) = rest.rsplit_once(".snapshots/")?;
    number.parse().ok()
}

/// The charge of the emptiest battery, in percent, when the machine runs on
/// batteries and one is below `minimum`. A battery that powers a device,
/// such as a mouse, does not count.
pub(super) fn low_battery(power_supplies: &Path, minimum: u8) -> Option<u8> {
    let read = |supply: &Path, name: &str| {
        fs::read_to_string(supply.join(name))
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    };
    let supplies: Vec<PathBuf> = fs::read_dir(power_supplies)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    let on_mains = supplies.iter().any(|supply| {
        matches!(read(supply, "type").as_str(), "Mains" | "USB") && read(supply, "online") == "1"
    });
    if on_mains {
        return None;
    }
    supplies
        .iter()
        .filter(|supply| read(supply, "type") == "Battery" && read(supply, "scope") != "Device")
        .filter_map(|supply| read(supply, "capacity").parse::<u8>().ok())
        .min()
        .filter(|&charge| charge < minimum)
}

/// The room an update needs, by where it needs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Room {
    needs: Vec<(PathBuf, u64)>,
    /// The least a btrfs filesystem keeps left to allocate, in bytes.
    unallocated: u64,
}

impl Room {
    /// Room where a btrfs filesystem keeps `unallocated` bytes left to
    /// allocate.
    pub(super) fn new(unallocated: u64) -> Self {
        Self {
            needs: Vec::new(),
            unallocated,
        }
    }

    /// `bytes` more are needed where `path` is.
    pub(super) fn need(&mut self, path: &Path, bytes: u64) {
        self.needs.push((path.to_owned(), bytes));
    }

    /// Refuses when a filesystem has less room than everything needed on
    /// it, or one that needs any is read-only, or is btrfs with too little
    /// left to allocate. Needs on the same filesystem add up.
    pub(super) fn check(&self) -> Result<(), Refusal> {
        let mut by_device: BTreeMap<u64, (PathBuf, u64)> = BTreeMap::new();
        for (path, bytes) in &self.needs {
            let device = existing(path)
                .and_then(|path| fs::metadata(path).ok())
                .map_or(0, |metadata| metadata.dev());
            let entry = by_device.entry(device).or_insert_with(|| (path.clone(), 0));
            entry.1 = entry.1.saturating_add(*bytes);
        }
        for (path, needed) in by_device.into_values() {
            let Some(stats) = existing(&path).and_then(|path| statvfs(path).ok()) else {
                continue;
            };
            if needed > 0 && stats.f_flag.contains(StatVfsMountFlags::RDONLY) {
                return Err(Refusal::ReadOnly { path });
            }
            let free = stats.f_bavail.saturating_mul(stats.f_frsize);
            if free < needed {
                return Err(Refusal::NoRoom { path, needed, free });
            }
            if let Some(unallocated) = btrfs_unallocated(&path) {
                if unallocated < self.unallocated {
                    return Err(Refusal::Unallocated { path, unallocated });
                }
            }
        }
        Ok(())
    }
}

/// The bytes left to allocate on the btrfs filesystem `path` is on, as
/// btrfs-progs counts them. btrfs fails writes once it has nothing left to
/// allocate for its metadata, however much free space it shows. None when
/// it is not btrfs, or btrfs cannot say.
fn btrfs_unallocated(path: &Path) -> Option<u64> {
    const BTRFS_SUPER_MAGIC: i64 = 0x9123_683e;
    let path = existing(path)?;
    // The type of f_type differs from one architecture to another.
    #[allow(clippy::useless_conversion)]
    if i64::from(statfs(path).ok()?.f_type) != BTRFS_SUPER_MAGIC {
        return None;
    }
    let output = Command::new("btrfs")
        .args(["filesystem", "usage", "-b"])
        .arg(path)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| device_unallocated(&String::from_utf8_lossy(&output.stdout)))?
}

/// `Device unallocated` from the output of `btrfs filesystem usage -b`.
fn device_unallocated(usage: &str) -> Option<u64> {
    usage.lines().find_map(|line| {
        line.trim()
            .strip_prefix("Device unallocated:")?
            .trim()
            .parse()
            .ok()
    })
}

/// The nearest of `path` and its parents that exists: a cache directory
/// pacman has not made yet is on its parent's filesystem.
fn existing(path: &Path) -> Option<&Path> {
    path.ancestors().find(|path| path.exists())
}

/// The bytes the boot images of `kernels` take in `boot` now, from a look
/// three levels deep: `vmlinuz-<kernel>`, `initramfs-<kernel>` and
/// `initramfs-<kernel>-fallback`, with or without `.img`, wherever the boot
/// loader keeps them.
pub(super) fn boot_images(boot: &Path, kernels: &[String]) -> u64 {
    let mut bytes = 0;
    let mut dirs = vec![(boot.to_owned(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() && depth < 3 {
                dirs.push((entry.path(), depth + 1));
            } else if metadata.is_file()
                && entry
                    .file_name()
                    .to_str()
                    .and_then(image_kernel)
                    .is_some_and(|kernel| kernels.iter().any(|wanted| wanted == kernel))
            {
                bytes += metadata.len();
            }
        }
    }
    bytes
}

/// The kernel a boot image is for, by its name.
fn image_kernel(file: &str) -> Option<&str> {
    let kernel = file.strip_prefix("vmlinuz-").or_else(|| {
        let image = file.strip_prefix("initramfs-")?;
        Some(image.strip_suffix(".img").unwrap_or(image))
    })?;
    Some(kernel.strip_suffix("-fallback").unwrap_or(kernel))
}

#[cfg(test)]
mod tests {
    use super::{
        Room, boot_images, booted_snapshot, device_unallocated, image_kernel, low_battery,
    };
    use crate::apply::Refusal;
    use std::fs;
    use std::path::Path;

    #[test]
    fn a_snapshot_is_known_by_the_subvolume_mounted_as_root() {
        let mounted = |root: &str| {
            format!(
                "22 1 0:21 / /proc rw - proc proc rw\n\
                 25 1 0:25 {root} / rw,noatime shared:1 - btrfs /dev/nvme0n1p2 rw,subvol={root}\n\
                 26 25 0:25 /@home /home rw shared:2 - btrfs /dev/nvme0n1p2 rw,subvol=/@home\n"
            )
        };
        assert_eq!(
            booted_snapshot(&mounted("/@/.snapshots/42/snapshot")),
            Some(42)
        );
        assert_eq!(booted_snapshot(&mounted("/@")), None);
        assert_eq!(booted_snapshot(&mounted("/@snapshots-old")), None);
        let overmounted = format!(
            "{}27 25 0:30 / / rw - overlay overlay rw\n",
            mounted("/@/.snapshots/7/snapshot")
        );
        assert_eq!(
            booted_snapshot(&overmounted),
            None,
            "the last mount on / is the root"
        );
        assert_eq!(booted_snapshot(""), None);
    }

    #[test]
    fn btrfs_space_left_to_allocate_is_read_from_its_usage() {
        let usage = "Overall:\n    Device size:\t\t 499963174912\n    \
                     Device allocated:\t\t 498888000000\n    \
                     Device unallocated:\t\t 1075174912\n    Device missing:\t\t 0\n";
        assert_eq!(device_unallocated(usage), Some(1_075_174_912));
        assert_eq!(device_unallocated("ERROR: not a btrfs filesystem"), None);
    }

    fn supply(dir: &Path, name: &str, values: &[(&str, &str)]) {
        let supply = dir.join(name);
        fs::create_dir_all(&supply).unwrap();
        for (key, value) in values {
            fs::write(supply.join(key), format!("{value}\n")).unwrap();
        }
    }

    #[test]
    fn a_low_battery_refuses_only_off_mains() {
        let dir = tempfile::tempdir().unwrap();
        supply(
            dir.path(),
            "BAT0",
            &[("type", "Battery"), ("capacity", "35")],
        );
        supply(
            dir.path(),
            "hidpp_battery_0",
            &[("type", "Battery"), ("scope", "Device"), ("capacity", "5")],
        );
        supply(dir.path(), "AC", &[("type", "Mains"), ("online", "0")]);
        assert_eq!(low_battery(dir.path(), 40), Some(35));
        assert_eq!(low_battery(dir.path(), 30), None);

        supply(dir.path(), "AC", &[("type", "Mains"), ("online", "1")]);
        assert_eq!(low_battery(dir.path(), 40), None);
    }

    #[test]
    fn a_machine_with_no_battery_is_not_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(low_battery(dir.path(), 40), None);
        assert_eq!(low_battery(&dir.path().join("none"), 40), None);
    }

    #[test]
    fn needs_on_one_filesystem_add_up() {
        let dir = tempfile::tempdir().unwrap();
        let mut room = Room::default();
        room.need(&dir.path().join("cache/not-made-yet"), 1);
        assert_eq!(room.check(), Ok(()));
        room.need(dir.path(), u64::MAX / 2);
        room.need(dir.path(), u64::MAX / 2);
        assert!(matches!(
            room.check(),
            Err(Refusal::NoRoom { needed, .. }) if needed == u64::MAX
        ));
    }

    #[test]
    fn boot_images_are_counted_for_the_kernels_named() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("0123abcd/linux-cachyos");
        fs::create_dir_all(&entry).unwrap();
        fs::write(entry.join("vmlinuz-linux-cachyos"), [0; 10]).unwrap();
        fs::write(entry.join("initramfs-linux-cachyos"), [0; 99]).unwrap();
        fs::write(dir.path().join("initramfs-linux-cachyos.img"), [0; 20]).unwrap();
        fs::write(
            dir.path().join("initramfs-linux-cachyos-fallback.img"),
            [0; 30],
        )
        .unwrap();
        fs::write(dir.path().join("vmlinuz-linux-cachyos-lts"), [0; 40]).unwrap();

        assert_eq!(boot_images(dir.path(), &["linux-cachyos".to_owned()]), 159);
        assert_eq!(
            image_kernel("vmlinuz-linux-cachyos-lts"),
            Some("linux-cachyos-lts")
        );
        assert_eq!(image_kernel("limine.conf"), None);
    }
}
