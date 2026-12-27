// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeping the machine from shutting down or sleeping while packages
//! install, as `systemd-inhibit` does: logind blocks both while the file
//! descriptor it hands out stays open.

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::OwnedFd;

/// logind's lock on shutting down and sleeping, held until dropped.
#[derive(Debug)]
pub(super) struct Inhibitor {
    _lock: OwnedFd,
}

impl Inhibitor {
    /// What is blocked. Closing the lid is named too: logind ignores a
    /// sleep lock for the lid unless told otherwise (`LidSwitchIgnoreInhibited`).
    const WHAT: &str = "shutdown:sleep:handle-lid-switch";

    /// Takes the lock from logind on the system bus.
    pub(super) fn take(why: &str) -> zbus::Result<Self> {
        Self::take_from(&Connection::system()?, why)
    }

    fn take_from(connection: &Connection, why: &str) -> zbus::Result<Self> {
        let logind = Proxy::new(
            connection,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )?;
        let lock: OwnedFd = logind.call("Inhibit", &(Self::WHAT, "SaferUpdate", why, "block"))?;
        Ok(Self { _lock: lock })
    }
}

#[cfg(test)]
mod tests {
    use super::Inhibitor;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::{self, Sender};
    use zbus::blocking::connection::Builder;
    use zbus::zvariant::OwnedFd;

    /// logind as far as Inhibit goes, over a socket pair, so that no bus is
    /// involved.
    struct Logind(Sender<(String, String, String, String)>);

    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl Logind {
        fn inhibit(&self, what: String, who: String, why: String, mode: String) -> OwnedFd {
            self.0.send((what, who, why, mode)).unwrap();
            let file = tempfile::tempfile().unwrap();
            std::os::fd::OwnedFd::from(file).into()
        }
    }

    #[test]
    fn the_lock_blocks_shutdown_sleep_and_the_lid() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (sender, asked) = mpsc::channel();
        let guid = zbus::Guid::generate();
        let server = std::thread::spawn(move || {
            Builder::async_io_unix_stream(theirs)
                .server(guid)
                .unwrap()
                .p2p()
                .serve_at("/org/freedesktop/login1", Logind(sender))
                .unwrap()
                .build()
                .unwrap()
        });
        let client = Builder::async_io_unix_stream(ours).p2p().build().unwrap();
        let _server = server.join().unwrap();

        let inhibitor = Inhibitor::take_from(&client, "Installing updates");

        assert!(inhibitor.is_ok(), "{inhibitor:?}");
        assert_eq!(
            asked.recv().unwrap(),
            (
                "shutdown:sleep:handle-lid-switch".to_owned(),
                "SaferUpdate".to_owned(),
                "Installing updates".to_owned(),
                "block".to_owned()
            )
        );
    }
}
