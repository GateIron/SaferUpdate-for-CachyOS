// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! What programs and libraries need of one another, read from their ELF
//! headers. Avoid `ldd` in favour of this: it can run the program.

use object::elf::{
    DT_NEEDED, DT_SONAME, ELFCLASS32, ELFCLASS64, EM_386, EM_X86_64, FileClass, FileHeader32,
    FileHeader64, PT_DYNAMIC, PT_INTERP, SHT_DYNSYM, VER_FLG_WEAK,
};
use object::read::elf::{Dyn, FileHeader, ProgramHeader, Sym};
use object::read::{ReadCache, ReadRef, StringTable};
use object::{Endianness, SymbolIndex};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::error::Error;
use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read};
use std::path::Path;

/// What an ELF file needs.
#[derive(Debug)]
pub(crate) struct Needed {
    /// The libraries it links, as its `DT_NEEDED` entries name them.
    pub(crate) sonames: BTreeSet<String>,
    /// Whether it, and so each library it links, is 64-bit.
    pub(crate) is_64: bool,
}

/// What the ELF file at `path` needs, or none when it is not one. Only the
/// parts read are read, so a large program costs no more than a small one.
///
/// # Errors
///
/// When it cannot be read, or is an ELF file whose libraries cannot be told.
pub(crate) fn needed(path: &Path) -> io::Result<Option<Needed>> {
    const ELF: [u8; 4] = [0x7f, b'E', b'L', b'F'];
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut start = [0; 5];
    if let Err(error) = file.read_exact(&mut start) {
        return match error.kind() {
            io::ErrorKind::UnexpectedEof => Ok(None),
            _ => Err(error),
        };
    }
    let [magic @ .., class] = start;
    if magic != ELF {
        return Ok(None);
    }
    let cache = ReadCache::new(file);
    let (sonames, is_64) = match FileClass(class) {
        ELFCLASS64 => (needed_in::<FileHeader64<Endianness>, _>(&cache), true),
        ELFCLASS32 => (needed_in::<FileHeader32<Endianness>, _>(&cache), false),
        _ => return Err(io::Error::other("neither a 32-bit nor a 64-bit ELF file")),
    };
    let sonames = sonames.map_err(io::Error::other)?;
    Ok(Some(Needed { sonames, is_64 }))
}

/// The libraries the ELF file in `data` links. Its section headers lead to
/// them, and may have been stripped, which its program headers then tell.
fn needed_in<'d, Elf: FileHeader<Endian = Endianness>, R: ReadRef<'d>>(
    data: R,
) -> Result<BTreeSet<String>, Box<dyn Error + Send + Sync>> {
    let header = Elf::parse(data)?;
    let endian = header.endian()?;
    let sections = header.sections(endian, data)?;
    let Some((dynamic, link)) = sections.dynamic(endian, data)? else {
        let linked = header
            .program_headers(endian, data)?
            .iter()
            .any(|segment| segment.p_type(endian) == PT_DYNAMIC);
        return if linked {
            Err("its section headers are stripped".into())
        } else {
            Ok(BTreeSet::new())
        };
    };
    let strings: StringTable<'d, _> = sections.strings(endian, data, link)?;
    let mut sonames = BTreeSet::new();
    for entry in dynamic
        .iter()
        .filter(|entry| entry.tag(endian) == DT_NEEDED)
    {
        let name = entry.string(endian, strings)?;
        sonames.insert(String::from_utf8_lossy(name).into_owned());
    }
    Ok(sonames)
}

/// What an ELF file takes from the libraries it links, and what it has for
/// others.
#[derive(Debug, Default)]
pub(crate) struct Object {
    pub(crate) is_64: bool,
    /// Whether it is a program, which must find every symbol it uses.
    pub(crate) program: bool,
    pub(crate) soname: Option<String>,
    /// The libraries it links, as its `DT_NEEDED` entries name them.
    pub(crate) links: Vec<String>,
    /// The version nodes it cannot start without, by library.
    pub(crate) needs: BTreeMap<String, BTreeSet<String>>,
    /// The symbols it uses and does not have, each with the library it
    /// names for it, if it does. Those it can do without are left out.
    pub(crate) uses: BTreeMap<String, Option<String>>,
    /// The version nodes it has.
    pub(crate) nodes: BTreeSet<String>,
    /// The symbols it has, by their hashes: a large library has a hundred
    /// thousand.
    defines: HashSet<u64>,
}

impl Object {
    /// Reads the ELF file `data`, or none when it is not one that can be
    /// read.
    pub(crate) fn read(data: &[u8]) -> Option<Self> {
        match FileClass(*data.get(4)?) {
            ELFCLASS64 => Self::read_as::<FileHeader64<Endianness>>(data, true),
            ELFCLASS32 => Self::read_as::<FileHeader32<Endianness>>(data, false),
            _ => None,
        }
    }

    pub(crate) fn defines(&self, symbol: &str) -> bool {
        self.defines.contains(&hash(symbol.as_bytes()))
    }

    fn read_as<Elf: FileHeader<Endian = Endianness>>(data: &[u8], is_64: bool) -> Option<Self> {
        let header = Elf::parse(data).ok()?;
        let endian = header.endian().ok()?;
        // Those of other machines, as firmware and cross compilers have, are
        // not loaded with the libraries here.
        if ![EM_X86_64, EM_386].contains(&header.e_machine(endian)) {
            return None;
        }
        let sections = header.sections(endian, data).ok()?;
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let mut object = Self {
            is_64,
            program: header
                .program_headers(endian, data)
                .ok()?
                .iter()
                .any(|segment| segment.p_type(endian) == PT_INTERP),
            ..Self::default()
        };

        if let Some((dynamic, link)) = sections.dynamic(endian, data).ok()? {
            let strings = sections.strings(endian, data, link).ok()?;
            for entry in dynamic {
                if entry.tag(endian) == DT_SONAME {
                    object.soname = Some(text(entry.string(endian, strings).ok()?));
                } else if entry.tag(endian) == DT_NEEDED {
                    object.links.push(text(entry.string(endian, strings).ok()?));
                }
            }
        }
        if let Some((mut definitions, link)) = sections.gnu_verdef(endian, data).ok()? {
            let strings = sections.strings(endian, data, link).ok()?;
            while let Some((_, mut names)) = definitions.next().ok()? {
                if let Some(name) = names.next().ok()? {
                    object.nodes.insert(text(name.name(endian, strings).ok()?));
                }
            }
        }
        if let Some((mut needs, link)) = sections.gnu_verneed(endian, data).ok()? {
            let strings = sections.strings(endian, data, link).ok()?;
            while let Some((need, mut nodes)) = needs.next().ok()? {
                let library = text(need.file(endian, strings).ok()?);
                let needed = object.needs.entry(library).or_default();
                while let Some(node) = nodes.next().ok()? {
                    if node.vna_flags.get(endian).0 & VER_FLG_WEAK.0 == 0 {
                        needed.insert(text(node.name(endian, strings).ok()?));
                    }
                }
            }
        }
        let symbols = sections.symbols(endian, data, SHT_DYNSYM).ok()?;
        let versions = sections.versions(endian, data).ok()?;
        for (index, symbol) in symbols.enumerate() {
            let name = symbol.name(endian, symbols.strings()).ok()?;
            if name.is_empty() || symbol.is_local() {
                continue;
            }
            if !symbol.is_undefined(endian) {
                object.defines.insert(hash(name));
            } else if !symbol.is_weak() {
                let library = versions.as_ref().and_then(|versions| {
                    let version = versions.version_index(endian, SymbolIndex(index.0));
                    versions.version(version.index()).ok()??.file().map(text)
                });
                object.uses.insert(text(name), library);
            }
        }
        Some(object)
    }
}

fn hash(symbol: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(symbol);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::{Object, needed};
    use std::path::Path;

    #[test]
    fn a_program_names_the_libraries_it_needs() {
        // Any program on the machine running the tests links libc.
        let needed = needed(Path::new("/usr/bin/ls")).unwrap().unwrap();

        assert!(needed.sonames.contains("libc.so.6"), "{needed:?}");
        assert!(needed.is_64);
    }

    #[test]
    fn a_program_finds_every_symbol_it_uses_in_its_library() {
        let read = |path: &str| Object::read(&std::fs::read(path).unwrap()).unwrap();
        let program = read("/usr/bin/true");
        let libc = read("/usr/lib/libc.so.6");

        assert!(program.program && !program.uses.is_empty());
        assert!(program.links.contains(&"libc.so.6".to_owned()));
        assert!(program.needs["libc.so.6"].is_subset(&libc.nodes));
        assert!(program.uses.keys().all(|symbol| libc.defines(symbol)));
        assert!(!libc.defines("no_library_has_this"));
    }

    #[test]
    fn a_file_that_is_no_program_needs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("script");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();

        assert!(needed(&script).unwrap().is_none());
    }

    /// The least of a program that says it links libraries, with no section
    /// headers to find them by: an ELF header, then one program header.
    #[test]
    fn a_program_whose_libraries_cannot_be_told_is_an_error() {
        let header = [
            [0x7f, b'E', b'L', b'F', 1, 1, 1, 0].as_slice(),
            &[0; 8],
            &[2, 0, 3, 0, 1, 0, 0, 0],
            &[0; 4],
            &52_u32.to_le_bytes(),
            &[0; 8],
            &[52, 0, 32, 0, 1, 0, 0, 0, 0, 0, 0, 0],
            &2_u32.to_le_bytes(),
            &[0; 28],
        ]
        .concat();
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("program");
        for contents in [&header[..], &header[..20]] {
            std::fs::write(&program, contents).unwrap();

            assert!(needed(&program).is_err());
        }
    }
}
