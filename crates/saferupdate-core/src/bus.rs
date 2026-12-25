// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The service on the system bus. Its interface is described in
//! `dbus/com.gateiron.SaferUpdate1.xml`, the contract the service and every
//! client are tested against.

/// The interface the service implements.
pub const INTERFACE: &str = "com.gateiron.SaferUpdate1";

#[cfg(test)]
mod tests {
    use super::INTERFACE;
    use roxmltree::{Document, ParsingOptions};

    const CONTRACT: &str = include_str!("../../../dbus/com.gateiron.SaferUpdate1.xml");

    #[test]
    fn interface_is_the_one_the_contract_declares() {
        // D-Bus introspection documents carry a DOCTYPE, which roxmltree
        // refuses unless asked.
        let options = ParsingOptions {
            allow_dtd: true,
            ..ParsingOptions::default()
        };
        let contract = Document::parse_with_options(CONTRACT, options)
            .expect("the contract is well-formed XML");
        let declared: Vec<&str> = contract
            .descendants()
            .filter(|node| node.has_tag_name("interface"))
            .filter_map(|node| node.attribute("name"))
            .collect();

        assert_eq!(declared, [INTERFACE]);
    }
}
