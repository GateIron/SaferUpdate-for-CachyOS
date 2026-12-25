// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The NVIDIA rule: a driver series that no longer supports a graphics card
//! in the machine waits, naming the driver to install in its place. Which
//! cards each series last supports comes from chwd's lists.

use super::graph::Graph;
use super::values::PackageName;
use crate::plan::HoldReason;
use crate::sources::Hardware;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// NVIDIA's vendor ID on the PCI bus.
const NVIDIA: u16 = 0x10de;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NvidiaRules {
    /// The driver packages, whose version starts with its series.
    drivers: Vec<PackageName>,
    /// The last series for each set of cards, newest first.
    legacy: Vec<Legacy>,
}

/// Cards a series is the last to support.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Legacy {
    series: u32,
    /// chwd's list of their device IDs.
    ids: PathBuf,
    /// chwd's profile for the driver that still supports them.
    instead: String,
}

impl NvidiaRules {
    /// Holds each driver whose new series is past the last that supports
    /// an NVIDIA card in the machine, and warns of each list that cannot
    /// be read.
    pub(super) fn nominate(
        &self,
        graph: &Graph<'_>,
        hardware: &mut dyn Hardware,
        holds: &mut BTreeMap<String, HoldReason>,
        warnings: &mut Vec<String>,
    ) {
        let offered: Vec<(&str, u32)> = graph
            .nodes()
            .filter(|node| self.drivers.iter().any(|driver| **driver == *node.name()))
            .filter_map(|node| Some((node.name(), series(&node.offer().package.version)?)))
            .collect();
        if offered.is_empty() {
            return;
        }
        let cards: BTreeSet<u16> = hardware
            .pci_devices()
            .into_iter()
            .filter(|device| device.vendor == NVIDIA && device.is_display())
            .map(|device| device.device)
            .collect();
        if cards.is_empty() {
            return;
        }
        let mut lists = Vec::new();
        for legacy in &self.legacy {
            match hardware.device_list(&legacy.ids) {
                Some(ids) => lists.push((legacy, ids)),
                None => warnings.push(format!(
                    "cannot read {}, so whether the NVIDIA driver still supports this \
                     computer's graphics card was not checked",
                    legacy.ids.display()
                )),
            }
        }
        for card in cards {
            // The oldest series that lists it is its last.
            let Some(last) = lists
                .iter()
                .filter(|(_, ids)| ids.contains(&card))
                .map(|(legacy, _)| *legacy)
                .next_back()
            else {
                continue;
            };
            for &(name, offered) in offered.iter().filter(|(_, series)| *series > last.series) {
                holds
                    .entry(name.to_owned())
                    .or_insert_with(|| HoldReason::UnsupportedGpu {
                        series: offered.to_string(),
                        device: format!("10de:{card:04x}"),
                        instead: last.instead.clone(),
                    });
            }
        }
    }
}

/// A driver version's series: `590` of `590.48.01-1`.
fn series(version: &str) -> Option<u32> {
    let version = version
        .split_once(':')
        .map_or(version, |(_, version)| version);
    version.split('.').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::series;

    #[test]
    fn a_series_is_the_version_s_first_part() {
        assert_eq!(series("590.48.01-1"), Some(590));
        assert_eq!(series("1:580.95.05-2"), Some(580));
        assert_eq!(series("beta"), None);
    }
}
