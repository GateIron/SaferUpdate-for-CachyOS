// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! `saferupdated --version`.

mod tier3 {
    use std::process::Command;

    #[test]
    fn prints_its_name_and_version() {
        let output = Command::new(env!("CARGO_BIN_EXE_saferupdated"))
            .arg("--version")
            .output()
            .expect("saferupdated runs");

        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            concat!("saferupdated ", env!("CARGO_PKG_VERSION"), "\n")
        );
    }
}
