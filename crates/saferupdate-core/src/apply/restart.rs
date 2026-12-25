// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether the machine runs older builds than are installed, as the
//! packages show it, whatever any run's record says.

use super::Target;
use crate::Error;
use crate::pacman::{configured_alpm, installs_kernel};
use crate::rules::Rules;
use std::fs;
use std::path::Path;

/// A package installed since the machine started.
struct Changed {
    name: String,
    kernel: bool,
}

impl Target {
    /// Whether the machine must restart to run what is installed: the
    /// package the running kernel came from, or one the rules name as
    /// starting the machine, was installed since it started. Should the
    /// running kernel's modules be gone, a kernel installed since then
    /// replaced it.
    ///
    /// # Errors
    ///
    /// When pacman's configuration or its local database cannot be read.
    pub fn restart_needed(&self, rules: &Rules) -> Result<bool, Error> {
        let config = self.config()?;
        let Some(started) = boot_time() else {
            return Ok(false);
        };
        let alpm = configured_alpm(&config, Path::new(&config.db_path))?;
        let changed: Vec<Changed> = alpm
            .localdb()
            .pkgs()
            .iter()
            .filter(|package| package.install_date().is_some_and(|date| date > started))
            .map(|package| Changed {
                name: package.name().to_owned(),
                kernel: installs_kernel(package),
            })
            .collect();
        Ok(needs_restart(
            &changed,
            running_kernel(Path::new(&config.root_dir)).as_deref(),
            rules.boot_packages(),
        ))
    }
}

fn needs_restart(
    changed: &[Changed],
    running_kernel: Option<&str>,
    boot_packages: &[String],
) -> bool {
    changed.iter().any(|package| {
        boot_packages.contains(&package.name)
            || match running_kernel {
                Some(running) => package.name == running,
                None => package.kernel,
            }
    })
}

/// The package the running kernel came from, while its modules are there.
pub(super) fn running_kernel(root: &Path) -> Option<String> {
    let release = rustix::system::uname().release().to_str().ok()?.to_owned();
    let pkgbase = root.join("usr/lib/modules").join(release).join("pkgbase");
    Some(fs::read_to_string(pkgbase).ok()?.trim().to_owned())
}

/// When the machine started, in seconds since the Unix epoch, as the
/// kernel gives it.
fn boot_time() -> Option<i64> {
    fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(name: &str, kernel: bool) -> Changed {
        Changed {
            name: name.to_owned(),
            kernel,
        }
    }

    const BOOT: &[&str] = &["nvidia-utils"];

    fn needs(changed: &[Changed], running: Option<&str>) -> bool {
        let boot: Vec<String> = BOOT.iter().map(|name| (*name).to_owned()).collect();
        needs_restart(changed, running, &boot)
    }

    #[test]
    fn nothing_installed_since_boot_needs_nothing() {
        assert!(!needs(&[], Some("linux-cachyos")));
        assert!(!needs(&[], None));
    }

    #[test]
    fn the_running_kernel_reinstalled_needs_a_restart() {
        assert!(needs(
            &[changed("linux-cachyos", true)],
            Some("linux-cachyos")
        ));
    }

    #[test]
    fn another_kernel_installed_beside_the_running_one_does_not() {
        assert!(!needs(
            &[changed("linux-cachyos-lts", true)],
            Some("linux-cachyos")
        ));
    }

    #[test]
    fn a_kernel_that_replaced_the_running_one_needs_a_restart() {
        assert!(needs(&[changed("linux-cachyos", true)], None));
    }

    #[test]
    fn a_boot_package_needs_a_restart() {
        assert!(needs(
            &[changed("nvidia-utils", false)],
            Some("linux-cachyos")
        ));
    }

    #[test]
    fn other_packages_do_not() {
        assert!(!needs(&[changed("firefox", false)], Some("linux-cachyos")));
        assert!(!needs(&[changed("firefox", false)], None));
    }

    #[test]
    fn the_boot_time_is_the_kernels() {
        let started = boot_time().expect("the kernel says when it started");
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap();
        assert!(0 < started && started <= now);
    }
}
