// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The shared libraries an installed program needs, read from its ELF
//! headers. Avoid `ldd` in favour of this: it can run the program.

use object::Endianness;
use object::elf::DT_NEEDED;
use object::read::elf::{Dyn, ElfFile64};
use object::read::{ReadCache, ReadRef, StringTable};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// The sonames the 64-bit ELF file at `path` needs, as its `DT_NEEDED`
/// entries name them; none when it is not one. Only the parts read are
/// read, so a large program costs no more than a small one.
///
/// # Errors
///
/// When it cannot be read.
pub(crate) fn needed(path: &Path) -> io::Result<BTreeSet<String>> {
    const ELF: [u8; 4] = [0x7f, b'E', b'L', b'F'];
    let mut file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(BTreeSet::new());
    }
    let mut magic = [0; 4];
    if file.read_exact(&mut magic).is_err() || magic != ELF {
        return Ok(BTreeSet::new());
    }
    let cache = ReadCache::new(file);
    Ok(needed_in(&cache).unwrap_or_default())
}

fn needed_in<'d>(data: impl ReadRef<'d>) -> Option<BTreeSet<String>> {
    let file = ElfFile64::<Endianness, _>::parse(data).ok()?;
    let endian = file.endian();
    let sections = file.elf_section_table();
    let (dynamic, link) = sections.dynamic(endian, data).ok()??;
    let strings: StringTable<'d, _> = sections.strings(endian, data, link).ok()?;
    Some(
        dynamic
            .iter()
            .filter(|entry| entry.tag(endian) == DT_NEEDED)
            .filter_map(|entry| entry.string(endian, strings).ok())
            .map(|name| String::from_utf8_lossy(name).into_owned())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::needed;
    use std::path::Path;

    #[test]
    fn a_program_names_the_libraries_it_needs() {
        // Any program on the machine running the tests links libc.
        let libraries = needed(Path::new("/usr/bin/ls")).unwrap();

        assert!(libraries.contains("libc.so.6"), "{libraries:?}");
    }

    #[test]
    fn a_file_that_is_no_program_needs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("script");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();

        assert!(needed(&script).unwrap().is_empty());
    }
}
