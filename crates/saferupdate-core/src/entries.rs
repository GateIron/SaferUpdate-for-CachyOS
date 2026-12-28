// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! When each package reached its repository. libalpm does not say, but the
//! repository's database does: it is a tar archive, whose entry for a
//! package is dated when the package was added, be it from a build, a
//! testing repository or another one. A build's own date can be weeks
//! earlier.

use flate2::bufread::MultiGzDecoder;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

/// How a gzip and a zstd stream begin.
const GZIP: &[u8] = &[0x1f, 0x8b];
const ZSTD: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd];

/// The dates in the sync databases of a directory, each read when first
/// asked for.
pub(crate) struct Entries {
    dir: PathBuf,
    /// What a database's name ends with, such as `.db`.
    extension: String,
    read: HashMap<String, HashMap<String, i64>>,
}

impl Entries {
    pub(crate) fn new(dir: PathBuf, extension: &str) -> Self {
        Self {
            dir,
            extension: extension.to_owned(),
            read: HashMap::new(),
        }
    }

    /// When `repository` got `package` at `version`, in seconds since the
    /// Unix epoch. None when its database does not say, with why on standard
    /// error when it cannot be read.
    pub(crate) fn date(&mut self, repository: &str, package: &str, version: &str) -> Option<i64> {
        if !self.read.contains_key(repository) {
            let path = self.dir.join(format!("{repository}{}", self.extension));
            let dates = dates(&path).unwrap_or_else(|error| {
                eprintln!("{}: {error}", path.display());
                HashMap::new()
            });
            self.read.insert(repository.to_owned(), dates);
        }
        self.read[repository]
            .get(&format!("{package}-{version}"))
            .copied()
    }
}

/// The date of each package's entry in the database at `path`, by the
/// package's name and version, as `mesa-1:26.3.3-1`.
fn dates(path: &Path) -> io::Result<HashMap<String, i64>> {
    let mut archive = tar::Archive::new(decompressed(BufReader::new(File::open(path)?))?);
    let mut dates = HashMap::new();
    for entry in archive.entries()? {
        let entry = entry?;
        let path = entry.path()?;
        let Some(package) = path.to_str().and_then(|path| path.strip_suffix("/desc")) else {
            continue;
        };
        // A zero is a date left out.
        if let Some(date) = i64::try_from(entry.header().mtime()?)
            .ok()
            .filter(|&date| date > 0)
        {
            dates.insert(package.to_owned(), date);
        }
    }
    Ok(dates)
}

/// `database` as the tar archive it holds. Arch compresses its databases
/// with gzip and CachyOS with zstd.
fn decompressed(mut database: impl BufRead + 'static) -> io::Result<Box<dyn Read>> {
    let start = database.fill_buf()?;
    Ok(if start.starts_with(GZIP) {
        Box::new(MultiGzDecoder::new(database))
    } else if start.starts_with(ZSTD) {
        Box::new(zstd::Decoder::with_buffer(database)?)
    } else {
        Box::new(database)
    })
}

#[cfg(test)]
mod tests {
    use super::Entries;
    use std::fs;
    use std::io::Write;

    const MOVED: u64 = 1_798_107_270;

    /// A database with systemd's entry dated `date`.
    fn database(date: u64) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        let desc = "%NAME%\nsystemd\n\n%VERSION%\n263-1\n\n";
        let mut header = tar::Header::new_ustar();
        header.set_size(desc.len() as u64);
        header.set_mtime(date);
        archive
            .append_data(&mut header, "systemd-263-1/desc", desc.as_bytes())
            .unwrap();
        archive.into_inner().unwrap()
    }

    fn date_in(database: &[u8]) -> Option<i64> {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("core.db"), database).unwrap();
        Entries::new(dir.path().to_owned(), ".db").date("core", "systemd", "263-1")
    }

    #[test]
    fn a_date_is_read_however_the_database_is_compressed() {
        let plain = database(MOVED);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gzip.write_all(&plain).unwrap();
        let zstd = zstd::encode_all(plain.as_slice(), 3).unwrap();

        for database in [plain, gzip.finish().unwrap(), zstd] {
            assert_eq!(date_in(&database), i64::try_from(MOVED).ok());
        }
    }

    #[test]
    fn a_database_that_does_not_say_gives_no_date() {
        let mut cut_short = zstd::encode_all(database(MOVED).as_slice(), 3).unwrap();
        cut_short.truncate(20);

        assert_eq!(date_in(&database(0)), None);
        assert_eq!(date_in(&cut_short), None);
        let mut absent = Entries::new("/nonexistent".into(), ".db");
        assert_eq!(absent.date("core", "systemd", "263-1"), None);
    }
}
