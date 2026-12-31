// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The machine's hardware, as the kernel lists it in sysfs.

use crate::firmware;
use crate::sources::{Hardware, PciDevice};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// The hardware under a root: `/` for this machine, a recorded tree in
/// tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sysfs {
    root: PathBuf,
    /// Whether a driver may load one of some files, for those asked about:
    /// all the modules are read to tell.
    loads: BTreeMap<Vec<String>, bool>,
}

impl Sysfs {
    /// The hardware the files under `root` describe.
    #[must_use]
    pub fn under(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            loads: BTreeMap::new(),
        }
    }

    fn under_root(&self, path: &Path) -> PathBuf {
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }
}

impl Default for Sysfs {
    /// This machine.
    fn default() -> Self {
        Self::under(Path::new("/"))
    }
}

impl Hardware for Sysfs {
    fn pci_devices(&mut self) -> Vec<PciDevice> {
        let Ok(entries) = fs::read_dir(self.under_root(Path::new("/sys/bus/pci/devices"))) else {
            return Vec::new();
        };
        let mut devices: Vec<PciDevice> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let read = |name: &str| hex(&fs::read_to_string(entry.path().join(name)).ok()?);
                Some(PciDevice {
                    vendor: u16::try_from(read("vendor")?).ok()?,
                    device: u16::try_from(read("device")?).ok()?,
                    class: read("class")?,
                })
            })
            .collect();
        devices.sort_by_key(|device| (device.vendor, device.device));
        devices
    }

    fn device_list(&mut self, path: &Path) -> Option<BTreeSet<u16>> {
        let text = fs::read_to_string(self.under_root(path)).ok()?;
        Some(
            text.split_whitespace()
                .filter_map(|id| u16::from_str_radix(id, 16).ok())
                .collect(),
        )
    }

    fn may_load(&mut self, files: &[String]) -> bool {
        if let Some(&may_load) = self.loads.get(files) {
            return may_load;
        }
        let may_load = firmware::may_load(&self.root, files).unwrap_or(true);
        self.loads.insert(files.to_vec(), may_load);
        may_load
    }
}

/// A number as sysfs writes it, `0x10de`.
fn hex(text: &str) -> Option<u32> {
    u32::from_str_radix(text.trim().strip_prefix("0x")?, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::Sysfs;
    use crate::sources::{Hardware, PciDevice};
    use std::fs;
    use std::path::Path;

    #[test]
    fn devices_and_lists_are_read_as_the_kernel_and_chwd_write_them() {
        let root = tempfile::tempdir().unwrap();
        let device = |slot: &str, vendor: &str, device: &str, class: &str| {
            let dir = root.path().join("sys/bus/pci/devices").join(slot);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("vendor"), format!("{vendor}\n")).unwrap();
            fs::write(dir.join("device"), format!("{device}\n")).unwrap();
            fs::write(dir.join("class"), format!("{class}\n")).unwrap();
        };
        device("0000:00:02.0", "0x8086", "0x7dd5", "0x030000");
        device("0000:01:00.0", "0x10de", "0x1b80", "0x030200");
        device("0000:00:1f.3", "0x8086", "0x7e28", "0x040380");
        let ids = root.path().join("var/lib/chwd/ids");
        fs::create_dir_all(&ids).unwrap();
        fs::write(ids.join("nvidia-580.ids"), "1b00 1b02\n1b80 zzzz\n").unwrap();
        let mut sysfs = Sysfs::under(root.path());

        let devices = sysfs.pci_devices();

        assert_eq!(devices.len(), 3);
        let displays: Vec<&PciDevice> = devices.iter().filter(|d| d.is_display()).collect();
        assert_eq!(displays.len(), 2);
        assert!(
            displays
                .iter()
                .any(|d| d.vendor == 0x10de && d.device == 0x1b80)
        );
        assert_eq!(
            sysfs
                .device_list(Path::new("/var/lib/chwd/ids/nvidia-580.ids"))
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            [0x1b00, 0x1b02, 0x1b80]
        );
        assert_eq!(sysfs.device_list(Path::new("/nowhere.ids")), None);
    }
}
