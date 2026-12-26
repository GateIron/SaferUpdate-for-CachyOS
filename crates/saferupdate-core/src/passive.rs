// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which files of a package do nothing unless something uses it that says
//! so: with nothing else in it, a package no other needs is not missed.

/// Where such files are, with everything below.
const DIRECTORIES: [&str; 13] = [
    "usr/include/",
    "usr/lib/cmake/",
    "usr/lib/pkgconfig/",
    "usr/lib32/cmake/",
    "usr/lib32/pkgconfig/",
    "usr/share/cmake/",
    "usr/share/doc/",
    "usr/share/gtk-doc/",
    "usr/share/info/",
    "usr/share/licenses/",
    "usr/share/locale/",
    "usr/share/man/",
    "usr/share/pkgconfig/",
];

/// Whether the file at `path`, relative to the root, is of a kind nothing
/// uses but a package that depends on it: a shared library, or what it is
/// built against, documentation, a licence or a translation. A directory
/// counts as one. Avoid listing what must not be missed instead: a kind of
/// file no one thought of would then go unasked.
pub(crate) fn is_passive(path: &str) -> bool {
    path.ends_with('/')
        || DIRECTORIES
            .iter()
            .any(|directory| path.starts_with(directory))
        || ["usr/lib/", "usr/lib32/"]
            .iter()
            .filter_map(|directory| path.strip_prefix(directory))
            .any(is_library)
}

/// Whether `file`, in a library directory itself, is a library that
/// programs link. One in a directory below is a plugin, opened by name at
/// run time, and so are glibc's name services, which nsswitch.conf names.
fn is_library(file: &str) -> bool {
    let Some(name) = file
        .strip_prefix("lib")
        .filter(|_| !file.contains('/') && !file.starts_with("libnss_"))
    else {
        return false;
    };
    match name.split_once(".so") {
        Some((_, version)) => {
            version.is_empty()
                || version
                    .strip_prefix('.')
                    .is_some_and(|version| version.chars().all(|c| c.is_ascii_digit() || c == '.'))
        }
        None => name.strip_suffix(".a").is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::is_passive;

    #[test]
    fn libraries_and_what_is_built_against_them_are_passive() {
        for path in [
            "usr/",
            "usr/lib/libcodec.so",
            "usr/lib/libcodec.so.1.2.3",
            "usr/lib/libcodec-1.0.so.0",
            "usr/lib32/libcodec.so.1",
            "usr/lib/libcodec.a",
            "usr/include/codec/codec.h",
            "usr/lib/pkgconfig/codec.pc",
            "usr/lib/cmake/Codec/CodecConfig.cmake",
            "usr/share/doc/codec/README",
            "usr/share/licenses/codec/COPYING",
            "usr/share/locale/fr/LC_MESSAGES/codec.mo",
            "usr/share/man/man3/codec.3.gz",
        ] {
            assert!(is_passive(path), "{path}");
        }
    }

    #[test]
    fn what_is_used_by_itself_or_by_name_is_not() {
        for path in [
            "boot/codec.img",
            "etc/codec.conf",
            "usr/bin/codec",
            "usr/lib/codec.so",
            "usr/lib/codec/libplugin.so",
            "usr/lib/firmware/codec.bin",
            "usr/lib/libcodec.so.hmac",
            "usr/lib/libnss_codec.so.2",
            "usr/lib/modules/7.0/codec.ko",
            "usr/lib/python3.14/site-packages/codec.py",
            "usr/lib/qt6/plugins/codec.so",
            "usr/lib/systemd/system/codec.service",
            "usr/lib/udev/rules.d/90-codec.rules",
            "usr/share/applications/codec.desktop",
            "usr/share/fonts/codec.ttf",
            "usr/share/icons/codec/index.theme",
            "usr/share/libalpm/hooks/codec.hook",
            "usr/share/plasma/plasmoids/codec/metadata.json",
        ] {
            assert!(!is_passive(path), "{path}");
        }
    }
}
