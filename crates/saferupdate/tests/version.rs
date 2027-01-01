// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! `saferupdate --version`, and the release workflow's check that a tag names
//! that version.

mod tier3 {
    use std::process::{Command, Output};

    #[test]
    fn prints_its_name_and_version() {
        let output = Command::new(env!("CARGO_BIN_EXE_saferupdate"))
            .arg("--version")
            .output()
            .expect("saferupdate runs");

        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            concat!("saferupdate ", env!("CARGO_PKG_VERSION"), "\n")
        );
    }

    fn check_tag(tag: &str) -> Output {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ci/check-tag.sh");
        Command::new("sh")
            .arg(script)
            .arg(tag)
            .output()
            .expect("sh runs")
    }

    #[test]
    fn a_tag_naming_the_version_releases() {
        let output = check_tag(concat!("v", env!("CARGO_PKG_VERSION")));

        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn a_tag_naming_another_version_does_not() {
        for tag in [
            "v0.0.0",
            env!("CARGO_PKG_VERSION"),
            concat!("v", env!("CARGO_PKG_VERSION"), ".1"),
        ] {
            let output = check_tag(tag);

            assert_eq!(output.status.code(), Some(1), "{tag}");
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(
                said.starts_with(&format!(
                    "::error::The tag is {tag}, but Cargo.toml's version is "
                )),
                "{said}"
            );
        }
    }
}
