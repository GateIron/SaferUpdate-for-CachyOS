// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Starting again the services that systemd gave up on while packages
//! installed.
//!
//! A service asked for while its program or a library of it is being replaced
//! fails, is started again at once, and after a few times within seconds
//! systemd starts it no more, nor listens on its socket, though its files are
//! whole a moment later. Only what reached that limit is started again. A
//! service that failed any other way may have been stopped on purpose, by a
//! package's own script among others, and one that is not running harms less
//! than one that should not be.

use std::collections::BTreeSet;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use zbus::blocking::connection::Builder;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const SYSTEMD: &str = "org.freedesktop.systemd1";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";

/// The longest systemd has to answer each question.
const ANSWER: Duration = Duration::from_secs(5);
/// The longest the update waits for what it started.
const STARTING: Duration = Duration::from_secs(30);
/// How long what it started is watched at least: one that fails at once is
/// started again a few times before systemd gives up on it.
const SETTLING: Duration = Duration::from_secs(2);

/// The sockets and services of the system that were running before packages
/// installed.
#[derive(Debug, Default)]
pub(super) struct Running(BTreeSet<String>);

impl Running {
    /// Those that run now: none where systemd does not run `root`, as in a
    /// container, or does not answer.
    pub(super) fn now(root: &Path) -> Self {
        if root != Path::new("/") || !Path::new("/run/systemd/system").exists() {
            return Self::default();
        }
        let running = connect().and_then(|connection| Self::on(&connection));
        running.unwrap_or_else(|error| {
            eprintln!("cannot ask systemd what runs: {error}");
            Self::default()
        })
    }

    fn on(connection: &Connection) -> zbus::Result<Self> {
        let units = units(connection)?.into_iter();
        let running = units.filter(|unit| unit.active == "active");
        Ok(Self(running.map(|unit| unit.name).collect()))
    }

    /// Starts again those systemd gave up on since, and returns those that
    /// failed again.
    pub(super) fn start_again(&self) -> Vec<String> {
        if self.0.is_empty() {
            return Vec::new();
        }
        let failed = connect().and_then(|connection| self.start_again_on(&connection));
        failed.unwrap_or_else(|error| {
            eprintln!("cannot ask systemd what stopped while packages installed: {error}");
            Vec::new()
        })
    }

    fn start_again_on(&self, connection: &Connection) -> zbus::Result<Vec<String>> {
        let manager = manager(connection)?;
        let given_up: Vec<Unit> = units(connection)?
            .into_iter()
            .filter(|unit| unit.active == "failed" && unit.load == "loaded")
            .filter(|unit| unit.was_given_up(connection).unwrap_or(false))
            .collect();
        let (again, others): (Vec<&Unit>, Vec<&Unit>) = given_up
            .iter()
            .partition(|unit| self.0.contains(&unit.name));
        if again.is_empty() {
            return Ok(Vec::new());
        }
        // One started by its socket may not have run before the update: it
        // would reach its limit again at the first connection.
        let started_by = |unit: &&&Unit| {
            again
                .iter()
                .any(|socket| socket.triggers(connection).contains(&unit.name))
        };
        let reset = again.iter().chain(others.iter().filter(started_by));
        for unit in reset {
            manager.call::<_, _, ()>("ResetFailedUnit", &(&unit.name))?;
        }
        // A socket does not start once its service has.
        let (sockets, services): (Vec<&Unit>, Vec<&Unit>) =
            again.iter().partition(|unit| unit.is_socket());
        let mut refused = Vec::new();
        for unit in sockets.into_iter().chain(services) {
            eprintln!(
                "starting {} again: it stopped as packages installed",
                unit.name
            );
            // "fail" leaves alone whatever else systemd is about to do.
            let started: zbus::Result<OwnedObjectPath> =
                manager.call("StartUnit", &(&unit.name, "fail"));
            if let Err(error) = started {
                eprintln!("{}: {error}", unit.name);
                refused.push(unit.name.clone());
            }
        }
        let started = Instant::now();
        loop {
            thread::sleep(Duration::from_millis(250));
            let now: Vec<Unit> = units(connection)?
                .into_iter()
                .filter(|unit| again.iter().any(|other| other.name == unit.name))
                .collect();
            let is_starting = now.iter().any(|unit| unit.active == "activating");
            let waited = started.elapsed();
            if waited < SETTLING || is_starting && waited < STARTING {
                continue;
            }
            let failed = now.into_iter().filter(|unit| unit.active == "failed");
            refused.extend(failed.map(|unit| unit.name));
            refused.sort_unstable();
            refused.dedup();
            return Ok(refused);
        }
    }
}

/// A socket or a service.
#[derive(Debug)]
struct Unit {
    name: String,
    load: String,
    active: String,
    path: OwnedObjectPath,
}

impl Unit {
    fn is_socket(&self) -> bool {
        self.name.ends_with(".socket")
    }

    /// Whether systemd starts it no more, as it failed too often in too short
    /// a time, or as its service did.
    fn was_given_up(&self, connection: &Connection) -> zbus::Result<bool> {
        let property = |interface, name| -> zbus::Result<OwnedValue> {
            self.proxy(connection, interface)?.get_property(name)
        };
        if self.is_socket() {
            let result = property("org.freedesktop.systemd1.Socket", "Result")?;
            return Ok(is(&result, "service-start-limit-hit"));
        }
        // One that only does a job has done it or not, and one made for the
        // moment, as by systemd-run, is its maker's to start.
        Ok(is(&property(SERVICE, "Result")?, "start-limit-hit")
            && !is(&property(SERVICE, "Type")?, "oneshot")
            && !bool::try_from(property(UNIT, "Transient")?)?)
    }

    /// What it starts.
    fn triggers(&self, connection: &Connection) -> Vec<String> {
        let unit = self.proxy(connection, UNIT);
        unit.and_then(|unit| unit.get_property("Triggers"))
            .unwrap_or_default()
    }

    fn proxy<'c>(&'c self, connection: &Connection, interface: &'c str) -> zbus::Result<Proxy<'c>> {
        Proxy::new(connection, SYSTEMD, self.path.as_ref(), interface)
    }
}

fn is(value: &OwnedValue, expected: &str) -> bool {
    <&str>::try_from(value).is_ok_and(|value| value == expected)
}

fn connect() -> zbus::Result<Connection> {
    Builder::system()?.method_timeout(ANSWER).build()
}

fn manager(connection: &Connection) -> zbus::Result<Proxy<'_>> {
    Proxy::new(
        connection,
        SYSTEMD,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
}

/// A unit as systemd lists it: its name, description, load, active and sub
/// states, what it follows, its path, and its job's ID, type and path.
type Listed = (
    String,
    String,
    String,
    String,
    String,
    String,
    OwnedObjectPath,
    u32,
    String,
    OwnedObjectPath,
);

/// The sockets and services systemd has loaded.
fn units(connection: &Connection) -> zbus::Result<Vec<Unit>> {
    let listed: Vec<Listed> = manager(connection)?.call("ListUnits", &())?;
    let units = listed
        .into_iter()
        .map(|(name, _, load, active, _, _, path, ..)| Unit {
            name,
            load,
            active,
            path,
        })
        .filter(|unit| unit.is_socket() || unit.name.ends_with(".service"));
    Ok(units.collect())
}

#[cfg(test)]
mod tests {
    use super::{Listed, OwnedObjectPath, Running};
    use std::collections::BTreeSet;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};
    use zbus::blocking::Connection;
    use zbus::blocking::connection::Builder;
    use zbus::zvariant::ObjectPath;

    /// A unit as it is once packages have installed.
    #[derive(Clone, Copy)]
    struct Fake {
        name: &'static str,
        load: &'static str,
        active: &'static str,
        result: &'static str,
        kind: &'static str,
        transient: bool,
        triggers: &'static str,
        /// Whether it fails each time it is started.
        broken: bool,
    }

    const SERVICE: Fake = Fake {
        name: "",
        load: "loaded",
        active: "failed",
        result: "start-limit-hit",
        kind: "notify",
        transient: false,
        triggers: "",
        broken: false,
    };
    const SOCKET: Fake = Fake {
        result: "service-start-limit-hit",
        ..SERVICE
    };

    type Asked = Arc<Mutex<Vec<String>>>;

    struct Systemd {
        units: Vec<(Fake, bool)>,
        asked: Asked,
    }

    fn path(index: usize) -> OwnedObjectPath {
        let path = format!("/org/freedesktop/systemd1/unit/_{index}");
        ObjectPath::try_from(path).unwrap().into()
    }

    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl Systemd {
        fn list_units(&self) -> Vec<Listed> {
            let units = self.units.iter().enumerate();
            let listed = units.map(|(index, (unit, started))| {
                let active = if *started { "active" } else { unit.active };
                let [name, load, active] = [unit.name, unit.load, active].map(str::to_owned);
                let none = String::new;
                let path = path(index);
                (
                    name,
                    none(),
                    load,
                    active,
                    none(),
                    none(),
                    path.clone(),
                    0,
                    none(),
                    path,
                )
            });
            listed.collect()
        }

        fn reset_failed_unit(&self, name: &str) {
            self.asked.lock().unwrap().push(format!("reset {name}"));
        }

        fn start_unit(&mut self, name: &str, mode: &str) -> OwnedObjectPath {
            assert_eq!(mode, "fail");
            self.asked.lock().unwrap().push(format!("start {name}"));
            let mut units = self.units.iter_mut();
            let (unit, started) = units.find(|(unit, _)| unit.name == name).unwrap();
            *started = !unit.broken;
            path(0)
        }
    }

    struct Unit(Fake);

    #[zbus::interface(name = "org.freedesktop.systemd1.Unit")]
    impl Unit {
        #[zbus(property)]
        fn transient(&self) -> bool {
            self.0.transient
        }

        #[zbus(property)]
        fn triggers(&self) -> Vec<&str> {
            vec![self.0.triggers]
        }
    }

    struct Service(Fake);

    #[zbus::interface(name = "org.freedesktop.systemd1.Service")]
    impl Service {
        #[zbus(property)]
        fn result(&self) -> &str {
            self.0.result
        }

        #[zbus(property, name = "Type")]
        fn kind(&self) -> &str {
            self.0.kind
        }
    }

    struct Socket(Fake);

    #[zbus::interface(name = "org.freedesktop.systemd1.Socket")]
    impl Socket {
        #[zbus(property)]
        fn result(&self) -> &str {
            self.0.result
        }
    }

    /// Serves `systemd` over a socket pair rather than a bus.
    fn serve(systemd: Systemd) -> (Connection, Connection) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let guid = zbus::Guid::generate();
        let units: Vec<Fake> = systemd.units.iter().map(|(unit, _)| *unit).collect();
        let server = std::thread::spawn(move || {
            let mut server = Builder::async_io_unix_stream(theirs)
                .server(guid)
                .unwrap()
                .p2p()
                .serve_at("/org/freedesktop/systemd1", systemd)
                .unwrap();
            for (index, unit) in units.into_iter().enumerate() {
                let at = path(index);
                server = server.serve_at(at.clone(), Unit(unit)).unwrap();
                server = if unit.name.ends_with(".socket") {
                    server.serve_at(at, Socket(unit)).unwrap()
                } else {
                    server.serve_at(at, Service(unit)).unwrap()
                };
            }
            server.build().unwrap()
        });
        let client = Builder::async_io_unix_stream(ours).p2p().build().unwrap();
        (client, server.join().unwrap())
    }

    #[test]
    fn only_what_ran_and_systemd_gave_up_on_starts_again() {
        let units = [
            Fake {
                name: "users.service",
                ..SERVICE
            },
            Fake {
                name: "users.socket",
                triggers: "users.service",
                ..SOCKET
            },
            Fake {
                name: "idle.service",
                ..SERVICE
            },
            Fake {
                name: "idle.socket",
                triggers: "idle.service",
                ..SOCKET
            },
            Fake {
                name: "broken.service",
                broken: true,
                ..SERVICE
            },
            Fake {
                name: "failed-before.service",
                ..SERVICE
            },
            Fake {
                name: "stopped.service",
                result: "exit-code",
                ..SERVICE
            },
            Fake {
                name: "stopped.socket",
                result: "resources",
                ..SOCKET
            },
            Fake {
                name: "ended.service",
                active: "inactive",
                ..SERVICE
            },
            Fake {
                name: "job.service",
                kind: "oneshot",
                ..SERVICE
            },
            Fake {
                name: "run-7.service",
                transient: true,
                ..SERVICE
            },
            Fake {
                name: "removed.service",
                load: "not-found",
                ..SERVICE
            },
        ];
        let did_not_run = ["idle.service", "failed-before.service"];
        let names = units.iter().map(|unit| unit.name);
        let ran: BTreeSet<String> = names
            .filter(|name| !did_not_run.contains(name))
            .map(str::to_owned)
            .collect();
        let asked = Asked::default();
        let systemd = Systemd {
            units: units.map(|unit| (unit, false)).to_vec(),
            asked: Arc::clone(&asked),
        };
        let (client, _server) = serve(systemd);

        let failed = Running(ran).start_again_on(&client).unwrap();

        assert_eq!(failed, ["broken.service"]);
        assert_eq!(
            *asked.lock().unwrap(),
            [
                "reset users.service",
                "reset users.socket",
                "reset idle.socket",
                "reset broken.service",
                "reset idle.service",
                "start users.socket",
                "start idle.socket",
                "start users.service",
                "start broken.service",
            ]
        );
    }
}
