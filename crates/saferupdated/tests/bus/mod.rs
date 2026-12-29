// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! A private bus for one test, never the machine's: its own dbus-daemon,
//! which starts the service by D-Bus activation, with polkit, logind and
//! systemd played by this process. Its policy is the system bus's, with the
//! service's own as shipped, the test's user standing in for root.

// The services played here take every argument the real ones do, and read
// only some.
#![allow(clippy::used_underscore_binding, clippy::needless_pass_by_value)]

use rustix::process::{Pid, Signal, getuid, kill_process};
use saferupdate_core::bus;
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use zbus::blocking::Connection;
use zbus::blocking::fdo::DBusProxy;
use zbus::interface;
use zbus::names::BusName;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Type};

/// What the service is started with: every path inside the test's own
/// directory.
pub struct Paths {
    pub pacman_conf: PathBuf,
    pub state_dir: PathBuf,
    pub mountinfo: PathBuf,
    pub power_supplies: PathBuf,
    pub cache_dir: PathBuf,
    pub config: PathBuf,
    pub units: PathBuf,
    /// GateIron's releases, when any are given.
    pub releases: Option<PathBuf>,
    /// The service's own file.
    pub service: PathBuf,
}

impl Paths {
    /// Paths in `dir` for a service that runs no operation.
    pub fn idle(dir: &Path) -> Self {
        Self {
            pacman_conf: dir.join("pacman.conf"),
            state_dir: dir.join("state"),
            mountinfo: dir.join("mountinfo"),
            power_supplies: dir.join("power"),
            cache_dir: dir.join("cache"),
            config: dir.join("saferupdate.conf"),
            units: dir.join("units"),
            releases: None,
            service: env!("CARGO_BIN_EXE_saferupdated").into(),
        }
    }
}

/// The service's bus policy, as shipped.
const SHIPPED_POLICY: &str = include_str!("../../../../dbus/com.gateiron.SaferUpdate1.conf");

/// A dbus-daemon of the test's own, gone with it, and the service it
/// starts.
pub struct PrivateBus {
    _dir: tempfile::TempDir,
    daemon: Child,
    pub address: String,
}

impl PrivateBus {
    /// A bus that starts the service with `paths`, exiting after
    /// `idle_seconds` with no call.
    pub fn start(paths: &Paths, idle_seconds: u64) -> Self {
        let dir = tempfile::tempdir().expect("a temporary directory");
        // Open to other users, whom a test running as root calls as.
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let services = dir.path().join("services");
        fs::create_dir(&services).unwrap();
        fs::create_dir_all(&paths.units).unwrap();
        let path = |path: &Path| path.to_str().expect("a UTF-8 path").to_owned();
        fs::write(
            services.join(format!("{}.service", bus::NAME)),
            format!(
                "[D-BUS Service]\nName={name}\nExec={exe} --pacman-conf {conf} --state-dir {state} \
                 --mountinfo {mountinfo} --power-supplies {power} --cache-dir {cache} \
                 --config {config} --units {units} --idle-seconds {idle_seconds}{releases}\n",
                name = bus::NAME,
                exe = path(&paths.service),
                conf = path(&paths.pacman_conf),
                state = path(&paths.state_dir),
                mountinfo = path(&paths.mountinfo),
                power = path(&paths.power_supplies),
                cache = path(&paths.cache_dir),
                config = path(&paths.config),
                units = path(&paths.units),
                releases = paths
                    .releases
                    .as_deref()
                    .map(|dir| format!(" --releases {}", path(dir)))
                    .unwrap_or_default(),
            ),
        )
        .unwrap();
        let socket = dir.path().join("bus");
        let address = format!("unix:path={}", socket.display());
        let user = getuid().as_raw();
        let policy = dir.path().join("saferupdate.conf");
        fs::write(
            &policy,
            SHIPPED_POLICY.replace("user=\"root\"", &format!("user=\"{user}\"")),
        )
        .unwrap();
        let config = dir.path().join("bus.conf");
        fs::write(
            &config,
            format!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n \
                 \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
                 <busconfig>\n  <type>session</type>\n  <listen>{address}</listen>\n  \
                 <servicedir>{services}</servicedir>\n  <auth>EXTERNAL</auth>\n  \
                 <policy context=\"default\">\n    <allow user=\"*\"/>\n    <deny own=\"*\"/>\n    \
                 <deny send_type=\"method_call\"/>\n    <allow send_type=\"signal\"/>\n    \
                 <allow send_requested_reply=\"true\" send_type=\"method_return\"/>\n    \
                 <allow send_requested_reply=\"true\" send_type=\"error\"/>\n    \
                 <allow receive_type=\"method_call\"/>\n    \
                 <allow receive_type=\"method_return\"/>\n    \
                 <allow receive_type=\"error\"/>\n    <allow receive_type=\"signal\"/>\n    \
                 <allow send_destination=\"org.freedesktop.DBus\" send_interface=\"org.freedesktop.DBus\"/>\n  \
                 </policy>\n  <policy user=\"{user}\">\n{played}  </policy>\n  \
                 <include>{policy}</include>\n</busconfig>\n",
                services = services.display(),
                policy = policy.display(),
                played = PLAYED.iter().fold(String::new(), |mut rules, name| {
                    let _ = writeln!(
                        rules,
                        "    <allow own=\"{name}\"/>\n    <allow send_destination=\"{name}\"/>"
                    );
                    rules
                }),
            ),
        )
        .unwrap();
        // The service reads the system bus's address from here, so the
        // machine's system bus is never reached.
        let mut daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .arg("--nofork")
            .arg("--print-address")
            .stdout(Stdio::piped())
            .env("DBUS_SYSTEM_BUS_ADDRESS", &address)
            .spawn()
            .expect("dbus-daemon starts");
        // It prints its address once it listens; its socket exists a moment
        // before, when a connection is still refused.
        let mut printed = String::new();
        BufReader::new(daemon.stdout.take().expect("piped"))
            .read_line(&mut printed)
            .unwrap();
        assert!(!printed.is_empty(), "the bus listens");
        Self {
            _dir: dir,
            daemon,
            address,
        }
    }

    /// A new connection to the bus.
    pub fn connect(&self) -> Connection {
        zbus::blocking::connection::Builder::address(self.address.as_str())
            .unwrap()
            .build()
            .expect("the bus accepts a connection")
    }

    /// The process serving the service now, if one is.
    pub fn service_pid(&self) -> Option<u32> {
        let connection = self.connect();
        let dbus = DBusProxy::new(&connection).unwrap();
        let name = BusName::try_from(bus::NAME).unwrap();
        dbus.get_connection_unix_process_id(name).ok()
    }

    /// Ends the bus, which cuts every connection to it off.
    pub fn cut_off(&mut self) {
        self.daemon.kill().unwrap();
        self.daemon.wait().unwrap();
    }

    /// Waits until no process serves the service, for up to `limit`.
    pub fn wait_for_exit(&self, limit: Duration) -> bool {
        let started = Instant::now();
        while self.service_pid().is_some() {
            if started.elapsed() > limit {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
        true
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        // Cut off, the service ended with the bus.
        if !matches!(self.daemon.try_wait(), Ok(None)) {
            return;
        }
        if let Some(pid) = self
            .service_pid()
            .and_then(|pid| Pid::from_raw(i32::try_from(pid).ok()?))
        {
            let _ = kill_process(pid, Signal::TERM);
            self.wait_for_exit(Duration::from_secs(10));
        }
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

/// The services the test plays.
const PLAYED: [&str; 3] = [
    "org.freedesktop.PolicyKit1",
    "org.freedesktop.login1",
    "org.freedesktop.systemd1",
];

/// How polkit answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Allow,
    Deny,
    /// It would ask for a password.
    Challenge,
    /// It asked for a password, and the person closed the prompt.
    Dismissed,
}

/// A question polkit was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    pub action: String,
    pub subject_kind: String,
    pub subject_name: String,
    pub flags: u32,
}

/// A logind session, as `ListSessions` and its own properties give it.
#[derive(Clone, Debug)]
pub struct Session {
    pub class: &'static str,
    pub kind: &'static str,
    pub seat: &'static str,
    pub state: &'static str,
}

impl Session {
    /// A person at the desktop.
    pub fn desktop() -> Self {
        Self {
            class: "user",
            kind: "wayland",
            seat: "seat0",
            state: "active",
        }
    }

    /// The sign-in screen.
    pub fn greeter() -> Self {
        Self {
            class: "greeter",
            kind: "wayland",
            seat: "seat0",
            state: "online",
        }
    }
}

/// polkit, logind and systemd as the service sees them, played on the
/// private bus, and what each was asked.
pub struct System {
    _connection: Connection,
    asked: Arc<Mutex<Vec<Asked>>>,
    systemd: Arc<Mutex<Vec<String>>>,
}

impl System {
    pub fn start(bus: &PrivateBus, policy: Policy, sessions: &[Session], units: &Path) -> Self {
        let asked = Arc::default();
        let systemd = Arc::default();
        let mut builder = zbus::blocking::connection::Builder::address(bus.address.as_str())
            .unwrap()
            .name(PLAYED[0])
            .unwrap()
            .name(PLAYED[1])
            .unwrap()
            .name(PLAYED[2])
            .unwrap()
            .serve_at(
                "/org/freedesktop/PolicyKit1/Authority",
                Authority {
                    policy,
                    asked: Arc::clone(&asked),
                },
            )
            .unwrap()
            .serve_at(
                "/org/freedesktop/systemd1",
                Systemd {
                    calls: Arc::clone(&systemd),
                    units: units.to_owned(),
                },
            )
            .unwrap();
        let mut listed = Vec::new();
        for (number, session) in sessions.iter().enumerate() {
            let id = (number + 1).to_string();
            let path = format!("/org/freedesktop/login1/session/_3{id}");
            let path = OwnedObjectPath::try_from(path).unwrap();
            listed.push((
                id,
                1000,
                "person".to_owned(),
                session.seat.to_owned(),
                path.clone(),
            ));
            builder = builder
                .serve_at(path, LoginSession(session.clone()))
                .unwrap();
        }
        let connection = builder
            .serve_at("/org/freedesktop/login1", LoginManager { sessions: listed })
            .unwrap()
            .build()
            .expect("the system's services are served");
        Self {
            _connection: connection,
            asked,
            systemd,
        }
    }

    /// What polkit was asked, in order.
    pub fn asked(&self) -> Vec<Asked> {
        lock(&self.asked).clone()
    }

    /// The calls systemd took, in order, and forgets them.
    pub fn take_systemd_calls(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.systemd))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Authority {
    policy: Policy,
    asked: Arc<Mutex<Vec<Asked>>>,
}

#[derive(Serialize, Type)]
struct AuthorizationResult {
    is_authorized: bool,
    is_challenge: bool,
    details: HashMap<String, String>,
}

#[interface(name = "org.freedesktop.PolicyKit1.Authority")]
impl Authority {
    fn check_authorization(
        &self,
        subject: (String, HashMap<String, OwnedValue>),
        action_id: String,
        _details: HashMap<String, String>,
        flags: u32,
        _cancellation_id: String,
    ) -> AuthorizationResult {
        let (subject_kind, details) = subject;
        let subject_name = details
            .get("name")
            .and_then(|name| String::try_from(name.clone()).ok())
            .unwrap_or_default();
        lock(&self.asked).push(Asked {
            action: action_id,
            subject_kind,
            subject_name,
            flags,
        });
        AuthorizationResult {
            is_authorized: self.policy == Policy::Allow,
            is_challenge: self.policy == Policy::Challenge && flags & 1 == 0,
            details: if self.policy == Policy::Dismissed {
                HashMap::from([("polkit.dismissed".to_owned(), "true".to_owned())])
            } else {
                HashMap::new()
            },
        }
    }
}

struct LoginManager {
    sessions: Vec<(String, u32, String, String, OwnedObjectPath)>,
}

#[interface(name = "org.freedesktop.login1.Manager")]
impl LoginManager {
    fn list_sessions(&self) -> Vec<(String, u32, String, String, OwnedObjectPath)> {
        self.sessions.clone()
    }
}

struct LoginSession(Session);

#[interface(name = "org.freedesktop.login1.Session")]
impl LoginSession {
    #[zbus(property)]
    fn class(&self) -> String {
        self.0.class.to_owned()
    }

    #[zbus(property, name = "Type")]
    fn kind(&self) -> String {
        self.0.kind.to_owned()
    }

    #[zbus(property)]
    fn state(&self) -> String {
        self.0.state.to_owned()
    }
}

/// systemd's manager, enabling and disabling units as systemd records it:
/// a link among what a target wants.
struct Systemd {
    calls: Arc<Mutex<Vec<String>>>,
    units: PathBuf,
}

impl Systemd {
    fn wants(&self, unit: &str) -> PathBuf {
        self.units.join("timers.target.wants").join(unit)
    }

    fn record(&self, call: String) {
        lock(&self.calls).push(call);
    }
}

#[interface(name = "org.freedesktop.systemd1.Manager")]
impl Systemd {
    fn get_unit_file_state(&self, file: &str) -> &'static str {
        if self.wants(file).symlink_metadata().is_ok() {
            "enabled"
        } else {
            "disabled"
        }
    }

    fn reload(&self) {
        self.record("Reload".to_owned());
    }

    fn enable_unit_files(
        &self,
        files: Vec<&str>,
        _runtime: bool,
        _force: bool,
    ) -> (bool, Vec<(String, String, String)>) {
        for file in &files {
            let link = self.wants(file);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            let _ = symlink(format!("/usr/lib/systemd/system/{file}"), link);
        }
        self.record(format!("EnableUnitFiles {}", files.join(" ")));
        (true, Vec::new())
    }

    fn disable_unit_files(
        &self,
        files: Vec<&str>,
        _runtime: bool,
    ) -> Vec<(String, String, String)> {
        for file in &files {
            let _ = fs::remove_file(self.wants(file));
        }
        self.record(format!("DisableUnitFiles {}", files.join(" ")));
        Vec::new()
    }

    fn restart_unit(&self, name: &str, mode: &str) -> OwnedObjectPath {
        self.record(format!("RestartUnit {name} {mode}"));
        OwnedObjectPath::try_from("/org/freedesktop/systemd1/job/1").unwrap()
    }

    fn stop_unit(&self, name: &str, mode: &str) -> OwnedObjectPath {
        self.record(format!("StopUnit {name} {mode}"));
        OwnedObjectPath::try_from("/org/freedesktop/systemd1/job/2").unwrap()
    }
}
