// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The languages whose packages install into a directory named by the
//! language's version, which another version of it does not read.

/// A language whose packages install into a directory named by its version.
pub(crate) struct Language {
    pub(crate) package: &'static str,
    /// Where its versions' directories are, up to the version.
    root: &'static str,
    /// What follows the language's version in their names.
    suffix: &'static str,
}

/// The languages rebuild-detector watches, as Arch installs them.
pub(crate) const LANGUAGES: [Language; 3] = [
    Language {
        package: "python",
        root: "usr/lib/python",
        suffix: "",
    },
    Language {
        package: "perl",
        root: "usr/lib/perl5/",
        suffix: "",
    },
    Language {
        package: "ruby",
        root: "usr/lib/ruby/gems/",
        suffix: ".0",
    },
];

impl Language {
    /// The series of the language that `file`, relative to the root, is
    /// installed for, if it is in one's directory.
    pub(crate) fn version_of<'f>(&self, file: &'f str) -> Option<&'f str> {
        let (directory, _) = file.strip_prefix(self.root)?.split_once('/')?;
        let version = directory.strip_suffix(self.suffix)?;
        let versioned =
            version.contains('.') && version.chars().all(|c| c.is_ascii_digit() || c == '.');
        versioned.then_some(version)
    }
}

/// A version's series, its first two numbers: `3.13` for `3.13.5-1`.
pub(crate) fn series(version: &str) -> Option<String> {
    let version = version.split_once(':').map_or(version, |(_, rest)| rest);
    let mut numbers = version.split(['.', '-']);
    Some(format!("{}.{}", numbers.next()?, numbers.next()?))
}

#[cfg(test)]
mod tests {
    use super::{LANGUAGES, series};

    #[test]
    fn a_series_is_the_first_two_numbers() {
        assert_eq!(series("3.13.5-1").as_deref(), Some("3.13"));
        assert_eq!(series("4:5.42.0-1").as_deref(), Some("5.42"));
        assert_eq!(series("7").as_deref(), None);
    }

    #[test]
    fn a_file_is_for_the_version_its_directory_names() {
        let [python, perl, ruby] = &LANGUAGES;

        let module = "usr/lib/python3.13/site-packages/six.py";
        assert_eq!(python.version_of(module), Some("3.13"));
        assert_eq!(perl.version_of("usr/lib/perl5/5.42/DBI.pm"), Some("5.42"));
        assert_eq!(perl.version_of("usr/lib/perl5/vendor_perl/A.pm"), None);
        let gem = "usr/lib/ruby/gems/3.4.0/gems/rake";
        assert_eq!(ruby.version_of(gem), Some("3.4"));
    }
}
