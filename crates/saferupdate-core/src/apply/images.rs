// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What has pacman's hooks build every kernel's boot images again: firmware,
//! DKMS modules, systemd, and whatever else the program that builds them lists
//! in its own hook.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The programs that build boot images, one of which the hook that has them
/// built names in what it runs.
const BUILDERS: [&str; 3] = ["mkinitcpio", "dracut", "booster"];

/// What sets off the hooks that build the boot images.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Triggers {
    paths: Vec<String>,
    packages: Vec<String>,
}

impl Triggers {
    /// Reads the hooks in `dirs`, where one in a later directory takes the
    /// place of one of its name in an earlier, as libalpm reads them.
    pub(super) fn read<'d>(dirs: impl IntoIterator<Item = &'d Path>) -> Self {
        let hooks: BTreeMap<_, PathBuf> = dirs
            .into_iter()
            .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
            .map(|entry| (entry.file_name(), entry.path()))
            .filter(|(_, path)| path.extension().is_some_and(|it| it == "hook"))
            .collect();
        let mut triggers = Self::default();
        for hook in hooks.values().filter_map(|path| fs::read(path).ok()) {
            triggers.add(&String::from_utf8_lossy(&hook));
        }
        triggers
    }

    /// Adds what sets off `hook`, if it builds the images. Neither the
    /// operations it asks for nor the targets it excepts are looked at, so
    /// images may be expected that are not built.
    fn add(&mut self, hook: &str) {
        let builds = settings(hook).any(|(key, value)| {
            key == "Exec" && BUILDERS.iter().any(|builder| value.contains(builder))
        });
        if !builds || !settings(hook).any(|setting| setting == ("When", "PostTransaction")) {
            return;
        }
        for trigger in hook.split("[Trigger]").skip(1) {
            // A kernel sets the hook off too, for its own images alone.
            let targets = settings(trigger)
                .filter(|(key, target)| *key == "Target" && !target.starts_with("usr/lib/modules/"))
                .map(|(_, target)| target.to_owned());
            if settings(trigger).any(|setting| setting == ("Type", "Package")) {
                self.packages.extend(targets);
            } else {
                self.paths.extend(targets);
            }
        }
    }

    /// Whether the package `name`, with `files` as libalpm names them, sets
    /// one off.
    pub(super) fn set_off_by<'f>(
        &self,
        name: &str,
        files: impl IntoIterator<Item = &'f [u8]>,
    ) -> bool {
        self.packages.iter().any(|target| matches(target, name))
            || files
                .into_iter()
                .filter_map(|file| std::str::from_utf8(file).ok())
                .any(|file| self.paths.iter().any(|target| matches(target, file)))
    }
}

/// The settings in `hook`, a hook or a part of one.
fn settings(hook: &str) -> impl Iterator<Item = (&str, &str)> {
    hook.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
}

/// Whether `target` matches `text`, a `*` in it standing for anything, `/`
/// included, as in libalpm.
fn matches(target: &str, text: &str) -> bool {
    let Some((start, rest)) = target.split_once('*') else {
        return target == text;
    };
    text.strip_prefix(start).is_some_and(|text| {
        rest.is_empty()
            || text
                .char_indices()
                .any(|(at, _)| matches(rest, &text[at..]))
    })
}

#[cfg(test)]
mod tests {
    use super::Triggers;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    const MKINITCPIO: &str = "[Trigger]\nType = Path\nOperation = Upgrade\n\
        Target = usr/lib/initcpio/*\nTarget = usr/src/*/dkms.conf\n\
        Target = usr/lib/systemd/systemd\nTarget = usr/lib/modules/*/vmlinuz\n\n\
        [Trigger]\nType = Package\nOperation = Upgrade\nTarget = mkinitcpio\n\n\
        [Action]\nDescription = Updating linux initcpios...\nWhen = PostTransaction\n\
        Exec = /usr/share/libalpm/scripts/mkinitcpio install\nNeedsTargets\n";

    fn set_off(triggers: &Triggers, name: &str, files: &[&str]) -> bool {
        triggers.set_off_by(name, files.iter().map(|file| file.as_bytes()))
    }

    #[test]
    fn a_hook_that_builds_the_images_says_what_sets_it_off() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("90-mkinitcpio-install.hook"), MKINITCPIO).unwrap();
        fs::write(
            dir.path().join("30-update.hook"),
            "[Trigger]\nType = Path\nTarget = usr/share/*\n[Action]\n\
             When = PostTransaction\nExec = /usr/bin/update\n",
        )
        .unwrap();
        let triggers = Triggers::read([dir.path()]);

        for (name, file) in [
            ("systemd", "usr/lib/systemd/systemd"),
            ("plymouth", "usr/lib/initcpio/install/plymouth"),
            ("zfs-dkms", "usr/src/zfs-2.4.1/dkms.conf"),
            ("mkinitcpio", "usr/bin/mkinitcpio"),
        ] {
            assert!(set_off(&triggers, name, &["usr/", file]), "{name}");
        }
        for (name, file) in [
            ("systemd-oomd", "usr/lib/systemd/systemd-oomd"),
            ("editor", "usr/share/editor/version"),
            ("linux", "usr/lib/modules/7.1.1-arch1-1/vmlinuz"),
        ] {
            assert!(!set_off(&triggers, name, &["usr/", file]), "{name}");
        }
    }

    #[test]
    fn a_hook_of_the_same_name_in_a_later_directory_takes_its_place() {
        let (pacman, own) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let name = "90-mkinitcpio-install.hook";
        fs::write(pacman.path().join(name), MKINITCPIO).unwrap();
        symlink(Path::new("/dev/null"), own.path().join(name)).unwrap();

        let dirs = [pacman.path(), own.path()];
        assert_eq!(Triggers::read(dirs), Triggers::default());
    }
}
