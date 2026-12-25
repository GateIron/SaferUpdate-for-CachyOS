// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Making the plan's sync databases the system's, under pacman's lock, so
//! that what installs is what was planned. Until a package installs, the
//! system's own can be put back: new databases beside old packages are the
//! partial upgrade that installing anything else would then make.

use super::Refusal;
use crate::Error;
use alpm::{Alpm, TransFlag};
use pacmanconf::Config;
use rustix::fs::{CWD, RenameFlags, renameat_with};
use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use tempfile::{NamedTempFile, TempPath};

/// pacman's lock, taken through libalpm by a handle that reads no
/// database, so that databases can change under it before another handle
/// reads them.
pub(super) struct BareLock(Alpm);

impl BareLock {
    pub(super) fn take(config: &Config) -> Result<Self, Error> {
        let alpm = Alpm::new(config.root_dir.as_bytes(), config.db_path.as_bytes())
            .map_err(Error::Open)?;
        match alpm.trans_init(TransFlag::NONE) {
            Ok(()) => Ok(Self(alpm)),
            Err(alpm::Error::HandleLock) => Err(Error::Refused(Refusal::Locked(
                Path::new(alpm.dbpath()).join("db.lck"),
            ))),
            Err(error) => Err(Error::Transaction(error)),
        }
    }
}

impl Drop for BareLock {
    fn drop(&mut self) {
        let _ = self.0.trans_release();
    }
}

/// The databases a run has changed, and can put back while nothing has
/// installed: those seeded where the system had none it could read, and
/// those replaced.
#[derive(Default)]
pub(super) struct Swap {
    pub(super) seeded: Option<Replaced>,
    pub(super) replaced: Option<Replaced>,
}

impl Swap {
    /// Whether anything is left to put back.
    pub(super) fn is_pending(&self) -> bool {
        self.seeded.is_some() || self.replaced.is_some()
    }

    /// Puts the system's databases back, the latest change first.
    pub(super) fn undo(&mut self) -> io::Result<()> {
        if let Some(replaced) = self.replaced.take() {
            replaced.undo()?;
        }
        if let Some(seeded) = self.seeded.take() {
            seeded.undo()?;
        }
        Ok(())
    }
}

/// The system's sync databases, replaced by the plan's.
#[must_use = "the old databases are put back only by undo"]
pub(super) struct Replaced {
    dir: PathBuf,
    files: Vec<(PathBuf, Before)>,
}

/// What was at a database's path before, kept in a temporary file beside
/// it, which is removed when it is no longer needed.
enum Before {
    /// Nothing.
    Nothing,
    /// The old file, exchanged with the new one.
    Exchanged(TempPath),
    /// The old file, moved aside: the plan's databases have none.
    MovedAside(TempPath),
}

impl Replaced {
    /// Replaces each repository's database and its signature in `to` with
    /// the one in `from`, each file whole. A signature the plan's database
    /// does not have is moved aside, since it would not match.
    pub(super) fn replace(from: &Path, to: &Path, repos: &[String]) -> io::Result<Self> {
        let mut replaced = Self {
            dir: to.to_owned(),
            files: Vec::new(),
        };
        fs::create_dir_all(to)?;
        for repo in repos {
            for name in [format!("{repo}.db"), format!("{repo}.db.sig")] {
                let source = from.join(&name);
                let target = to.join(&name);
                let before = match fs::read(&source) {
                    Ok(contents) => install(&target, &contents)?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => move_aside(&target)?,
                    Err(error) => return Err(error),
                };
                replaced.files.push((target, before));
            }
        }
        File::open(to)?.sync_all()?;
        Ok(replaced)
    }

    /// Puts the system's own databases back.
    pub(super) fn undo(mut self) -> io::Result<()> {
        while let Some((target, before)) = self.files.pop() {
            match before {
                Before::Nothing => match fs::remove_file(&target) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                    _ => {}
                },
                Before::Exchanged(old) => {
                    renameat_with(CWD, &*old, CWD, &target, RenameFlags::EXCHANGE)?;
                }
                Before::MovedAside(old) => fs::rename(&old, &target)?,
            }
        }
        File::open(&self.dir)?.sync_all()
    }
}

/// Writes `contents` beside `target` and swaps it in, in one step.
fn install(target: &Path, contents: &[u8]) -> io::Result<Before> {
    let dir = target.parent().unwrap_or(Path::new("."));
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(contents)?;
    file.as_file()
        .set_permissions(Permissions::from_mode(0o644))?;
    file.as_file().sync_all()?;
    let new = file.into_temp_path();
    match renameat_with(CWD, &*new, CWD, target, RenameFlags::EXCHANGE) {
        Ok(()) => Ok(Before::Exchanged(new)),
        Err(rustix::io::Errno::NOENT) if !target.exists() => {
            new.persist(target).map_err(|error| error.error)?;
            Ok(Before::Nothing)
        }
        Err(error) => Err(error.into()),
    }
}

fn move_aside(target: &Path) -> io::Result<Before> {
    if !target.exists() {
        return Ok(Before::Nothing);
    }
    let dir = target.parent().unwrap_or(Path::new("."));
    let aside = NamedTempFile::new_in(dir)?.into_temp_path();
    fs::rename(target, &aside)?;
    Ok(Before::MovedAside(aside))
}

#[cfg(test)]
mod tests {
    use super::Replaced;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    fn contents(dir: &Path) -> BTreeMap<String, String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().into_string().unwrap(),
                    fs::read_to_string(entry.path()).unwrap(),
                )
            })
            .collect()
    }

    fn files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|&(name, text)| (name.to_owned(), text.to_owned()))
            .collect()
    }

    fn setup() -> (tempfile::TempDir, Vec<String>) {
        let root = tempfile::tempdir().unwrap();
        let plan = root.path().join("plan");
        let system = root.path().join("system");
        fs::create_dir_all(&plan).unwrap();
        fs::create_dir_all(&system).unwrap();
        fs::write(plan.join("core.db"), "new core").unwrap();
        fs::write(plan.join("core.db.sig"), "new core sig").unwrap();
        fs::write(plan.join("extra.db"), "new extra").unwrap();
        fs::write(system.join("core.db"), "old core").unwrap();
        fs::write(system.join("extra.db"), "old extra").unwrap();
        fs::write(system.join("extra.db.sig"), "old extra sig").unwrap();
        (root, vec!["core".to_owned(), "extra".to_owned()])
    }

    #[test]
    fn the_plan_s_databases_replace_the_system_s_whole() {
        let (root, repos) = setup();
        let system = root.path().join("system");

        let replaced = Replaced::replace(&root.path().join("plan"), &system, &repos).unwrap();
        drop(replaced);

        assert_eq!(
            contents(&system),
            files(&[
                ("core.db", "new core"),
                ("core.db.sig", "new core sig"),
                ("extra.db", "new extra"),
            ])
        );
    }

    #[test]
    fn undone_the_system_s_own_are_back() {
        let (root, repos) = setup();
        let system = root.path().join("system");
        let before = contents(&system);

        let replaced = Replaced::replace(&root.path().join("plan"), &system, &repos).unwrap();
        replaced.undo().unwrap();

        assert_eq!(contents(&system), before);
    }
}
