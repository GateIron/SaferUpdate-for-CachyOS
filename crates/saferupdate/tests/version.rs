// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! `saferupdate --version`, run as a person would run it.

use std::process::Command;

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
