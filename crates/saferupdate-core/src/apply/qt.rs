// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Qt check: a program built against a newer Qt than the update leaves
//! installed does not start, and no package says so. Its dependencies name
//! Qt with no version, so libalpm installs it beside the older Qt.
//!
//! Each Qt library defines a version node for every minor release it has
//! been part of (`Qt_6.9`), and its private API under one node that every
//! release shares (`Qt_6_PRIVATE_API`), whose symbols change from release
//! to release. A program records the nodes it needs, and the private
//! symbols it uses. The check reads both from the packages that install,
//! and refuses unless the Qt left installed, the one that installs or else
//! the one in place, has every one.
//!
//! Its scope: 64-bit ELF files, up to [`MAX_ELF`] each, in packages that
//! are part of Qt 6 or depend on it by name, needing `libQt6*` libraries
//! that are in `/usr/lib`. A program that loads Qt some other way, or
//! needs a newer Qt through a library of another package, is not seen.

use crate::Error;
use object::elf::{DT_SONAME, SHT_DYNSYM};
use object::read::StringTable;
use object::read::elf::{Dyn, ElfFile64, Sym};
use object::{Endianness, SymbolIndex};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// The version node of Qt's private API.
const PRIVATE_API: &str = "Qt_6_PRIVATE_API";

/// The largest ELF file read whole. Qt's largest library is a tenth of it.
const MAX_ELF: u64 = 512 * 1024 * 1024;

/// A program that needs from Qt what the update would not leave installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QtMismatch {
    /// The package it is in.
    pub package: String,
    /// The program or library, as the package installs it.
    pub file: String,
    /// The Qt library.
    pub library: String,
    /// What it needs of that library: a version node, or a symbol of Qt's
    /// private API.
    pub needs: String,
}

impl fmt::Display for QtMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (in {}) needs {} from {}, which the update would not install",
            self.file, self.package, self.needs, self.library
        )
    }
}

/// A package that installs, as libalpm downloaded it.
#[derive(Clone, Debug)]
pub(super) struct Downloaded {
    pub(super) name: String,
    pub(super) path: PathBuf,
}

/// Whether a package can link Qt: it is part of Qt, or depends on it.
pub(super) fn may_link_qt(name: &str, depends: &[String]) -> bool {
    name.starts_with("qt6-") || depends.iter().any(|depend| depend.starts_with("qt6-"))
}

/// What each program in `packages` needs of Qt that neither they nor the
/// libraries installed under `root` would provide.
pub(super) fn check(packages: &[Downloaded], root: &Path) -> Result<Vec<QtMismatch>, Error> {
    let mut libraries = Libraries::new(root);
    let mut programs = Vec::new();
    for package in packages {
        let files = elf_files(&package.path).map_err(|source| Error::Unreadable {
            path: package.path.clone(),
            source,
        })?;
        for (file, elf) in files {
            if let Some(soname) = elf
                .soname
                .as_ref()
                .filter(|name| name.starts_with("libQt6"))
            {
                libraries.installing.insert(soname.clone(), elf.provides());
            }
            if !elf.needs.is_empty() {
                programs.push((package.name.clone(), file, elf));
            }
        }
    }
    let mut mismatches = Vec::new();
    for (package, file, elf) in programs {
        let mut missing: Vec<&(String, String)> = elf
            .needs
            .iter()
            .filter(|(library, node)| libraries.lacks(library, |lib| lib.nodes.contains(node)))
            .collect();
        missing.extend(elf.private.iter().filter(|(library, symbol)| {
            libraries.lacks(library, |lib| lib.private.contains(symbol))
        }));
        for (library, needs) in missing {
            mismatches.push(QtMismatch {
                package: package.clone(),
                file: file.clone(),
                library: library.clone(),
                needs: needs.clone(),
            });
        }
    }
    Ok(mismatches)
}

/// What a Qt library provides.
#[derive(Debug, Default)]
struct Provided {
    nodes: BTreeSet<String>,
    private: BTreeSet<String>,
}

/// The Qt libraries the update would leave installed: those it installs,
/// and else those in place.
struct Libraries {
    root: PathBuf,
    installing: BTreeMap<String, Provided>,
    installed: BTreeMap<String, Option<Provided>>,
}

impl Libraries {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            installing: BTreeMap::new(),
            installed: BTreeMap::new(),
        }
    }

    /// Whether the library left installed lacks what `has` looks for. A
    /// library that is not there at all is libalpm's to account for.
    fn lacks(&mut self, soname: &str, has: impl Fn(&Provided) -> bool) -> bool {
        if let Some(library) = self.installing.get(soname) {
            return !has(library);
        }
        let root = &self.root;
        self.installed
            .entry(soname.to_owned())
            .or_insert_with(|| {
                let path = root.join("usr/lib").join(soname);
                if fs::metadata(&path).ok()?.len() > MAX_ELF {
                    return None;
                }
                Some(Elf::read(&fs::read(path).ok()?)?.provides())
            })
            .as_ref()
            .is_some_and(|library| !has(library))
    }
}

/// What the Qt check reads of an ELF file.
#[derive(Debug, Default)]
struct Elf {
    soname: Option<String>,
    /// The version nodes it defines.
    nodes: BTreeSet<String>,
    /// The symbols of Qt's private API it defines.
    private_defined: BTreeSet<String>,
    /// The version nodes it needs of Qt libraries, with the library.
    needs: BTreeSet<(String, String)>,
    /// The symbols of Qt's private API it uses, with the library.
    private: BTreeSet<(String, String)>,
}

impl Elf {
    /// Reads a 64-bit ELF file, or none when `data` is not one.
    fn read(data: &[u8]) -> Option<Self> {
        let file = ElfFile64::<Endianness>::parse(data).ok()?;
        let endian = file.endian();
        let sections = file.elf_section_table();
        let strings = |index| sections.strings(endian, data, index).ok();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let mut elf = Self::default();

        if let Ok(Some((dynamic, link))) = sections.dynamic(endian, data) {
            let strings: StringTable<'_> = strings(link)?;
            elf.soname = dynamic
                .iter()
                .find(|entry| entry.tag(endian) == DT_SONAME)
                .and_then(|entry| entry.string(endian, strings).ok())
                .map(text);
        }
        if let Ok(Some((mut definitions, link))) = sections.gnu_verdef(endian, data) {
            let strings = strings(link)?;
            while let Ok(Some((_, mut names))) = definitions.next() {
                if let Ok(Some(name)) = names.next() {
                    elf.nodes.insert(text(name.name(endian, strings).ok()?));
                }
            }
        }
        if let Ok(Some((mut needs, link))) = sections.gnu_verneed(endian, data) {
            let strings = strings(link)?;
            while let Ok(Some((need, mut nodes))) = needs.next() {
                let library = text(need.file(endian, strings).ok()?);
                if !library.starts_with("libQt6") {
                    continue;
                }
                while let Ok(Some(node)) = nodes.next() {
                    elf.needs
                        .insert((library.clone(), text(node.name(endian, strings).ok()?)));
                }
            }
        }
        let symbols = sections.symbols(endian, data, SHT_DYNSYM).ok()?;
        if let Ok(Some(versions)) = sections.versions(endian, data) {
            for (index, symbol) in symbols.enumerate() {
                let Ok(Some(version)) =
                    versions.version(versions.version_index(endian, SymbolIndex(index.0)).index())
                else {
                    continue;
                };
                if version.name() != PRIVATE_API.as_bytes() {
                    continue;
                }
                let name = text(symbol.name(endian, symbols.strings()).ok()?);
                match version.file() {
                    Some(library) if symbol.is_undefined(endian) => {
                        elf.private.insert((text(library), name));
                    }
                    None if !symbol.is_undefined(endian) => {
                        elf.private_defined.insert(name);
                    }
                    _ => {}
                }
            }
        }
        elf.private
            .retain(|(library, _)| library.starts_with("libQt6"));
        Some(elf)
    }

    fn provides(&self) -> Provided {
        Provided {
            nodes: self.nodes.clone(),
            private: self.private_defined.clone(),
        }
    }
}

/// Every ELF file in a package, by the path it installs at. A package that
/// is not compressed with zstd, as every package is now, has none.
fn elf_files(package: &Path) -> io::Result<Vec<(String, Elf)>> {
    const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
    const ELF: [u8; 4] = [0x7f, b'E', b'L', b'F'];
    let mut file = File::open(package)?;
    let mut magic = [0; 4];
    if file.read_exact(&mut magic).is_err() || magic != ZSTD {
        return Ok(Vec::new());
    }
    let mut archive = tar::Archive::new(zstd::Decoder::new((&magic[..]).chain(file))?);
    let mut found = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() || !(4..=MAX_ELF).contains(&entry.size()) {
            continue;
        }
        let mut data = vec![0; 4];
        entry.read_exact(&mut data)?;
        if data != ELF {
            continue;
        }
        entry.read_to_end(&mut data)?;
        let path = entry.path()?.to_string_lossy().into_owned();
        if let Some(elf) = Elf::read(&data) {
            found.push((path, elf));
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::{Downloaded, QtMismatch, check, may_link_qt};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Two builds of a Qt library and two programs, compiled here: the new
    /// library adds `Qt_6.9` and changes a private symbol.
    struct Built {
        dir: tempfile::TempDir,
    }

    impl Built {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path();
            fs::write(
                path.join("new.c"),
                "int qt_old(void){return 1;} int qt_new(void){return 2;} int qt_private(void){return 3;}",
            )
            .unwrap();
            fs::write(
                path.join("new.map"),
                "Qt_6.8 { qt_old; }; Qt_6.9 { qt_new; } Qt_6.8; Qt_6_PRIVATE_API { qt_private; };",
            )
            .unwrap();
            fs::write(
                path.join("old.c"),
                "int qt_old(void){return 1;} int qt_private_before(void){return 3;}",
            )
            .unwrap();
            fs::write(
                path.join("old.map"),
                "Qt_6.8 { qt_old; }; Qt_6_PRIVATE_API { qt_private_before; };",
            )
            .unwrap();
            fs::write(
                path.join("new-program.c"),
                "int qt_new(void); int qt_private(void); int main(void){return qt_new()+qt_private();}",
            )
            .unwrap();
            fs::write(
                path.join("old-program.c"),
                "int qt_old(void); int main(void){return qt_old();}",
            )
            .unwrap();
            for build in ["new", "old"] {
                fs::create_dir(path.join(build)).unwrap();
                cc(
                    path,
                    &[
                        "-shared",
                        "-fPIC",
                        "-Wl,-soname,libQt6Core.so.6",
                        &format!("-Wl,--version-script={build}.map"),
                        "-o",
                        &format!("{build}/libQt6Core.so.6"),
                        &format!("{build}.c"),
                    ],
                );
                cc(
                    path,
                    &[
                        "-o",
                        &format!("{build}-program"),
                        &format!("{build}-program.c"),
                        &format!("-L{build}"),
                        "-l:libQt6Core.so.6",
                    ],
                );
            }
            Self { dir }
        }

        fn path(&self) -> &Path {
            self.dir.path()
        }

        /// A package installing these files, as (path in the package, file
        /// built here).
        fn package(&self, name: &str, files: &[(&str, &str)]) -> Downloaded {
            let path = self.path().join(format!("{name}.pkg.tar.zst"));
            let encoder = zstd::Encoder::new(fs::File::create(&path).unwrap(), 0).unwrap();
            let mut archive = tar::Builder::new(encoder);
            for (installed, built) in files {
                archive
                    .append_path_with_name(self.path().join(built), installed)
                    .unwrap();
            }
            archive.into_inner().unwrap().finish().unwrap();
            Downloaded {
                name: name.to_owned(),
                path,
            }
        }

        /// A root with the old library installed.
        fn root(&self) -> PathBuf {
            let root = self.path().join("root");
            fs::create_dir_all(root.join("usr/lib")).unwrap();
            fs::copy(
                self.path().join("old/libQt6Core.so.6"),
                root.join("usr/lib/libQt6Core.so.6"),
            )
            .unwrap();
            root
        }
    }

    fn cc(dir: &Path, args: &[&str]) {
        let status = Command::new("cc")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "cc {args:?}");
    }

    #[test]
    fn a_program_built_on_a_newer_qt_than_installed_is_refused() {
        let built = Built::new();
        let program = built.package("viewer", &[("usr/bin/viewer", "new-program")]);

        let mismatches = check(&[program], &built.root()).unwrap();

        let needs: Vec<&str> = mismatches.iter().map(|m| m.needs.as_str()).collect();
        assert_eq!(needs, ["Qt_6.9", "qt_private"]);
        assert_eq!(
            mismatches[0],
            QtMismatch {
                package: "viewer".to_owned(),
                file: "usr/bin/viewer".to_owned(),
                library: "libQt6Core.so.6".to_owned(),
                needs: "Qt_6.9".to_owned(),
            }
        );
    }

    #[test]
    fn a_program_installing_with_its_qt_passes() {
        let built = Built::new();
        let program = built.package("viewer", &[("usr/bin/viewer", "new-program")]);
        let qt = built.package(
            "qt6-base",
            &[("usr/lib/libQt6Core.so.6", "new/libQt6Core.so.6")],
        );

        assert_eq!(check(&[program, qt], &built.root()).unwrap(), []);
    }

    #[test]
    fn a_program_the_installed_qt_serves_passes() {
        let built = Built::new();
        let program = built.package("viewer", &[("usr/bin/viewer", "old-program")]);

        assert_eq!(check(&[program], &built.root()).unwrap(), []);
    }

    #[test]
    fn only_packages_of_or_on_qt_are_read() {
        assert!(may_link_qt("qt6-declarative", &[]));
        assert!(may_link_qt("dolphin", &["qt6-base>=6.9".to_owned()]));
        assert!(!may_link_qt("bash", &["glibc".to_owned()]));
    }
}
