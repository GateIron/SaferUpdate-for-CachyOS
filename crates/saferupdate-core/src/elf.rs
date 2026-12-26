// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The shared libraries an installed program needs, read from its ELF
//! headers. Avoid `ldd` in favour of this: it can run the program.

use object::Endianness;
use object::elf::{
    DT_NEEDED, ELFCLASS32, ELFCLASS64, FileClass, FileHeader32, FileHeader64, PT_DYNAMIC,
};
use object::read::elf::{Dyn, FileHeader, ProgramHeader};
use object::read::{ReadCache, ReadRef, StringTable};
use std::collections::BTreeSet;
use std::error::Error;
use std::fs::File;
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

#[cfg(test)]
mod tests {
    use super::needed;
    use std::path::Path;

    #[test]
    fn a_program_names_the_libraries_it_needs() {
        // Any program on the machine running the tests links libc.
        let needed = needed(Path::new("/usr/bin/ls")).unwrap().unwrap();

        assert!(needed.sonames.contains("libc.so.6"), "{needed:?}");
        assert!(needed.is_64);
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
