// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The system as it will be once a set of updates installs, for what is built
//! here for them to be built in before they do: their files, in a folder apart,
//! which a build's sandbox shows over the system's own.

use super::handle::Handle;
use super::links;
use crate::modules::{Kernels, served};
use crate::pacman::{installed_kernels, kernel_release};
use rustix::fs::{CWD, FileType, Mode, makedev, mknodat};
use std::collections::BTreeSet;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BSDTAR: &str = "/usr/bin/bsdtar";
const MODPROBE: &str = "/usr/bin/modprobe";
const MODULES: &str = "usr/lib/modules";
const SOURCES: &str = "usr/src";
/// The folders of the system that systemd shows others over.
const SYSTEM: [&str; 2] = ["usr", "opt"];
/// Where systemd looks for what system an extension is for, which each has
/// to have, in a file named after the extension's folder.
const RELEASES: &str = "usr/lib/extension-release.d";

pub(super) struct Tree {
    /// The folder with the files.
    dir: PathBuf,
    /// Whether builds see all of the files, or only those of kernels.
    is_system: bool,
    /// The kernels to install.
    new: Kernels,
    /// The kernels installed that those replace.
    replaced: Kernels,
    /// The other releases installed, which stay.
    others: BTreeSet<String>,
}

impl Tree {
    /// Makes `dir` the tree of the system under `root` once `packages` install
    /// and those named in `goes` are removed.
    /// One of kernels alone, which is not `is_system`, has only what modules are
    /// built with, as showing more takes overlayfs.
    pub(super) fn unpack(
        handle: &Handle,
        root: &Path,
        dir: &Path,
        packages: &[links::Installing],
        goes: &[&String],
        is_system: bool,
    ) -> io::Result<Self> {
        remove_if_there(dir)?;
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
        let mut tree = Self {
            dir: dir.to_owned(),
            is_system,
            new: Kernels::new(),
            replaced: installed_kernels(handle.alpm().localdb()),
            others: BTreeSet::new(),
        };
        for links::Installing { name, path, .. } in packages {
            let files = tree.add(handle, path)?;
            let releases = files.iter().filter_map(|file| kernel_release(file));
            tree.new
                .extend(releases.map(|release| (release.to_owned(), name.clone())));
        }
        let installs = |kernel: &str| packages.iter().any(|package| package.name == kernel);
        tree.replaced.retain(|_, kernel| installs(kernel));
        if is_system {
            let replaced = packages.iter().map(|package| &package.name);
            for package in replaced.chain(goes.iter().copied()) {
                tree.hide(&handle.installed_files(package))?;
            }
            let name = dir.file_name().unwrap_or_default().to_string_lossy();
            fs::create_dir_all(dir.join(RELEASES))?;
            let release = dir.join(RELEASES).join(format!("extension-release.{name}"));
            fs::write(release, "ID=_any\n")?;
        }
        if !tree.new.is_empty() {
            tree.keep_other_kernels(root)?;
        }
        Ok(tree)
    }

    /// Adds the files of the package at `path`, and gives the names of all it
    /// has.
    pub(super) fn add(&self, handle: &Handle, path: &Path) -> io::Result<Vec<String>> {
        let files = handle
            .files_in(path)
            .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
        let shown = if self.is_system {
            SYSTEM
        } else {
            [MODULES, SOURCES]
        };
        // bsdtar fails for a folder the package does not have.
        let has = |folder: &&str| files.iter().any(|file| Path::new(file).starts_with(folder));
        let folders: Vec<&str> = shown.into_iter().filter(has).collect();
        if folders.is_empty() {
            return Ok(files);
        }
        let status = Command::new(BSDTAR)
            .args(["-x", "-p", "-f"])
            .arg(path)
            .arg("-C")
            .arg(&self.dir)
            .args(folders)
            .stdin(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "bsdtar ended with {status} on {}",
                path.display()
            )));
        }
        Ok(files)
    }

    /// Hides the `installed` files of a build that is replaced, but for those
    /// the tree has: a program would be built with a library that is gone once
    /// it installs.
    fn hide(&self, installed: &[String]) -> io::Result<()> {
        let goes = |file: &&String| {
            let path = Path::new(file);
            !file.ends_with('/')
                && SYSTEM.iter().any(|folder| path.starts_with(folder))
                && !path.starts_with(MODULES)
        };
        for file in installed.iter().filter(goes) {
            let path = self.dir.join(file);
            if fs::symlink_metadata(&path).is_ok() {
                continue;
            }
            if let Some(folder) = path.parent() {
                fs::create_dir_all(folder)?;
            }
            // What overlayfs takes for a file that is not there.
            mknodat(
                CWD,
                &path,
                FileType::CharacterDevice,
                Mode::empty(),
                makedev(0, 0),
            )?;
        }
        Ok(())
    }

    /// Makes a place for each other kernel under `root`, and for the links
    /// beside the kernels' sources, such as `/usr/src/linux-lts`, which lead to
    /// their headers.
    fn keep_other_kernels(&mut self, root: &Path) -> io::Result<()> {
        let modules = self.dir.join(MODULES);
        let sources = self.dir.join(SOURCES);
        fs::create_dir_all(&modules)?;
        fs::create_dir_all(&sources)?;
        self.others = releases(&root.join(MODULES))?;
        self.others.retain(|release| {
            !self.new.contains_key(release) && !self.replaced.contains_key(release)
        });
        for release in &self.others {
            fs::create_dir(modules.join(release))?;
        }
        for entry in fs::read_dir(root.join(SOURCES)).into_iter().flatten() {
            let entry = entry?;
            let link = sources.join(entry.file_name());
            if entry.file_type()?.is_symlink() && fs::symlink_metadata(&link).is_err() {
                symlink(fs::read_link(entry.path())?, link)?;
            }
        }
        Ok(())
    }

    /// What shows the files in their places to a build under systemd, as its
    /// properties.
    pub(super) fn mounts(&self) -> Vec<String> {
        let mut mounts = Vec::new();
        if self.is_system {
            mounts.push(format!("ExtensionDirectories={}", self.dir.display()));
        }
        // In place of the system's, which has the kernels these replace.
        if !self.new.is_empty() {
            mounts.extend([MODULES, SOURCES].map(|folder| {
                format!(
                    "BindReadOnlyPaths={}:/{folder}",
                    self.dir.join(folder).display()
                )
            }));
            let others = self.others.iter();
            mounts.extend(others.map(|release| format!("BindReadOnlyPaths=/{MODULES}/{release}")));
        }
        mounts
    }

    /// The first release that a package with the files `built` has no module
    /// for, though it should: each that installs in place of one that the
    /// package's `installed` files have a module for, and each other such one.
    pub(super) fn lacks(&self, built: &[String], installed: &[String]) -> Option<&str> {
        let (built, installed) = (served(built), served(installed));
        let replaced = self.replaced.iter();
        let kernels: BTreeSet<&String> = replaced
            .filter(|(release, _)| installed.contains(release.as_str()))
            .map(|(_, kernel)| kernel)
            .collect();
        let new = self.new.iter();
        new.filter(|(_, kernel)| kernels.contains(kernel))
            .map(|(release, _)| release.as_str())
            .chain(
                self.others
                    .iter()
                    .map(String::as_str)
                    .filter(|other| installed.contains(other)),
            )
            .find(|release| !built.contains(release))
    }
}

/// The releases of the kernels whose files are in `modules`.
fn releases(modules: &Path) -> io::Result<BTreeSet<String>> {
    let mut releases = BTreeSet::new();
    let entries = match fs::read_dir(modules) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(releases),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if entry.path().join("pkgbase").is_file() {
            releases.extend(entry.file_name().into_string());
        }
    }
    Ok(releases)
}

/// Loads overlayfs, which shows builds a [`Tree`], before an update replaces
/// the modules of the kernel that runs. Where it fails to, a build that needs it
/// fails.
pub(super) fn load_overlayfs() {
    let _ = Command::new(MODPROBE)
        .args(["--quiet", "overlay"])
        .stdin(Stdio::null())
        .status();
}

pub(super) fn remove_if_there(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}
