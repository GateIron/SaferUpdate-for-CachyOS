// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether the machine runs older builds than are installed, told by when each
//! package was installed, and for the system's services by what they run from.

use super::Target;
use crate::Error;
use crate::pacman::{configured_alpm, installs_kernel};
use crate::rules::Rules;
use pacmanconf::Config;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process;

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
        Ok(needs_restart(
            &changed_since_boot(&config)?,
            running_kernel(Path::new(&config.root_dir)).as_deref(),
            rules.boot_packages(),
        ))
    }

    /// Whether a restart starts a build of the package `kernel` installed
    /// since the machine started.
    pub(super) fn restarts_into(&self, kernel: &str) -> Result<bool, Error> {
        let config = self.config()?;
        let mut changed = changed_since_boot(&config)?;
        changed.retain(|package| package.name == kernel);
        let running = running_kernel(Path::new(&config.root_dir));
        Ok(needs_restart(&changed, running.as_deref(), &[]))
    }
}

fn changed_since_boot(config: &Config) -> Result<Vec<Changed>, Error> {
    let Some(started) = boot_time() else {
        return Ok(Vec::new());
    };
    let alpm = configured_alpm(config, Path::new(&config.db_path))?;
    Ok(alpm
        .localdb()
        .pkgs()
        .iter()
        .filter(|package| package.install_date().is_some_and(|date| date > started))
        .map(|package| Changed {
            name: package.name().to_owned(),
            kernel: installs_kernel(package),
        })
        .collect())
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

/// Whether a service of the system runs from a program or a library replaced
/// since it started. This service, which ends by itself, does not count.
#[must_use]
pub fn services_outdated() -> bool {
    services_outdated_in(Path::new("/proc"), process::id())
}

fn services_outdated_in(proc: &Path, this: u32) -> bool {
    let Ok(processes) = fs::read_dir(proc) else {
        return false;
    };
    processes
        .flatten()
        .filter(|process| {
            let name = process.file_name();
            name.to_str()
                .and_then(|name| name.parse::<u32>().ok())
                .is_some_and(|pid| pid != this)
        })
        .any(|process| {
            let process = process.path();
            is_service(&process) && runs_replaced_files(&process) && shares_usr(&process, proc)
        })
}

/// Of the system, not of a person's session: whose programs run is for the
/// window of each to say.
fn is_service(process: &Path) -> bool {
    fs::read_to_string(process.join("cgroup")).is_ok_and(|groups| {
        groups
            .lines()
            .filter_map(|line| line.strip_prefix("0::"))
            .any(|group| {
                group == "/init.scope"
                    || group.starts_with("/system.slice/") && group.contains(".service")
            })
    })
}

/// Whether the code a process runs was replaced since it was loaded. The
/// window asks the same of its person's processes in tray/outdated.cpp, which
/// cannot call this and has no need of root: a change to one is made to both.
fn runs_replaced_files(process: &Path) -> bool {
    // Fonts, caches and the like are mapped too, but not to be run. The
    // program itself is among what is.
    fs::read(process.join("maps")).is_ok_and(|maps| {
        String::from_utf8_lossy(&maps).lines().any(|line| {
            line.strip_suffix(" (deleted)").is_some_and(|line| {
                let runs = line
                    .split(' ')
                    .nth(1)
                    .is_some_and(|permissions| permissions.contains('x'));
                let path = line.find('/').map_or("", |start| &line[start..]);
                runs && is_installed(path)
            })
        })
    })
}

/// Whether `path` is where packages install programs.
fn is_installed(path: &str) -> bool {
    path.starts_with("/usr/") && !path.starts_with("/usr/local/") || path.starts_with("/opt/")
}

/// Whether a process has the machine's own `/usr`, not a container's.
fn shares_usr(process: &Path, proc: &Path) -> bool {
    let usr = |process: &Path| {
        let usr = fs::metadata(process.join("root/usr")).ok()?;
        Some((usr.dev(), usr.ino()))
    };
    let theirs = usr(process);
    theirs.is_some() && theirs == usr(&proc.join("self"))
}

/// In seconds since the Unix epoch.
pub(crate) fn boot_time() -> Option<i64> {
    fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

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
    fn a_service_on_replaced_code_is_outdated() {
        const SERVICE: &str = "/system.slice/sshd.service";
        const CODE: &str = "7f00-7f01 r-xp 00001000 00:1b 42    ";
        const DATA: &str = "7f00-7f01 r--p 00001000 00:1b 42    ";
        for (outdated, group, permissions, file) in [
            (true, SERVICE, CODE, "/usr/lib/libcrypto.so.3 (deleted)"),
            (true, "/init.scope", CODE, "/usr/lib/libc.so.6 (deleted)"),
            (false, SERVICE, CODE, "/usr/lib/libcrypto.so.3"),
            (false, SERVICE, DATA, "/usr/lib/locale/C.utf8 (deleted)"),
            (false, SERVICE, CODE, "/memfd:jit (deleted)"),
            (false, SERVICE, CODE, "/usr/local/lib/own.so (deleted)"),
            (
                false,
                "/user.slice/user-1000.slice/user@1000.service/app.slice/app-kate@1.service",
                CODE,
                "/usr/bin/kate (deleted)",
            ),
            (
                false,
                "/system.slice/docker-1f.scope",
                CODE,
                "/usr/bin/redis-server (deleted)",
            ),
        ] {
            let proc = tempfile::tempdir().unwrap();
            for process in ["self", "7"] {
                fs::create_dir(proc.path().join(process)).unwrap();
                symlink("/", proc.path().join(process).join("root")).unwrap();
            }
            let process = proc.path().join("7");
            fs::write(process.join("cgroup"), format!("0::{group}\n")).unwrap();
            fs::write(process.join("maps"), format!("{permissions}{file}\n")).unwrap();

            assert_eq!(
                services_outdated_in(proc.path(), 1),
                outdated,
                "{group} {file}"
            );
            assert!(!services_outdated_in(proc.path(), 7), "itself");
        }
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
