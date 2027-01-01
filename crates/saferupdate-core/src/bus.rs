// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The service on the system bus. Its interface is described in
//! `dbus/com.gateiron.SaferUpdate1.xml`, the contract the service and every
//! client are tested against.

/// The interface the service implements.
pub const INTERFACE: &str = "com.gateiron.SaferUpdate1";

/// The service's name on the bus.
pub const NAME: &str = "com.gateiron.SaferUpdate1";

/// The path of the service's one object.
pub const PATH: &str = "/com/gateiron/SaferUpdate1";

pub use client::*;

/// In a module of its own, as the signal types the macro makes carry no
/// documentation.
#[allow(missing_docs)]
mod client {
    /// A client of the service. An operation replies when it ends, so a client
    /// sets no timeout on the connection's calls. `allow_interactive_auth`
    /// lets the person be asked for a password.
    #[zbus::proxy(
        interface = "com.gateiron.SaferUpdate1",
        default_service = "com.gateiron.SaferUpdate1",
        default_path = "/com/gateiron/SaferUpdate1",
        gen_async = false,
        blocking_name = "SaferUpdate"
    )]
    pub trait SaferUpdate1 {
        /// Plans, and keeps the plan in `Plan`.
        #[zbus(allow_interactive_auth)]
        fn check(&self) -> zbus::Result<()>;

        /// Plans and installs, and keeps the record in `LastRun`.
        #[zbus(allow_interactive_auth)]
        fn update(&self, skip_wait: bool) -> zbus::Result<()>;

        #[zbus(allow_interactive_auth)]
        fn cancel(&self) -> zbus::Result<()>;

        /// Turns the scheduled update on at `time`, local, as `HH:MM`, or
        /// off, when `time` is not read.
        #[zbus(allow_interactive_auth)]
        fn set_schedule(&self, enabled: bool, time: &str) -> zbus::Result<()>;

        /// Skips the scheduled update, during its countdown; the next runs at
        /// its usual time.
        #[zbus(allow_interactive_auth)]
        fn postpone(&self) -> zbus::Result<()>;

        /// Installs SaferUpdate's own newest release, if there is a newer
        /// one that can install by itself: whether it did.
        fn update_itself(&self) -> zbus::Result<bool>;

        /// The scheduled update, as its timer runs it.
        fn run_schedule(&self) -> zbus::Result<String>;

        /// Ranks the mirrors for the runs to come.
        #[zbus(allow_interactive_auth)]
        fn rank_mirrors(&self) -> zbus::Result<()>;

        /// Tests the mirrors whatever the speed.
        #[zbus(allow_interactive_auth)]
        fn test_mirrors(&self) -> zbus::Result<()>;

        /// Downloads the updates that wait and are worth keeping.
        #[zbus(allow_interactive_auth)]
        fn keep_waiting(&self) -> zbus::Result<()>;

        #[zbus(allow_interactive_auth)]
        fn acknowledge_news(&self, ids: &[&str]) -> zbus::Result<()>;

        /// Finishes an update cut short while it installed, as the service's
        /// unit does at every start.
        fn finish(&self) -> zbus::Result<String>;

        /// Discards an update cut short that cannot be finished, once the
        /// system is set right by other means: whether there was one, and the
        /// packages it had begun to change.
        fn discard(&self) -> zbus::Result<(bool, Vec<String>)>;

        /// Sets the administrator's settings aside, so that the shipped
        /// ones apply.
        #[zbus(allow_interactive_auth)]
        fn revert_settings(&self) -> zbus::Result<()>;

        /// Sets how many days each of these waits is, as a JSON object of
        /// their names in `Waits` and the days.
        #[zbus(allow_interactive_auth)]
        fn set_waits(&self, waits: &str) -> zbus::Result<()>;

        /// Installs now the updates from the AUR that wait to be trusted and
        /// were `shown`, as a JSON list of them as the plan or the last run
        /// gives them.
        #[zbus(allow_interactive_auth)]
        fn install_set_aside(&self, shown: &str) -> zbus::Result<()>;

        /// Installs now the updates a person `picked`, and no other, as a
        /// JSON list of them as the plan gave them.
        #[zbus(allow_interactive_auth)]
        fn install(&self, picked: &str) -> zbus::Result<()>;

        /// What runs.
        #[zbus(property)]
        fn state(&self) -> zbus::Result<String>;

        /// The last plan, as JSON, or empty.
        #[zbus(property)]
        fn plan(&self) -> zbus::Result<String>;

        /// The last run's record, as JSON, or empty.
        #[zbus(property)]
        fn last_run(&self) -> zbus::Result<String>;

        #[zbus(property)]
        fn schedule_enabled(&self) -> zbus::Result<bool>;

        /// When the scheduled update runs, local, as `HH:MM`.
        #[zbus(property)]
        fn schedule_time(&self) -> zbus::Result<String>;

        /// The waits a person may set, as JSON, or empty.
        #[zbus(property)]
        fn waits(&self) -> zbus::Result<String>;

        /// Why updates are paused, or empty.
        #[zbus(property)]
        fn settings_problem(&self) -> zbus::Result<String>;

        /// When the countdown ends, in seconds since the Unix epoch, or 0.
        #[zbus(property)]
        fn countdown_ends(&self) -> zbus::Result<u64>;

        #[zbus(property)]
        fn restart_needed(&self) -> zbus::Result<bool>;

        /// Whether a service of the system runs from files an update
        /// replaced since it started.
        #[zbus(property)]
        fn services_outdated(&self) -> zbus::Result<bool>;

        #[zbus(signal)]
        fn step_started(&self, step: &str) -> zbus::Result<()>;

        #[zbus(signal)]
        fn download_progress(
            &self,
            bytes: u64,
            total_bytes: u64,
            files: u32,
            total_files: u32,
            bytes_per_second: u64,
        ) -> zbus::Result<()>;

        /// A package starts installing or being removed.
        #[zbus(signal)]
        fn package_progress(&self, name: &str, done: u32, total: u32) -> zbus::Result<()>;

        #[zbus(signal)]
        fn mirrors_tested(&self, tests: Vec<(&str, u64)>, chosen: &str) -> zbus::Result<()>;

        /// Something a person should know that does not stop the operation.
        #[zbus(signal)]
        fn warning(&self, message: &str) -> zbus::Result<()>;

        #[zbus(signal)]
        fn noted(&self, message: &str) -> zbus::Result<()>;
    }
}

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
